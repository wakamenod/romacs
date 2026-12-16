;;; romacs-org-table.el --- Responsive Romacs UI surfaces for Org tables  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Responsive booktabs Org table surfaces for Romacs, replacing
;; `org-modern''s fixed-width box hacks (which shatter when wrapping in a
;; narrow split pane).  Renders a lifted header band with a flush 1px
;; accent rule (collapsing `|---+---|'), subtle zebra bands, airy column
;; gutters, a quiet bottom rule, and an active-row highlight.  Editing or
;; typing a table keeps it raw until point leaves, then crystallizes it.

;;; Code:

(require 'cl-lib)
(require 'face-remap)
(require 'romacs-ui)
(require 'romacs-ui-faces)
(require 'romacs-ui-motion)

(declare-function romacs-color-from-oklab "crates/romacs-vm/src/prims/colour.rs" (lab))
(declare-function romacs-color--oklch "crates/romacs-vm/src/prims/colour.rs" (l chroma hue))
(declare-function romacs-color-oklab "crates/romacs-vm/src/prims/colour.rs" (hex))

(defgroup romacs-org-table nil
  "Responsive Romacs UI surfaces for Org tables."
  :group 'org-modern
  :group 'romacs-ui)

(defcustom romacs-org-table-min-column-width 8
  "Minimum character width reserved for a wrapped table column."
  :type 'natnum
  :group 'romacs-org-table)

(defcustom romacs-org-table-transition-motion t
  "When non-nil, play a subtle GPU flash as a table enters or leaves edit mode."
  :type 'boolean
  :group 'romacs-org-table)

;;;; Faces

(defface romacs-org-table-header '((t :inherit (romacs-ui-pill bold)))
  "Header row surface of a styled Org table.")

(defface romacs-org-table-header-ruled '((t :inherit romacs-org-table-header))
  "Header row surface with a flush bottom accent rule.")

(defface romacs-org-table-cell '((t :inherit default))
  "Default foreground for styled Org table body cells.")

(defface romacs-org-table-row-alt '((t :inherit default))
  "Alternating zebra row surface of a styled Org table.")

(defface romacs-org-table-row-active '((t :inherit romacs-ui-callout-info))
  "Subtle high-contrast highlight for the table row at point while navigating.")

(defface romacs-org-table-bottom-rule '((t :inherit default))
  "Quiet bottom border applied to the final visual line of a styled table.")

(defface romacs-org-table-rule '((t :inherit romacs-ui-rule))
  "Horizontal rule colour for interior table separators.")

(defface romacs-org-table-arrow '((t :inherit romacs-ui-rule-label))
  "Prettified directional arrow inside a styled Org table cell.")

(defun romacs-org-table--step-bg (bg fg dark-step dark-floor light-step hue chroma)
  "A surface band off BG in Oklch HUE at CHROMA keeping FG legible."
  (pcase-let* ((`(,l . ,_) (romacs-color-oklab bg))
               (step (if (< l 0.5) (max dark-step (- dark-floor l)) light-step))
               (rad (* (or hue 0) (/ float-pi 180)))
               (floor (min 7.0 (* 0.85 (romacs-color-contrast fg bg))))
               (tint nil))
    (while (progn (setq tint (romacs-color-from-oklab
                              (romacs-color--oklch (+ l step) (if hue chroma 0.0) rad)))
                  (and (< (romacs-color-contrast fg tint) floor) (> (abs step) 0.006)))
      (setq step (* step 0.8)))
    tint))

(defun romacs-org-table--mix-step (bg fg dark-frac light-frac &optional min-dark-l)
  "Mix BG toward FG by DARK-FRAC on dark themes or LIGHT-FRAC on light ones.
Preserves BG's undertone; on near-black dark themes enforces MIN-DARK-L
in Oklch lightness so bands stay visible on pure-black backgrounds."
  (let* ((l (car (romacs-color-oklab bg))) (dark (< l 0.5))
         (frac (if dark dark-frac light-frac))
         (floor (min 7.0 (* 0.85 (romacs-color-contrast fg bg))))
         (tint (romacs-color-mix bg fg frac)))
    (when (and dark min-dark-l)
      (while (and (< (car (romacs-color-oklab tint)) min-dark-l) (< frac 0.30))
        (setq frac (+ frac 0.015) tint (romacs-color-mix bg fg frac))))
    (while (and (< (romacs-color-contrast fg tint) floor) (> frac 0.015))
      (setq frac (* frac 0.8) tint (romacs-color-mix bg fg frac)))
    tint))

(defun romacs-org-table-faces-derive (colours)
  "Pure table face specs ((FACE . ATTRS) ...) derived from COLOURS plist."
  (let ((bg (plist-get colours :bg)) (fg (plist-get colours :fg)) (accent (plist-get colours :accent)))
    (when (and bg fg)
      (let* ((hue (romacs-ui-faces--hue accent))
             (header-bg (romacs-org-table--mix-step bg fg 0.14 0.095 0.24))
             (alt-bg (romacs-org-table--mix-step bg fg 0.06 0.045 0.175))
             (active-bg (romacs-org-table--step-bg bg fg 0.055 0.20 -0.042 hue 0.042))
             (header-fg (romacs-ui-faces--on fg (list header-bg) 7.0))
             (cell-fg (romacs-ui-faces--on fg (list bg alt-bg) 7.0))
             (active-fg (romacs-ui-faces--on fg (list active-bg) 7.0))
             (rule-col (romacs-ui-faces--on (romacs-color-mix bg fg 0.24) (list bg alt-bg) 1.6))
             (accent-col (romacs-ui-faces--on (or accent fg) (list header-bg bg) 3.0)))
        `((romacs-org-table-header :background ,header-bg :foreground ,header-fg :weight bold)
          (romacs-org-table-header-ruled
           :background ,header-bg :foreground ,header-fg :weight bold
           :underline (:color ,accent-col :position t))
          (romacs-org-table-cell :foreground ,cell-fg)
          (romacs-org-table-row-alt :background ,alt-bg :foreground ,cell-fg)
          (romacs-org-table-row-active :background ,active-bg :foreground ,active-fg)
          (romacs-org-table-rule :foreground ,rule-col)
          (romacs-org-table-bottom-rule :underline (:color ,rule-col :position t)))))))

(defun romacs-org-table-faces-refresh (&rest _)
  "Refresh derived Org table surface faces for the current theme."
  (pcase-dolist (`(,face . ,attrs) (romacs-org-table-faces-derive (romacs-ui-faces-colours)))
    (romacs-faces-derive face attrs)))

(add-hook 'romacs-chrome-faces-functions #'romacs-org-table-faces-refresh)
(romacs-org-table-faces-refresh)

;;;; Pure parsing and inline formatting

(defun romacs-org-table--parse-line (line)
  "Parse raw Org table LINE into `hline' or a list of trimmed cell strings."
  (let ((trimmed (string-trim line)))
    (if (string-prefix-p "|-" trimmed) 'hline
      (mapcar #'string-trim
              (split-string (string-remove-prefix "|" (string-remove-suffix "|" trimmed)) "|")))))

(defconst romacs-org-table--inline-rules
  '(("\\[\\[\\([^][]+\\)\\]\\[\\([^][]+\\)\\]\\]" 2 org-link)
    ("\\(?:^\\|[[:space:]({\"'/-]\\)\\(\\*\\([^ \t\n*]\\(?:[^\n*]*?[^ \t\n*]\\)?\\)\\*\\)\\(?:$\\|[[:space:])},.;:!?\"'/-]\\)" 2 bold)
    ("\\(?:^\\|[[:space:]({\"'*]\\)\\(/\\([^ \t\n/]\\(?:[^\n/]*?[^ \t\n/]\\)?\\)/\\)\\(?:$\\|[[:space:])},.;:!?\"'*]\\)" 2 italic)
    ("\\(?:^\\|[[:space:]({\"']\\)\\(=\\([^ \t\n=]\\(?:[^\n=]*?[^ \t\n=]\\)?\\)=\\)\\(?:$\\|[[:space:])},.;:!?\"']\\)" 2 org-code)
    ("\\(?:^\\|[[:space:]({\"']\\)\\(~\\([^ \t\n~]\\(?:[^\n~]*?[^ \t\n~]\\)?\\)~\\)\\(?:$\\|[[:space:])},.;:!?\"']\\)" 2 org-verbatim)
    ("\\(?:^\\|[[:space:]({\"']\\)\\(_\\([^ \t\n_]\\(?:[^\n_]*?[^ \t\n_]\\)?\\)_\\)\\(?:$\\|[[:space:])},.;:!?\"']\\)" 2 underline)
    ("\\(?:^\\|[[:space:]({\"']\\)\\(\\+\\([^ \t\n+]\\(?:[^\n+]*?[^ \t\n+]\\)?\\)\\+\\)\\(?:$\\|[[:space:])},.;:!?\"']\\)" 2 (:strike-through t)))
  "Inline Org markup rules (REGEXP CONTENT-GROUP FACE) for table cells.")

(defconst romacs-org-table--arrows
  '(("<->" . "↔") ("->" . "→") ("<-" . "←") ("=>" . "⇒"))
  "ASCII directional arrows prettified inside table cells.")

(defun romacs-org-table--apply-inline-rule (text regexp group face)
  "Replace matches of REGEXP in TEXT with GROUP propertized in FACE."
  (let ((pos 0) (parts nil))
    (while (string-match regexp text pos)
      (let ((whole-beg (match-beginning (if (= group 2) (if (match-beginning 1) 1 0) 0)))
            (whole-end (match-end (if (= group 2) (if (match-end 1) 1 0) 0)))
            (body (match-string group text)))
        (when (string-prefix-p "\\[\\[" regexp)
          (setq whole-beg (match-beginning 0) whole-end (match-end 0)))
        (push (substring text pos whole-beg) parts)
        (let ((styled (copy-sequence body)))
          (add-face-text-property 0 (length styled) face nil styled)
          (push styled parts))
        (setq pos whole-end)))
    (push (substring text pos) parts)
    (apply #'concat (nreverse parts))))

(defun romacs-org-table--prettify-arrows (text)
  "Replace ASCII arrows in TEXT with crisp typographic glyphs."
  (let ((regexp (regexp-opt (mapcar #'car romacs-org-table--arrows) t))
        (pos 0) (parts nil))
    (while (string-match regexp text pos)
      (let ((beg (match-beginning 0))
            (end (match-end 0))
            (glyph (cdr (assoc (match-string 1 text) romacs-org-table--arrows))))
        (push (substring text pos beg) parts)
        (push (propertize glyph 'face 'romacs-org-table-arrow) parts)
        (setq pos end)))
    (push (substring text pos) parts)
    (apply #'concat (nreverse parts))))

(defun romacs-org-table-format-cell (text)
  "Format raw Org cell TEXT with inline faces, hidden markers, and arrows."
  (let ((out (copy-sequence text)))
    (pcase-dolist (`(,regexp ,group ,face) romacs-org-table--inline-rules)
      (setq out (romacs-org-table--apply-inline-rule out regexp group face)))
    (romacs-org-table--prettify-arrows out)))

;;;; Pure layout and wrapping

(defun romacs-org-table--display-width (text)
  "Visual column width of TEXT, accounting for wide fallback arrow glyphs."
  (+ (string-width text) (cl-count-if (lambda (c) (memq c '(?→ ?← ?↔ ?⇒))) text)))

(defun romacs-org-table--column-stats (rows ncols)
  "Return (MAX-WIDTHS . TYPICAL-WIDTHS) lists across formatted ROWS."
  (let ((maxw (make-vector ncols 1))
        (samples (make-vector ncols nil)))
    (dolist (row rows)
      (unless (eq row 'hline)
        (dotimes (i ncols)
          (let ((w (romacs-org-table--display-width (or (nth i row) ""))))
            (aset maxw i (max (aref maxw i) w))
            (push w (aref samples i))))))
    (let ((typical (make-vector ncols 1)))
      (dotimes (i ncols)
        (let* ((sorted (sort (copy-sequence (aref samples i)) #'<))
               (len (length sorted))
               (idx (min (max 0 (1- len)) (floor (* 0.75 len)))))
          (aset typical i (max 1 (or (nth idx sorted) 1)))))
      (cons (append maxw nil) (append typical nil)))))

(defun romacs-org-table--distribute-open (widths natural typical open rem)
  "Distribute REM columns proportionally across OPEN column indices."
  (let* ((weights (mapcar (lambda (i) (max 1 (/ (+ (* 2 (nth i natural)) (nth i typical)) 3))) open))
         (total-w (apply #'+ weights))
         (used 0))
    (cl-mapc (lambda (i w)
               (let* ((minw (min (nth i natural) romacs-org-table-min-column-width))
                      (alloc (min (nth i natural) (max minw (/ (* rem w) total-w)))))
                 (aset widths i alloc)
                 (setq used (+ used alloc))))
             open weights)
    (let ((extra (- rem used)))
      (while (> extra 0)
        (let ((target (cl-find-if
                       (lambda (i) (< (aref widths i) (nth i natural)))
                       (sort (copy-sequence open)
                             (lambda (a b) (> (- (nth a natural) (aref widths a))
                                              (- (nth b natural) (aref widths b))))))))
          (if (not target)
              (setq extra 0)
            (aset widths target (1+ (aref widths target)))
            (setq extra (1- extra))))))))

(defun romacs-org-table-solve-widths (natural typical budget)
  "Compute column widths fitting BUDGET from NATURAL and TYPICAL widths.
Columns that fit their natural width keep it; overflowing columns share
remaining space weighted by their typical and max widths."
  (let* ((ncols (length natural))
         ;; 1 left pad + 1 right pad + 3 cols (" │ ") between columns.
         (overhead (+ 2 (* 3 (max 0 (1- ncols)))))
         (avail (max (* ncols romacs-org-table-min-column-width) (- budget overhead))))
    (if (<= (apply #'+ natural) avail)
        (copy-sequence natural)
      (let* ((widths (vconcat (make-list ncols nil)))
             (rem avail)
             (open (number-sequence 0 (1- ncols)))
             (changed t))
        (while (and changed open)
          (setq changed nil)
          (let ((share (/ rem (length open))))
            (dolist (i (copy-sequence open))
              (when (<= (nth i natural) share)
                (aset widths i (nth i natural))
                (setq rem (- rem (nth i natural))
                      open (delq i open)
                      changed t)))))
        (when open (romacs-org-table--distribute-open widths natural typical open rem))
        (append widths nil)))))

(defun romacs-org-table--break-token (token width)
  "Split propertized TOKEN into chunks of at most WIDTH display columns."
  (if (<= (romacs-org-table--display-width token) width)
      (list token)
    (let ((chunks nil) (i 0) (len (length token)))
      (while (< i len)
        (let ((end (1+ i)))
          (while (and (< end len) (<= (romacs-org-table--display-width (substring token i (1+ end))) width))
            (setq end (1+ end)))
          (push (substring token i end) chunks)
          (setq i end)))
      (nreverse chunks))))

(defun romacs-org-table-wrap-cell (text width)
  "Word-wrap propertized TEXT into lines at most WIDTH columns wide."
  (let ((tokens (split-string text "[ \t]+" t))
        (lines nil)
        (cur nil)
        (cur-w 0))
    (dolist (raw tokens)
      (dolist (tok (romacs-org-table--break-token raw width))
        (let ((tw (romacs-org-table--display-width tok)))
          (cond
           ((null cur) (setq cur tok cur-w tw))
           ((<= (+ cur-w 1 tw) width)
            (setq cur (concat cur " " tok) cur-w (+ cur-w 1 tw)))
           (t (push cur lines) (setq cur tok cur-w tw))))))
    (when cur (push cur lines))
    (or (nreverse lines) (list ""))))

(defun romacs-org-table--pad (text width)
  "Pad propertized TEXT with trailing spaces to WIDTH display columns."
  (let ((gap (- width (romacs-org-table--display-width text))))
    (if (> gap 0) (concat text (make-string gap ?\s)) text)))

(defun romacs-org-table--render-line (cells widths row-face bottom-face indent)
  "Render one visual line of CELLS padded to WIDTHS in ROW-FACE and BOTTOM-FACE."
  (let* ((sep "   ")
         (body (mapconcat #'identity
                          (cl-mapcar #'romacs-org-table--pad cells widths)
                          sep))
         (line (concat " " body " ")))
    (add-face-text-property 0 (length line) (or row-face 'romacs-org-table-cell) t line)
    (when bottom-face
      (add-face-text-property 0 (length line) bottom-face t line))
    (concat indent line)))

(defun romacs-org-table-render-row (cells widths &optional kind indent bottom-p)
  "Render formatted CELLS into WIDTHS as a (possibly multi-line) display string.
KIND is `header', `header-ruled', `alt', `active', or nil.  INDENT is leading
whitespace.  When BOTTOM-P is non-nil, add a quiet bottom rule on the last line."
  (let* ((indent (or indent ""))
         (wrapped (cl-mapcar #'romacs-org-table-wrap-cell cells widths))
         (height (apply #'max 1 (mapcar #'length wrapped)))
         (row-face (pcase kind
                     ((or 'header 'header-ruled) 'romacs-org-table-header)
                     ('alt 'romacs-org-table-row-alt)
                     ('active 'romacs-org-table-row-active)
                     (_ 'romacs-org-table-cell))))
    (mapconcat
     (lambda (r)
       (let ((last-line (= r (1- height))))
         (romacs-org-table--render-line
          (mapcar (lambda (col-lines) (or (nth r col-lines) "")) wrapped)
          widths
          (if (and last-line (eq kind 'header-ruled)) 'romacs-org-table-header-ruled row-face)
          (and last-line bottom-p 'romacs-org-table-bottom-rule)
          indent)))
     (number-sequence 0 (1- height))
     "\n")))

(defun romacs-org-table--span (widths)
  "Total display column width of a rendered table for column WIDTHS."
  (+ (apply #'+ widths) (* 3 (max 0 (1- (length widths)))) 2))

(defun romacs-org-table-render-hline (widths &optional indent)
  "Render a fallback string for an interior table rule of WIDTHS."
  (concat (or indent "")
          (propertize (make-string (romacs-org-table--span widths) ?─)
                      'face 'romacs-org-table-rule)))

;;;; Buffer scanning and overlay management

(defvar-local romacs-org-table--editing nil
  "Cons (BEG-MARKER . END-MARKER) of the table currently open raw for editing.")

(defvar-local romacs-org-table--active-row nil
  "Overlay of the table row currently highlighted at point, or nil.")

(defvar-local romacs-org-table--last-width nil
  "Last window body width used to fit tables in this buffer.")

(defvar-local romacs-org-table--refresh-timer nil
  "Idle timer coalescing table refreshes after edits.")

(defconst romacs-org-table--raw-keywords
  '(("^[ \t]*|[-+]+|[ \t]*$" (0 'romacs-ui-rule-label t))
    ("^[ \t]*|" ("|" (line-beginning-position) nil (0 'romacs-ui-rule-label t))))
  "Keep raw table pipes and hlines quiet while cell text stays crisp.")

(defvar-local romacs-org-table--raw-remap nil
  "Face-remap cookie keeping raw Org table cell text at primary contrast.")

(defun romacs-org-table--budget ()
  "Available character width for fitting tables flush with the window edge."
  (let ((win (or (get-buffer-window (current-buffer) t) (selected-window))))
    (max 40 (if (and win (window-live-p win)) (window-body-width win) 80))))

(defun romacs-org-table--line-p ()
  "Non-nil when point's line is an Org table line: `|' after its indentation."
  (save-excursion (beginning-of-line) (skip-chars-forward " \t") (eq (char-after) ?|)))

(defun romacs-org-table--overlays-in (beg end)
  "The table overlays over BEG..END, found by position rather than a list."
  (cl-remove-if-not (lambda (ov) (overlay-get ov 'romacs-org-table)) (overlays-in beg end)))

(defun romacs-org-table--in-block-p (pos)
  "Non-nil when POS lies inside a `#+begin_' block, where tables stay raw."
  (save-excursion
    (goto-char pos)
    (beginning-of-line)
    (and (re-search-backward "^[ \t]*#\\+\\(begin\\|BEGIN\\|end\\|END\\)_" nil t)
         (member (match-string 1) '("begin" "BEGIN")))))

(defun romacs-org-table--collect-block (start)
  "Collect contiguous table lines starting at START.
Return plist (:beg BEG :end END :indent STR :lines ((BOL EOL PARSED) ...))."
  (save-excursion
    (goto-char start)
    (let ((indent (progn (looking-at "^\\([ \t]*\\)|") (match-string-no-properties 1)))
          (lines nil)
          (end start))
      (while (and (not (eobp)) (looking-at "^[ \t]*|"))
        (let ((bol (line-beginning-position))
              (eol (line-end-position)))
          (push (list bol eol (romacs-org-table--parse-line
                               (buffer-substring-no-properties bol eol)))
                lines)
          (setq end eol)
          (forward-line 1)))
      (list :beg start :end end :indent indent :lines (nreverse lines)))))

(defun romacs-org-table--scan-blocks ()
  "Scan current buffer for Org table blocks outside `#+begin_' blocks."
  (save-excursion
    (goto-char (point-min))
    (let ((in-block nil) (blocks nil))
      (while (not (eobp))
        (cond
         ((looking-at "^[ \t]*#\\+\\(?:begin\\|BEGIN\\)_") (setq in-block t))
         ((looking-at "^[ \t]*#\\+\\(?:end\\|END\\)_") (setq in-block nil))
         ((and (not in-block) (looking-at "^[ \t]*|"))
          (let ((blk (romacs-org-table--collect-block (line-beginning-position))))
            (push blk blocks)
            (goto-char (plist-get blk :end)))))
        (forward-line 1))
      (nreverse blocks))))

(defun romacs-org-table--header-cutoff (lines)
  "Index of the first interior hline in LINES (after header rows), or nil."
  (let ((data (lambda (l) (not (eq (nth 2 l) 'hline)))) (seen nil))
    (cl-loop for (line . rest) on lines for idx from 0
             when (funcall data line) do (setq seen t)
             when (and seen (not (funcall data line)) (cl-some data rest)) return idx)))

(defun romacs-org-table--editing-contains-p (beg end)
  "Return non-nil if raw-editing range covers [BEG, END]."
  (and romacs-org-table--editing
       (marker-buffer (car romacs-org-table--editing))
       (marker-buffer (cdr romacs-org-table--editing))
       (<= (car romacs-org-table--editing) end)
       (>= (cdr romacs-org-table--editing) beg)))

(defun romacs-org-table--row-kind (row idx header-idx body-num)
  "Classify ROW at IDX against HEADER-IDX and BODY-NUM."
  (cond ((eq row 'hline) 'hline)
        ((and header-idx (= idx (1- header-idx))) 'header-ruled)
        ((and header-idx (< idx header-idx)) 'header)
        ((cl-oddp body-num) 'alt)
        (t nil)))

(defun romacs-org-table--make-overlay (bol eol row widths kind collapse-p bottom-p indent)
  "Create one fitted row overlay covering BOL..EOL."
  (let ((ov (make-overlay bol (if collapse-p (min (point-max) (1+ eol)) eol) nil t nil)))
    (overlay-put ov 'romacs-org-table t)
    (overlay-put ov 'evaporate t)
    (overlay-put ov 'priority 10)
    (cond
     (collapse-p
      (overlay-put ov 'romacs-org-table-meta (list :row 'hline :kind 'hline))
      (overlay-put ov 'invisible t))
     ((eq row 'hline)
      (let ((disp (if (display-graphic-p)
                      (list 'space :width (romacs-org-table--span widths) :rule 'hairline)
                    (romacs-org-table-render-hline widths indent))))
        (when (display-graphic-p)
          (unless (string-empty-p indent) (overlay-put ov 'before-string indent))
          (overlay-put ov 'face 'romacs-org-table-rule))
        (overlay-put ov 'romacs-org-table-meta (list :row 'hline :kind 'hline :disp disp))
        (overlay-put ov 'display disp)))
     (t
      (let ((disp (romacs-org-table-render-row row widths kind indent bottom-p)))
        (overlay-put ov 'romacs-org-table-meta
                     (list :row row :widths widths :kind kind :indent indent :bottom bottom-p :disp disp))
        (overlay-put ov 'display disp))))))

(defun romacs-org-table--format-rows (lines)
  "Format and column-pad parsed rows in LINES."
  (let* ((formatted (mapcar (lambda (l)
                              (let ((p (nth 2 l)))
                                (if (eq p 'hline) 'hline
                                  (mapcar #'romacs-org-table-format-cell p))))
                            lines))
         (ncols (apply #'max 1 (mapcar (lambda (r) (if (eq r 'hline) 0 (length r))) formatted))))
    (cons ncols
          (mapcar (lambda (r)
                    (if (eq r 'hline) 'hline
                      (append r (make-list (max 0 (- ncols (length r))) ""))))
                  formatted))))

(defun romacs-org-table--render-block (block budget)
  "Create fitted display overlays for table BLOCK within BUDGET columns."
  (let ((beg (plist-get block :beg))
        (end (plist-get block :end)))
    (unless (romacs-org-table--editing-contains-p beg end)
      (pcase-let* ((indent (plist-get block :indent))
                   (lines (plist-get block :lines))
                   (`(,ncols . ,rows) (romacs-org-table--format-rows lines))
                   (stats (romacs-org-table--column-stats rows ncols))
                   (widths (romacs-org-table-solve-widths
                            (car stats) (cdr stats)
                            (max 32 (- budget (string-width indent)))))
                   (header-idx (romacs-org-table--header-cutoff lines))
                   (last-row (cl-position-if-not (lambda (r) (eq r 'hline)) rows :from-end t))
                   (body-num 0)
                   (idx 0))
        (cl-mapc
         (lambda (line row)
           (let* ((kind (romacs-org-table--row-kind row idx header-idx body-num))
                  (collapse (and header-idx (= idx header-idx)))
                  (bottom (and last-row (= idx last-row))))
             (unless (or (eq row 'hline) (memq kind '(header header-ruled)))
               (setq body-num (1+ body-num)))
             (romacs-org-table--make-overlay
              (nth 0 line) (nth 1 line) row widths kind collapse bottom indent)
             (setq idx (1+ idx))))
         lines rows)))))

(defun romacs-org-table--clear (&optional beg end)
  "Remove the Org table overlays over BEG..END, by default all, narrowed or not."
  (save-restriction
    (unless beg (widen))
    (mapc #'delete-overlay (romacs-org-table--overlays-in (or beg (point-min)) (or end (point-max)))))
  (unless (and romacs-org-table--active-row (overlay-buffer romacs-org-table--active-row))
    (setq romacs-org-table--active-row nil)))

(defun romacs-org-table-refresh ()
  "Rebuild all fitted Romacs UI Org table overlays in the current buffer."
  (interactive)
  (when (bound-and-true-p romacs-org-table-mode)
    (save-restriction
      (widen)
      (romacs-org-table--clear)
      (let ((budget (romacs-org-table--budget)))
        (setq romacs-org-table--last-width budget)
        (dolist (block (romacs-org-table--scan-blocks)) (romacs-org-table--render-block block budget))))
    (romacs-org-table--update-active-row)))

(defun romacs-org-table--refresh-range (beg end)
  "Re-render only the tables with a line in BEG..END; the rest keep their overlays.
A table the edit merged into a neighbour is re-rendered whole."
  (unless (romacs-org-table--in-block-p beg)
    (save-excursion
      (goto-char beg)
      (beginning-of-line)
      (let ((budget (romacs-org-table--budget)))
        (while (and (<= (point) end) (not (eobp)))
          (when-let* ((bounds (romacs-org-table--block-bounds-at (point))))
            (romacs-org-table--clear (car bounds) (cdr bounds))
            (romacs-org-table--render-block
             (romacs-org-table--collect-block (car bounds)) budget)
            (goto-char (cdr bounds)))
          (forward-line 1))))))

;;;; Seamless active-row highlight and raw editing

(defconst romacs-org-table--nav-commands
  '(next-line previous-line forward-char backward-char move-beginning-of-line
    move-end-of-line beginning-of-visual-line end-of-visual-line
    forward-word backward-word scroll-up-command scroll-down-command
    recenter-top-bottom mwheel-scroll pixel-scroll-precision mouse-set-point
    other-window handle-switch-frame ignore romacs-org-table-toggle-raw
    org-next-visible-heading org-previous-visible-heading
    org-forward-heading-same-level org-backward-heading-same-level
    outline-up-heading isearch-forward isearch-backward
    beginning-of-buffer end-of-buffer romacs-mode-menu)
  "Commands that navigate a rendered table without opening it raw.")

(defun romacs-org-table--overlay-at (pos)
  "Return the `romacs-org-table' overlay at POS, or at a row's end the row's.
O(1) off tables: a line not starting with `|' is never looked up."
  (save-excursion
    (goto-char pos)
    (cl-flet ((at (p) (cl-find-if (lambda (ov) (overlay-get ov 'romacs-org-table)) (overlays-at p))))
      (and (romacs-org-table--line-p)
           (or (at pos) (and (eolp) (not (bolp)) (at (1- pos))))))))

(defun romacs-org-table--set-row-active (ov active)
  "Set OV's display to highlighted when ACTIVE, else its resting display."
  (when (and ov (overlay-buffer ov))
    (let* ((meta (overlay-get ov 'romacs-org-table-meta))
           (kind (plist-get meta :kind)))
      (unless (memq kind '(hline header header-ruled))
        (overlay-put ov 'display
                     (if active
                         (romacs-org-table-render-row
                          (plist-get meta :row) (plist-get meta :widths)
                          'active (plist-get meta :indent) (plist-get meta :bottom))
                       (plist-get meta :disp)))))))

(defun romacs-org-table--update-active-row ()
  "Highlight the rendered table row at point, clearing the previous one."
  (let ((cur (romacs-org-table--overlay-at (point))))
    (unless (eq cur romacs-org-table--active-row)
      (romacs-org-table--set-row-active romacs-org-table--active-row nil)
      (setq romacs-org-table--active-row cur)
      (romacs-org-table--set-row-active cur t))))

(defun romacs-org-table--block-bounds-at (pos)
  "Return (BEG . END) of the contiguous Org table block at POS, or nil."
  (save-excursion
    (goto-char pos)
    (beginning-of-line)
    (when (romacs-org-table--line-p)
      (let ((beg (point)) (end (line-end-position)))
        (while (and (not (bobp)) (save-excursion (forward-line -1) (looking-at-p "^[ \t]*|")))
          (forward-line -1) (setq beg (line-beginning-position)))
        (goto-char pos)
        (while (and (zerop (forward-line 1)) (looking-at-p "^[ \t]*|"))
          (setq end (line-end-position)))
        (cons beg end)))))

(defun romacs-org-table--transition-flash (beg end &optional duration-ms)
  "Wash BEG..END with a subtle one-shot GPU flash when motion is active."
  (when (and romacs-org-table-transition-motion (display-graphic-p)
             (fboundp 'romacs-animate-motion-p) (romacs-animate-motion-p) (< beg end))
    (let ((flash-end (save-excursion (goto-char beg) (min end (line-end-position)))))
      (when (> flash-end beg)
        (romacs-ui-flash beg flash-end :face 'romacs-ui-flash :duration-ms (or duration-ms 260))))))

(defun romacs-org-table--clear-editing ()
  "Detach and clear raw-editing markers."
  (when romacs-org-table--editing
    (set-marker (car romacs-org-table--editing) nil)
    (set-marker (cdr romacs-org-table--editing) nil)
    (setq romacs-org-table--editing nil)))

(defun romacs-org-table--grow-editing (bounds)
  "Grow the raw-editing range to cover BOUNDS too.  It never shrinks, so
every fragment of a table split while raw renders when point leaves."
  (pcase-let ((`(,beg . ,end) romacs-org-table--editing))
    (set-marker beg (min beg (car bounds)))
    (set-marker end (max end (cdr bounds)))))

(defun romacs-org-table--enter-editing (beg end &optional flash)
  "Mark table BEG..END as raw-editing and clear its overlays."
  (romacs-org-table--clear-editing)
  (setq romacs-org-table--editing (cons (copy-marker beg nil) (copy-marker end t)))
  (romacs-org-table--clear beg end)
  (when flash (romacs-org-table--transition-flash beg end 180)))

(defun romacs-org-table--open-raw (ov)
  "Clear overlays for OV's table block so the user edits raw Org text."
  (pcase-let ((`(,beg . ,end) (romacs-org-table--block-bounds-at (overlay-start ov))))
    (romacs-org-table--enter-editing beg end t)))

(defun romacs-org-table--pre-command ()
  "Open the table at point raw before an editing or table command runs."
  (when-let* ((ov (romacs-org-table--overlay-at (point))))
    (unless (or (memq this-command romacs-org-table--nav-commands)
                (and (symbolp this-command)
                     (string-prefix-p "scroll-" (symbol-name this-command))))
      (romacs-org-table--open-raw ov))))

(defvar-local romacs-org-table--settle-timers nil
  "One-shot timers running the table crystallize settle cascade.")

(defun romacs-org-table--point-in-editing-p ()
  "Return non-nil if point is still on a table line of the raw-editing table."
  (and (romacs-org-table--line-p)
       (romacs-org-table--editing-contains-p (1- (line-beginning-position)) (1+ (line-end-position)))))

(defun romacs-org-table--cancel-settle-timers ()
  "Cancel any pending table crystallize cascade timers."
  (dolist (tm romacs-org-table--settle-timers)
    (when (timerp tm) (cancel-timer tm)))
  (setq romacs-org-table--settle-timers nil))

(defun romacs-org-table--cascade-row (buf ov delay)
  "Briefly highlight OV in BUF starting at DELAY seconds, then settle."
  (push (run-at-time delay nil (lambda ()
                                 (when (and (buffer-live-p buf) (overlay-buffer ov))
                                   (with-current-buffer buf (romacs-org-table--settle-row buf ov)))))
        romacs-org-table--settle-timers))

(defun romacs-org-table--settle-row (buf ov)
  "Highlight OV now and schedule its settle in BUF."
  (romacs-org-table--set-row-active ov t)
  (push (run-at-time 0.14 nil (lambda ()
                                (when (and (buffer-live-p buf) (overlay-buffer ov))
                                  (with-current-buffer buf
                                    (unless (eq ov romacs-org-table--active-row)
                                      (romacs-org-table--set-row-active ov nil))))))
        romacs-org-table--settle-timers))

(defun romacs-org-table--crystallize-pulse (beg end)
  "Ripple a smooth top-to-bottom settle cascade over rows in BEG..END."
  (when (and romacs-org-table-transition-motion (display-graphic-p)
             (fboundp 'romacs-animate-motion-p) (romacs-animate-motion-p))
    (romacs-org-table--cancel-settle-timers)
    (let ((ovs nil) (buf (current-buffer)) (idx 0))
      (dolist (ov (romacs-org-table--overlays-in beg (1+ end)))
        (unless (memq (plist-get (overlay-get ov 'romacs-org-table-meta) :kind)
                      '(hline header header-ruled))
          (push ov ovs)))
      (dolist (ov (sort ovs (lambda (a b) (< (overlay-start a) (overlay-start b)))))
        (when (< idx 6)
          (romacs-org-table--cascade-row buf ov (* idx 0.032))
          (setq idx (1+ idx)))))))

(defun romacs-org-table--post-command ()
  "Re-fit a raw-edited table once point leaves it, with a subtle transition."
  (when romacs-org-table--editing
    (let ((beg (car romacs-org-table--editing))
          (end (cdr romacs-org-table--editing)))
      (if (romacs-org-table--point-in-editing-p)
          ;; Keep editing range covering rows the user inserts.
          (when-let* ((bounds (romacs-org-table--block-bounds-at (point))))
            (romacs-org-table--grow-editing bounds))
        (let ((flash-beg (and (marker-buffer beg) (marker-position beg)))
              (flash-end (and (marker-buffer end) (marker-position end))))
          (romacs-org-table--clear-editing)
          (if (not (and flash-beg flash-end))
              (romacs-org-table-refresh)
            (romacs-org-table--refresh-range flash-beg flash-end)
            (romacs-org-table--crystallize-pulse flash-beg flash-end))))))
  (romacs-org-table--update-active-row))

(defun romacs-org-table--may-change-tables-p (beg end old-len)
  "Non-nil when an edit of BEG..END replacing OLD-LEN chars may change a table:
its lines hold `|' or a `#+' fence, or it deleted more than one character."
  (or (> old-len 1)
      (save-excursion
        (goto-char beg)
        (beginning-of-line)
        (re-search-forward "|\\|#\\+" (save-excursion (goto-char end) (line-end-position)) t))))

(defun romacs-org-table--schedule-refresh (beg end old-len)
  "Enter smooth raw editing when typing inside a table; else coalesce refresh.
Prose typing arms nothing: only an edit that may change a table does."
  (when romacs-org-table-mode
    (if-let* ((bounds (and (<= (line-beginning-position) beg (1+ (line-end-position)))
                           (romacs-org-table--block-bounds-at (point)))))
        ;; Human is actively typing a new or existing table: keep it raw
        ;; until point leaves so overlays never jump under their cursor.
        (if romacs-org-table--editing
            (romacs-org-table--grow-editing bounds)
          (romacs-org-table--enter-editing (car bounds) (cdr bounds) nil))
      (when (and (not romacs-org-table--editing)
                 (romacs-org-table--may-change-tables-p beg end old-len))
        (when (timerp romacs-org-table--refresh-timer) (cancel-timer romacs-org-table--refresh-timer))
        (let ((buf (current-buffer)))
          (setq romacs-org-table--refresh-timer
                (run-with-idle-timer
                 0.12 nil (lambda () (when (buffer-live-p buf)
                                       (with-current-buffer buf
                                         (setq romacs-org-table--refresh-timer nil)
                                         (unless romacs-org-table--editing (romacs-org-table-refresh))))))))))))

(defun romacs-org-table--window-resized (frame)
  "Reflow tables in buffers shown in FRAME whose window width changed."
  (dolist (win (window-list frame 'nomini))
    (let ((buf (window-buffer win)))
      (when (buffer-local-value 'romacs-org-table-mode buf)
        (with-current-buffer buf
          (unless (eql (max 40 (window-body-width win)) romacs-org-table--last-width)
            (romacs-org-table-refresh)))))))

;;;###autoload
(defun romacs-org-table-toggle-raw ()
  "Toggle raw editing for the Org table at point."
  (interactive nil org-mode)
  (cond
   (romacs-org-table--editing
    (romacs-org-table--clear-editing)
    (romacs-org-table-refresh))
   ((when-let* ((ov (romacs-org-table--overlay-at (point))))
      (romacs-org-table--open-raw ov) t))
   (t (user-error "Point is not on a rendered Org table"))))

(defun romacs-org-table--teardown ()
  "Remove all hooks, timers, markers, and overlays owned by Org tables."
  (remove-hook 'pre-command-hook #'romacs-org-table--pre-command t)
  (remove-hook 'post-command-hook #'romacs-org-table--post-command t)
  (remove-hook 'after-change-functions #'romacs-org-table--schedule-refresh t)
  (unless (cl-some (lambda (b) (and (not (eq b (current-buffer)))
                                    (buffer-local-value 'romacs-org-table-mode b)))
                   (buffer-list))
    (remove-hook 'window-size-change-functions #'romacs-org-table--window-resized))
  (when romacs-org-table--raw-remap
    (face-remap-remove-relative romacs-org-table--raw-remap)
    (setq romacs-org-table--raw-remap nil))
  (font-lock-remove-keywords nil romacs-org-table--raw-keywords)
  (when (timerp romacs-org-table--refresh-timer) (cancel-timer romacs-org-table--refresh-timer))
  (romacs-org-table--cancel-settle-timers)
  (setq romacs-org-table--refresh-timer nil)
  (romacs-org-table--clear-editing)
  (romacs-org-table--clear)
  (font-lock-flush))

;;;###autoload
(define-minor-mode romacs-org-table-mode
  "Render Org tables as responsive Romacs UI surfaces."
  :global nil
  :group 'romacs-org-table
  (if romacs-org-table-mode
      (progn
        (setq romacs-org-table--raw-remap (face-remap-add-relative 'org-table 'romacs-org-table-cell))
        (font-lock-add-keywords nil romacs-org-table--raw-keywords 'append)
        (font-lock-flush)
        (add-hook 'pre-command-hook #'romacs-org-table--pre-command nil t)
        (add-hook 'post-command-hook #'romacs-org-table--post-command nil t)
        (add-hook 'after-change-functions #'romacs-org-table--schedule-refresh nil t)
        (add-hook 'window-size-change-functions #'romacs-org-table--window-resized)
        (romacs-org-table-refresh))
    (romacs-org-table--teardown)))

(provide 'romacs-org-table)
;;; romacs-org-table.el ends here

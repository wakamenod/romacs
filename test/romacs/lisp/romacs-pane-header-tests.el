;;; romacs-pane-header-tests.el --- Pane header segments, faces and clicks  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The pane header's Lisp side (lisp/ui/romacs-pane-header.el): a failing
;; user segment leaves its hook alone (#207), `romacs-pane-header' per
;; buffer, column modes, the diagnostics segment, the style's frame
;; parameter, clicks, and the derived faces' contrast on every theme
;; family, dimmed or not, with no colour written in.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'romacs-pane-header)
(require 'romacs-chrome)

(defvar romacs-pane-header-tests--computed 0
  "How many times the signalling segment was computed.")
(defvar romacs-pane-header--seg-test-signalling)
(defvar romacs-classic-chrome)

(defvar romacs-pane-header--seg-editing)

(ert-deftest romacs-pane-header-evil-echo-follows-pane-indicator ()
  (require 'evil)
  (require 'romacs-editing-style)
  (let ((was (default-value 'evil-echo-state))
        (header romacs-pane-header-mode))
    (unwind-protect
        (progn
          (setq-default evil-echo-state t)
          (romacs-pane-header-mode 1)
          (romacs-set-editing-style 'vim)
          (should-not (default-value 'evil-echo-state))
          (romacs-pane-header-mode -1)
          (should (default-value 'evil-echo-state))
          (romacs-pane-header-mode 1)
          (should-not (default-value 'evil-echo-state))
          (romacs-set-editing-style 'emacs)
          (should (default-value 'evil-echo-state)))
      (romacs-set-editing-style 'emacs)
      (romacs-pane-header-mode (if header 1 -1))
      (setq-default evil-echo-state was))))

(ert-deftest romacs-pane-header-follows-local-evil-state ()
  (require 'evil)
  (let ((was (bound-and-true-p romacs-pane-header-mode)))
    (unwind-protect
        (with-temp-buffer
          (rename-buffer (generate-new-buffer-name "State indicator"))
          (romacs-pane-header-mode 1)
          (should-not romacs-pane-header--seg-editing)
          (evil-local-mode 1)
          (dolist (state '(normal visual insert motion emacs))
            (evil-change-state state)
            (should (equal (string-trim romacs-pane-header--seg-editing)
                           (upcase (symbol-name state))))
            (should (get-text-property 0 'face romacs-pane-header--seg-editing)))
          (evil-local-mode -1)
          (should-not romacs-pane-header--seg-editing))
      (unless was (romacs-pane-header-mode -1)))))

(ert-deftest romacs-pane-header-a-failing-segment-leaves-its-hook-alone ()
  (let ((file (make-temp-file "romacs-pane-header" nil ".txt" "one\n"))
        (saved romacs-pane-header-segments)
        (was (bound-and-true-p romacs-pane-header-mode)))
    (unwind-protect
        (with-current-buffer (find-file-noselect file)
          (unwind-protect
              (progn
                (setq romacs-pane-header-tests--computed 0)
                (romacs-pane-header-mode 1)
                (setopt romacs-pane-header-segments
                        (append saved
                                `((test-signalling
                                   :function ,(lambda ()
                                                (cl-incf romacs-pane-header-tests--computed)
                                                (error "Segment failure"))
                                   :on (after-revert-hook)))))
                (should-not romacs-pane-header--seg-test-signalling)
                (with-temp-file file (insert "two\n"))
                (let ((before romacs-pane-header-tests--computed))
                  (should-not (condition-case err (progn (revert-buffer t t) nil) (error err)))
                  (should (> romacs-pane-header-tests--computed before)))
                (should (equal (buffer-string) "two\n")))
            (set-buffer-modified-p nil)
            (kill-buffer)))
      (setopt romacs-pane-header-segments saved)
      (romacs-pane-header-mode (if was 1 -1))
      (delete-file file))))

(ert-deftest romacs-pane-header-the-old-names-still-work ()
  (let ((saved romacs-pane-header-name-width))
    (unwind-protect
        (progn (setq romacs-status-bar-name-width 12)
               (should (= romacs-pane-header-name-width 12)))
      (setq romacs-pane-header-name-width saved)))
  (should (eq (indirect-function 'romacs-mode-line-mode) (indirect-function 'romacs-pane-header-mode))))

;;;; `romacs-pane-header' per buffer

(ert-deftest romacs-pane-header-is-auto-unless-a-buffer-says ()
  (with-temp-buffer
    (should (eq romacs-pane-header 'auto))
    (setq-local romacs-pane-header nil)
    (should-not romacs-pane-header))
  (with-temp-buffer (should (eq romacs-pane-header 'auto)))
  (should (get 'romacs-pane-header 'risky-local-variable)))

(ert-deftest romacs-pane-header-shows-under-a-column-header-line ()
  (dolist (mode '(tabulated-list-mode ibuffer-mode proced-mode))
    (with-temp-buffer
      (let ((major-mode mode))
        (romacs-pane-header--column-mode)
        (should (eq romacs-pane-header t)))))
  (with-temp-buffer
    (fundamental-mode)
    (romacs-pane-header--column-mode)
    (should (eq romacs-pane-header 'auto))))

(ert-deftest romacs-pane-header-a-column-mode-keeps-what-the-buffer-chose ()
  (dolist (chosen '(nil t embed below replace))
    (with-temp-buffer
      (tabulated-list-mode)
      (setq-local romacs-pane-header chosen)
      (romacs-pane-header--column-mode)
      (should (eq romacs-pane-header chosen)))))

(ert-deftest romacs-pane-header-the-ruler-shows-it-and-gives-it-back ()
  (let ((romacs-pane-header-column-modes '(ruler-mode)) (ruler-mode t))
    ;; No value of its own: none again after.
    (with-temp-buffer
      (romacs-pane-header--ruler)
      (should (eq romacs-pane-header t))
      (setq ruler-mode nil)
      (romacs-pane-header--ruler)
      (should-not (local-variable-p 'romacs-pane-header)))
    ;; Its own `auto': that again after.
    (setq ruler-mode t)
    (with-temp-buffer
      (setq-local romacs-pane-header 'auto)
      (romacs-pane-header--ruler)
      (romacs-pane-header--ruler)
      (should (eq romacs-pane-header t))
      (setq ruler-mode nil)
      (romacs-pane-header--ruler)
      (should (local-variable-p 'romacs-pane-header))
      (should (eq romacs-pane-header 'auto)))
    ;; An explicit choice: left alone either way.
    (dolist (chosen '(nil t))
      (setq ruler-mode t)
      (with-temp-buffer
        (setq-local romacs-pane-header chosen)
        (romacs-pane-header--ruler)
        (should (eq romacs-pane-header chosen))
        (setq ruler-mode nil)
        (romacs-pane-header--ruler)
        (should (local-variable-p 'romacs-pane-header))
        (should (eq romacs-pane-header chosen))))))

(ert-deftest romacs-pane-header-org-column-view-shows-it-and-gives-it-back ()
  (require 'org-colview)
  (with-temp-buffer
    (setq-local romacs-pane-header 'auto)
    (org-columns--show-pane-header)
    (org-columns--show-pane-header)
    (should (eq romacs-pane-header t))
    (org-columns--restore-pane-header)
    (should (local-variable-p 'romacs-pane-header))
    (should (eq romacs-pane-header 'auto)))
  (with-temp-buffer
    (org-columns--show-pane-header)
    (should (eq romacs-pane-header t))
    (org-columns--restore-pane-header)
    (should-not (local-variable-p 'romacs-pane-header)))
  (dolist (chosen '(nil t embed below replace))
    (with-temp-buffer
      (setq-local romacs-pane-header chosen)
      (org-columns--show-pane-header)
      (should (eq romacs-pane-header chosen))
      (org-columns--restore-pane-header)
      (should (local-variable-p 'romacs-pane-header))
      (should (eq romacs-pane-header chosen)))))

(ert-deftest romacs-pane-header-a-choice-made-while-the-ruler-shows-stands ()
  ;; Chosen while the ruler showed it: the ruler going gives nothing back.
  (let ((romacs-pane-header-column-modes '(ruler-mode)))
    (dolist (own '(none auto))
      (with-temp-buffer
        (unless (eq own 'none) (setq-local romacs-pane-header own))
        (let ((ruler-mode t)) (romacs-pane-header--ruler))
        (should (eq romacs-pane-header t))
        (setq-local romacs-pane-header nil)
        (let ((ruler-mode nil)) (romacs-pane-header--ruler))
        (should (local-variable-p 'romacs-pane-header))
        (should-not romacs-pane-header)
        (should-not (local-variable-p 'romacs-pane-header--before-ruler))))))

(ert-deftest romacs-pane-header-a-choice-made-in-org-column-view-stands ()
  (require 'org-colview)
  (dolist (own '(none auto))
    (with-temp-buffer
      (unless (eq own 'none) (setq-local romacs-pane-header own))
      (org-columns--show-pane-header)
      (should (eq romacs-pane-header t))
      (setq-local romacs-pane-header nil)
      (org-columns--restore-pane-header)
      (should (local-variable-p 'romacs-pane-header))
      (should-not romacs-pane-header)
      (should-not (local-variable-p 'org-columns--previous-pane-header)))))

;;;; Segments

(ert-deftest romacs-pane-header-diagnostics-show-only-counts-above-zero ()
  (cl-letf (((symbol-function 'romacs-pane-header--counts) (lambda () (list 0 2 0)))
            ((symbol-function 'flymake-diagnostics) #'ignore))
    (let ((flymake-mode t))
      (let ((text (romacs-pane-header--diagnostics)))
        (should (string-match-p " 2\\'" text))
        (should-not (string-match-p "0" text))
        (should (eq (get-text-property (1- (length text)) 'face text) 'romacs-pane-header-warning)))
      (cl-letf (((symbol-function 'romacs-pane-header--counts) (lambda () (list 0 0 0))))
        (should-not (romacs-pane-header--diagnostics))))
    (let ((flymake-mode nil))
      (should-not (romacs-pane-header--diagnostics)))))

(ert-deftest romacs-pane-header-the-defaults-name-the-segments ()
  (should (eq (car romacs-pane-header-segments) 'tab))
  (should (eq (car romacs-pane-header-inactive-segments) 'tab))
  (dolist (name '(right-align state selection search repeat global-mode diagnostics header-line process vc))
    (should (cl-find name romacs-pane-header-segments :key (lambda (s) (if (consp s) (car s) s)))))
  (dolist (name '(right-align diagnostics header-line process))
    (should (cl-find name romacs-pane-header-inactive-segments :key (lambda (s) (if (consp s) (car s) s)))))
  (should-not (cl-find 'vc romacs-pane-header-inactive-segments :key (lambda (s) (if (consp s) (car s) s)))))

;;;; Style

(ert-deftest romacs-pane-header-the-style-reaches-the-frame ()
  (let ((frame (romacs-chrome-root-frame)) (was romacs-pane-header-mode)
        (style romacs-pane-header-style) (hl romacs-pane-header-header-line))
    (unwind-protect
        (cl-letf (((symbol-function 'window-system) (lambda (&optional _) 'pgtk)))
          (romacs-pane-header-mode 1)
          (should (eq romacs-pane-header-header-line 'embed))
          (dolist (look '(pill strip none))
            (customize-set-variable 'romacs-pane-header-style look)
            (should (eq (frame-parameter frame 'romacs-pane-header) look)))
          (dolist (mode '(embed below replace))
            (customize-set-variable 'romacs-pane-header-header-line mode)
            (should (eq (frame-parameter frame 'romacs-pane-header-header-line) mode))
            (should (eq (plist-get (romacs-chrome-state frame) :pane-header-header-line) mode)))
          (let ((romacs-classic-chrome t))
            (romacs-chrome-apply)
            (should-not (frame-parameter frame 'romacs-pane-header))
            (should (eq (frame-parameter frame 'romacs-pane-header-header-line) 'replace)))
          (romacs-pane-header-mode -1)
          (should-not (frame-parameter frame 'romacs-pane-header)))
      (customize-set-variable 'romacs-pane-header-header-line hl)
      (customize-set-variable 'romacs-pane-header-style style)
      (romacs-pane-header-mode (if was 1 -1)))))

(ert-deftest romacs-pane-header-mode-owns-the-mode-line-and-the-clicks ()
  (let ((was romacs-pane-header-mode))
    (unwind-protect
        (progn
          (romacs-pane-header-mode -1)
          (let ((down (lookup-key global-map [tab-line down-mouse-1])))
            (romacs-pane-header-mode 1)
            (should (equal (default-value 'mode-line-format) romacs-pane-header-mode-line-format))
            (should (eq (lookup-key global-map [tab-line mouse-1]) #'romacs-pane-header-select))
            (should-not (lookup-key global-map [tab-line down-mouse-1]))
            (romacs-pane-header-mode -1)
            (should-not (equal (default-value 'mode-line-format) romacs-pane-header-mode-line-format))
            (should (eq (lookup-key global-map [tab-line down-mouse-1]) down))))
      (romacs-pane-header-mode (if was 1 -1)))))

;;;; Clicks

(defun romacs-pane-header-tests--click (window piece)
  "A tab-line click on WINDOW's header at a character of PIECE."
  (let ((string (propertize "x" 'romacs-pane-header-piece piece)))
    (list 'mouse-1 (list window 'tab-line '(4 . 2) 0 (cons string 0) nil nil nil nil nil))))

(ert-deftest romacs-pane-header-a-click-selects-the-pane-then-acts ()
  (let ((ran nil) (first (selected-window)))
    (cl-letf (((symbol-function 'call-interactively) (lambda (command &rest _) (push command ran))))
      (let ((second (split-window)))
        (unwind-protect
            (progn
              ;; The name of another pane selects it, and nothing more.
              (romacs-pane-header-select (romacs-pane-header-tests--click second 'buffer-name))
              (should (eq (selected-window) second))
              (should-not ran)
              ;; The name of the focused pane switches its buffer.
              (romacs-pane-header-select (romacs-pane-header-tests--click second 'buffer-name))
              (should (equal ran '(switch-to-buffer)))
              ;; Diagnostics, VC, a process and the mode act from any pane.
              (dolist (row '((diagnostics . flymake-show-buffer-diagnostics) (vc . romacs-pane-header-vc-status)
                             (process . list-processes) (mode-name . describe-mode)))
                (setq ran nil)
                (romacs-pane-header-select (romacs-pane-header-tests--click first (car row)))
                (should (eq (selected-window) first))
                (should (equal ran (list (cdr row)))))
              ;; Blank header: the pane only.
              (setq ran nil)
              (romacs-pane-header-select (romacs-pane-header-tests--click second nil))
              (should (eq (selected-window) second))
              (should-not ran))
          (delete-window second))))))

;;;; Faces

(defconst romacs-pane-header-tests--signals
  '(romacs-pane-header-tab romacs-pane-header-tab-inactive romacs-pane-header-dim romacs-pane-header-icon
    romacs-pane-header-dim-inactive romacs-pane-header-icon-inactive
    romacs-pane-header-modified romacs-pane-header-modified-inactive romacs-pane-header-state
    romacs-pane-header-error romacs-pane-header-warning romacs-pane-header-info romacs-pane-header-ok)
  "The faces whose text must read on every header ground.")

(defconst romacs-pane-header-tests--themes
  '(default rum omarchy-matte-black omarchy-catppuccin-latte)
  "A theme of each family: dark, warm, black and light.")

(defun romacs-pane-header-tests--colours (theme dim)
  "`romacs-pane-header-colours' under THEME, from etc/themes, at pane dim DIM."
  (let ((custom-theme-load-path (cons (expand-file-name "themes" data-directory) custom-theme-load-path))
        (enabled custom-enabled-themes))
    (unwind-protect
        (progn (mapc #'disable-theme custom-enabled-themes)
               (load-theme theme t)
               (plist-put (romacs-pane-header-colours) :dim dim))
      (mapc #'disable-theme custom-enabled-themes)
      (mapc (lambda (th) (enable-theme th)) (reverse enabled)))))

(defun romacs-pane-header-tests--attribute (faces face attribute)
  "ATTRIBUTE of FACE in FACES, as `romacs-pane-header-faces-derive' gives them."
  (plist-get (cdr (assq face faces)) attribute))

(defun romacs-pane-header-tests--grounds (faces style bg)
  "The grounds STYLE's header text shows on, from derived FACES over BG."
  (if (eq style 'pill)
      (list bg (romacs-pane-header-tests--attribute faces 'romacs-pane-header-tab :background))
    (list (romacs-pane-header-tests--attribute faces 'romacs-pane-header-strip :background)
          (romacs-pane-header-tests--attribute faces 'romacs-pane-header-strip-inactive :background))))

(defun romacs-pane-header-tests--bars (faces style bg)
  "Each face derived as FACES under STYLE over BG, with the grounds it
shows on, the contrast it reads at there undimmed and that once pane dim
blends it: (FACE GROUNDS MINIMUM AFTER-DIM).  The focused pane is never
dimmed; another pane's name reads at 4.5:1 dimmed, its details, the counts
and the states at 4.5:1 undimmed and 3:1 dimmed; the modified dot, a
graphic, at 3:1."
  (let* ((ground (lambda (face) (romacs-pane-header-tests--attribute faces face :background)))
         (pill (eq style 'pill))
         (active (if pill (list bg (funcall ground 'romacs-pane-header-tab)) (list (funcall ground 'romacs-pane-header-strip))))
         (inactive (if pill (list bg (funcall ground 'romacs-pane-header-tab-inactive))
                     (list (funcall ground 'romacs-pane-header-strip-inactive))))
         (shared (if pill (list bg) (append active inactive))))
    `((romacs-pane-header-tab ,active 7.0 nil) (romacs-pane-header-icon ,active 4.5 nil)
      (romacs-pane-header-dim ,active 4.5 nil) (romacs-pane-header-modified ,active 3.0 nil)
      (romacs-pane-header-tab-inactive ,inactive 4.5 4.5) (romacs-pane-header-icon-inactive ,inactive 4.5 3.0)
      (romacs-pane-header-dim-inactive ,inactive 4.5 3.0) (romacs-pane-header-modified-inactive ,inactive 3.0 3.0)
      ,@(mapcar (lambda (face) (list face shared 4.5 3.0))
                '(romacs-pane-header-state romacs-pane-header-error romacs-pane-header-warning
                  romacs-pane-header-info romacs-pane-header-ok))
      ,@(unless pill `((romacs-pane-header-strip ,active 4.5 nil) (romacs-pane-header-strip-inactive ,inactive 4.5 4.5))))))

(ert-deftest romacs-pane-header-signals-read-where-they-show-dimmed-or-not ()
  (dolist (theme romacs-pane-header-tests--themes)
    (dolist (style '(pill strip))
      (let* ((colours (plist-put (romacs-pane-header-tests--colours theme 0.12) :style style))
             (faces (romacs-pane-header-faces-derive colours))
             (bg (plist-get colours :bg)))
        (should bg)
        (pcase-dolist (`(,face ,grounds ,minimum ,after) (romacs-pane-header-tests--bars faces style bg))
          (let ((fg (romacs-pane-header-tests--attribute faces face :foreground)))
            (should (cl-every #'stringp grounds))
            (dolist (ground grounds)
              (ert-info ((format "%s %s %s %s on %s" theme style face fg ground))
                (should (>= (romacs-color-contrast fg ground) minimum))
                (when after
                  (should (>= (romacs-pane-header--dimmed-contrast fg ground bg 0.12) after)))))))
        (let ((pill (cdr (assq 'romacs-pane-header-state-pill faces))))
          (should (>= (romacs-pane-header--dimmed-contrast (plist-get pill :foreground) (plist-get pill :background) bg 0.12)
                      4.5)))))))

(ert-deftest romacs-pane-header-a-light-themes-red-and-amber-stay-colours ()
  ;; Latte's own red, which reads at 4.5:1, kept; its amber an amber.
  (let* ((colours (plist-put (romacs-pane-header-tests--colours 'omarchy-catppuccin-latte 0.12) :style 'pill))
         (faces (romacs-pane-header-faces-derive colours)))
    (should (equal (romacs-pane-header-tests--attribute faces 'romacs-pane-header-error :foreground)
                   (plist-get (romacs-ui-faces-states colours) :error)))
    (pcase-let* ((fg (romacs-pane-header-tests--attribute faces 'romacs-pane-header-warning :foreground))
                 (`(,hue ,chroma) (romacs-pane-header-tests--hue fg)))
      (ert-info ((format "%s hue %.0f chroma %.3f" fg hue chroma))
        (should (<= 65 hue 85))
        (should (> chroma 0.09))
        (should (< (romacs-color-contrast fg (plist-get colours :bg)) 6.0))))))

(defun romacs-pane-header-tests--hue (colour)
  "COLOUR's Oklch hue in degrees and its chroma."
  (pcase-let ((`(,_ ,a ,b) (romacs-color-oklab colour)))
    (list (mod (* (atan b a) (/ 180 float-pi)) 360) (sqrt (+ (* a a) (* b b))))))

(ert-deftest romacs-pane-header-modified-is-amber-on-every-theme ()
  ;; Never an error's red (matte-black), never a grey (Latte).
  (dolist (theme (mapcar #'car romacs-theme-bundled))
    (let* ((colours (romacs-pane-header-tests--colours theme 0.12))
           (faces (romacs-pane-header-faces-derive colours)))
      (dolist (face '(romacs-pane-header-modified romacs-pane-header-modified-inactive))
        (pcase-let* ((fg (romacs-pane-header-tests--attribute faces face :foreground))
                     (`(,hue ,chroma) (romacs-pane-header-tests--hue fg)))
          (ert-info ((format "%s %s %s hue %.0f chroma %.3f" theme face fg hue chroma))
            (should (<= 45 hue 105))
            (should (> chroma romacs-pane-header--grey))
            ;; A graphic's 3:1 on its tab where the theme leaves an amber room to (the four of each family do).
            (when (memq theme romacs-pane-header-tests--themes)
              (should (>= (romacs-color-contrast fg (romacs-pane-header-tests--attribute
                                                     faces (if (eq face 'romacs-pane-header-modified) 'romacs-pane-header-tab
                                                             'romacs-pane-header-tab-inactive)
                                                     :background))
                          3.0)))))))))

(ert-deftest romacs-pane-header-another-panes-details-are-quieter-than-its-name ()
  ;; On its own tab, as painted; and the focused pane's name, never dimmed,
  ;; leads every other once theirs is.
  (dolist (theme romacs-pane-header-tests--themes)
    (let* ((colours (romacs-pane-header-tests--colours theme 0.12))
           (faces (romacs-pane-header-faces-derive colours))
           (bg (plist-get colours :bg))
           (fg (lambda (face) (romacs-pane-header-tests--attribute faces face :foreground)))
           (on (lambda (face tab dim) (romacs-pane-header--dimmed-contrast
                                       (funcall fg face) (romacs-pane-header-tests--attribute faces tab :background) bg dim)))
           (name (funcall on 'romacs-pane-header-tab-inactive 'romacs-pane-header-tab-inactive 0.12)))
      (ert-info ((format "%s" theme))
        (dolist (face '(romacs-pane-header-dim-inactive romacs-pane-header-icon-inactive))
          (should (< (* 1.1 (funcall on face 'romacs-pane-header-tab-inactive 0.12)) name)))
        (should (> (funcall on 'romacs-pane-header-tab 'romacs-pane-header-tab 0.0) (* 1.2 name)))))))

(ert-deftest romacs-pane-header-the-rule-whispers-and-the-tab-leads ()
  ;; The focused pane's tab a clear lift, another's half that step.
  (dolist (theme romacs-pane-header-tests--themes)
    (let* ((colours (romacs-pane-header-tests--colours theme 0.0))
           (faces (romacs-pane-header-faces-derive colours))
           (bg (plist-get colours :bg))
           (step (lambda (face attribute) (romacs-color-contrast (romacs-pane-header-tests--attribute faces face attribute) bg)))
           (rule (funcall step 'romacs-pane-header-rule :foreground))
           (tab (funcall step 'romacs-pane-header-tab :background))
           (other (funcall step 'romacs-pane-header-tab-inactive :background)))
      (ert-info ((format "%s rule %.2f tab %.2f other %.2f" theme rule tab other))
        (should (<= 1.5 rule 1.75))
        (should (>= tab (if (romacs-pane-header--light-p bg) 1.38 1.45)))
        (should (<= 1.12 other (- tab 0.2)))))))

(ert-deftest romacs-pane-header-the-strip-is-calm ()
  ;; Low in chroma whatever the mode line's tint (Rum's purple); the
  ;; inactive strip still stands off the frame, a step under the active one.
  (dolist (theme romacs-pane-header-tests--themes)
    (let* ((colours (romacs-pane-header-tests--colours theme 0.0))
           (faces (romacs-pane-header-faces-derive colours))
           (step (lambda (face) (romacs-color-contrast (romacs-pane-header-tests--attribute faces face :background)
                                                       (plist-get colours :bg)))))
      (dolist (face '(romacs-pane-header-strip romacs-pane-header-strip-inactive))
        (let ((chroma (nth 1 (romacs-pane-header-tests--hue (romacs-pane-header-tests--attribute faces face :background)))))
          (ert-info ((format "%s %s chroma %.3f" theme face chroma))
            (should (< chroma 0.04)))))
      (ert-info ((format "%s strips %.2f %.2f" theme (funcall step 'romacs-pane-header-strip)
                         (funcall step 'romacs-pane-header-strip-inactive)))
        (should (<= 1.25 (funcall step 'romacs-pane-header-strip) 1.35))
        (should (<= 1.12 (funcall step 'romacs-pane-header-strip-inactive) 1.18))))))

(deftheme romacs-pane-header-tests-dark-strip "A dark strip on a light theme.")
(custom-theme-set-faces 'romacs-pane-header-tests-dark-strip
                        '(romacs-pane-header-strip ((t :background "#202020"))))

(ert-deftest romacs-pane-header-text-reads-on-a-strip-a-theme-coloured ()
  ;; A theme's dark strip on a light theme: the text floors on that strip,
  ;; not on the one the header would have derived.
  (let ((custom-theme-load-path (cons (expand-file-name "themes" data-directory) custom-theme-load-path))
        (enabled custom-enabled-themes) (romacs-pane-header-style 'strip) (romacs-classic-chrome nil))
    (unwind-protect
        (progn
          (mapc #'disable-theme custom-enabled-themes)
          (load-theme 'omarchy-catppuccin-latte t)
          (enable-theme 'romacs-pane-header-tests-dark-strip)
          (romacs-pane-header-refresh-faces)
          (let ((strip (romacs-color-hex (face-background 'romacs-pane-header-strip nil t))))
            (should (equal strip "#202020"))
            ;; The focused pane's text, which shows on that strip alone.
            (dolist (face '(romacs-pane-header-tab romacs-pane-header-dim romacs-pane-header-icon))
              (let ((fg (face-foreground face nil t)))
                (ert-info ((format "%s %s on %s" face fg strip))
                  (should (>= (romacs-color-contrast fg strip) 4.5)))))))
      (mapc #'disable-theme custom-enabled-themes)
      (mapc (lambda (th) (enable-theme th)) (reverse enabled))
      (romacs-pane-header-refresh-faces))))

(ert-deftest romacs-pane-header-mode-lines-with-no-background-show-the-frames ()
  ;; The `none' style on mode lines that leave their background unset.
  (let ((hex (symbol-function 'romacs-pane-header--hex)) (romacs-pane-header-style 'none) (romacs-classic-chrome nil))
    (cl-letf (((symbol-function 'romacs-pane-header--hex)
               (lambda (face &optional background)
                 (unless (and background (memq face '(mode-line-active mode-line-inactive))) (funcall hex face background)))))
      (let* ((colours (romacs-pane-header-colours)) (bg (plist-get colours :bg))
             (faces (romacs-pane-header-faces-derive colours)))
        (should (equal (plist-get colours :mode-lines) (list bg bg)))
        (dolist (face romacs-pane-header-tests--signals)
          (let ((fg (romacs-pane-header-tests--attribute faces face :foreground)))
            (ert-info ((format "%s %s on %s" face fg bg))
              (should (stringp fg))
              (should (>= (romacs-color-contrast fg bg) 3.0)))))
        (romacs-pane-header-refresh-faces)))))

(ert-deftest romacs-pane-header-an-unfocused-header-line-reads ()
  ;; A bespoke view's header line, standing in for the pane header, reads
  ;; at 5.5:1 on an unfocused pane too (Modus gives it `fg-dim'), on every
  ;; floored theme; Rum shows GNU's Modus exactly, floors and all.
  (let ((custom-theme-load-path (cons (expand-file-name "themes" data-directory) custom-theme-load-path))
        (enabled custom-enabled-themes))
    (unwind-protect
        (dolist (theme (remq 'rum romacs-pane-header-tests--themes))
          (mapc #'disable-theme custom-enabled-themes)
          (load-theme theme t)
          (let ((fg (romacs-color-hex (face-foreground 'header-line-inactive nil t)))
                (bg (romacs-color-hex (face-background 'header-line-inactive nil t))))
            (ert-info ((format "%s %s on %s" theme fg bg))
              (should (>= (romacs-color-contrast fg bg) 5.5)))))
      (mapc #'disable-theme custom-enabled-themes)
      (mapc (lambda (th) (enable-theme th)) (reverse enabled)))))

(ert-deftest romacs-pane-header-classic-chrome-reads-on-the-mode-lines ()
  ;; Classic chrome shows no header: the segments in GNU's mode lines.
  (let ((romacs-pane-header-style 'pill))
    (let ((romacs-classic-chrome t))
      (should (eq (plist-get (romacs-pane-header-colours) :style) 'none)))
    (let ((romacs-classic-chrome nil))
      (should (eq (plist-get (romacs-pane-header-colours) :style) 'pill)))))

(ert-deftest romacs-pane-header-a-theme-switch-derives-the-faces ()
  (let ((custom-theme-load-path (cons (expand-file-name "themes" data-directory) custom-theme-load-path))
        (enabled custom-enabled-themes))
    (unwind-protect
        (progn
          (mapc #'disable-theme custom-enabled-themes)
          (load-theme 'omarchy-catppuccin-latte t)
          (romacs-pane-header-refresh-faces)
          (let ((fg (face-foreground 'romacs-pane-header-error nil t))
                (derived (romacs-pane-header-faces-derive (romacs-pane-header-colours))))
            (should (>= (romacs-color-contrast fg (face-background 'default nil t)) 4.5))
            (should (equal (face-background 'romacs-pane-header-tab nil t)
                           (romacs-pane-header-tests--attribute derived 'romacs-pane-header-tab :background)))))
      (mapc #'disable-theme custom-enabled-themes)
      (mapc (lambda (th) (enable-theme th)) (reverse enabled)))))

(ert-deftest romacs-pane-header-sub-bar-reads-on-pane-background ()
  ;; Stacked column-header rows under a pane header sit on the pane's
  ;; own canvas (no flat grey slab), at >= 5.0:1 active and >= 4.5:1 dimmed
  ;; inactive across dark, warm, black and light themes.
  (dolist (theme '(default rum omarchy-everforest omarchy-matte-black omarchy-catppuccin-latte))
    (let* ((colours (plist-put (romacs-pane-header-tests--colours theme 0.12) :style 'pill))
           (faces (romacs-pane-header-faces-derive colours))
           (bg (plist-get colours :bg))
           (sub-bg (romacs-pane-header-tests--attribute faces 'romacs-pane-header-sub :background))
           (sub-fg (romacs-pane-header-tests--attribute faces 'romacs-pane-header-sub :foreground))
           (in-bg (romacs-pane-header-tests--attribute faces 'romacs-pane-header-sub-inactive :background))
           (in-fg (romacs-pane-header-tests--attribute faces 'romacs-pane-header-sub-inactive :foreground)))
      (ert-info ((format "%s bg=%s active=%s inactive=%s" theme bg sub-fg in-fg))
        (should (equal sub-bg bg))
        (should (equal in-bg bg))
        (should (>= (romacs-color-contrast sub-fg bg) 5.0))
        (should (>= (romacs-color-contrast in-fg bg) 4.5))
        (should (>= (romacs-pane-header--dimmed-contrast in-fg bg bg 0.12) 4.5))))))

(ert-deftest romacs-pane-header-column-modes-stack-under-embed ()
  ;; Even with `romacs-pane-header-header-line' set to `embed', column modes
  ;; (and `ruler-mode') set `romacs-pane-header' to t so they stack below.
  (let ((romacs-pane-header-header-line 'embed))
    (dolist (mode '(tabulated-list-mode ibuffer-mode proced-mode))
      (with-temp-buffer
        (let ((major-mode mode))
          (romacs-pane-header--column-mode)
          (should (eq romacs-pane-header t)))))
    (let ((ruler-mode t))
      (with-temp-buffer
        (romacs-pane-header--ruler)
        (should (eq romacs-pane-header t))))))

(define-derived-mode romacs-pane-header-tests--float-parent special-mode "FloatParent")
(define-derived-mode romacs-pane-header-tests--float-child romacs-pane-header-tests--float-parent "FloatChild")

;; The decision `romacs-pane-header-sync-buffer' makes, and every path
;; that runs it, never write `romacs-pane-header': only
;; `romacs-pane-header--derived', which Rust reads under `auto' alone.

(ert-deftest romacs-pane-header-float-modes-derive-and-leave-explicit-alone ()
  ;; A float mode and the modes derived from it derive `float', run on
  ;; `after-change-major-mode-hook' after the derived mode's body; a choice
  ;; of the buffer's own stands, and the ruler still shows over a derived
  ;; float and gives back `auto' when it goes.
  (should (equal romacs-pane-header-float-segments '(tab)))
  (let ((romacs-pane-header-float-modes '(romacs-pane-header-tests--float-parent))
        (after-change-major-mode-hook '(romacs-pane-header-sync-buffer)))
    (dolist (mode '(romacs-pane-header-tests--float-parent romacs-pane-header-tests--float-child))
      (with-temp-buffer
        (funcall mode)
        (should (eq romacs-pane-header--derived 'float))
        (should (eq romacs-pane-header 'auto))
        (should (romacs-pane-header--automatic-p))
        (let ((romacs-pane-header-column-modes '(ruler-mode)) (ruler-mode t))
          (romacs-pane-header--ruler)
          (should (eq romacs-pane-header t))
          (setq ruler-mode nil)
          (romacs-pane-header--ruler)
          (should (eq romacs-pane-header 'auto))
          (should (eq romacs-pane-header--derived 'float)))
        (fundamental-mode)
        (should-not romacs-pane-header--derived)
        (should-not (local-variable-p 'romacs-pane-header--derived))))
    (dolist (chosen '(nil t embed below replace float))
      (with-temp-buffer
        (romacs-pane-header-tests--float-parent)
        (setq-local romacs-pane-header chosen)
        (romacs-pane-header-sync-buffer)
        (should (eq romacs-pane-header chosen))
        (should-not (romacs-pane-header--automatic-p))))))

(ert-deftest romacs-pane-header-float-modes-setopt-derives-live-buffers ()
  ;; A live `setopt' of `romacs-pane-header-float-modes' derives `float' for
  ;; the modes it adds and clears it for those it drops, in every live
  ;; buffer, and never writes a buffer's own `romacs-pane-header'.
  (let ((saved romacs-pane-header-float-modes)
        (auto-buf (generate-new-buffer " *ph-float-auto*"))
        (manual-embed (generate-new-buffer " *ph-float-embed*"))
        (plain-buf (generate-new-buffer " *ph-float-plain*")))
    (unwind-protect
        (progn
          (with-current-buffer auto-buf (romacs-pane-header-tests--float-child))
          (with-current-buffer manual-embed
            (romacs-pane-header-tests--float-parent)
            (setq-local romacs-pane-header 'embed))
          (with-current-buffer plain-buf (fundamental-mode))
          (setopt romacs-pane-header-float-modes '(romacs-pane-header-tests--float-parent))
          (should (eq (buffer-local-value 'romacs-pane-header--derived auto-buf) 'float))
          (should (eq (buffer-local-value 'romacs-pane-header--derived manual-embed) 'float))
          (should-not (buffer-local-value 'romacs-pane-header--derived plain-buf))
          (should-not (local-variable-p 'romacs-pane-header auto-buf))
          (should (eq (buffer-local-value 'romacs-pane-header manual-embed) 'embed))
          (setopt romacs-pane-header-float-modes nil)
          (should-not (buffer-local-value 'romacs-pane-header--derived auto-buf))
          (should-not (local-variable-p 'romacs-pane-header auto-buf))
          (should (eq (buffer-local-value 'romacs-pane-header manual-embed) 'embed)))
      (setopt romacs-pane-header-float-modes saved)
      (dolist (b (list auto-buf manual-embed plain-buf))
        (when (buffer-live-p b) (kill-buffer b))))))

(ert-deftest romacs-pane-header-float-faces-read-across-themes ()
  ;; Floating pill surface, foreground and 1px border meet contrast floors
  ;; across dark, warm, black and light themes, before and after pane dim.
  (dolist (theme '(default rum omarchy-everforest omarchy-matte-black omarchy-catppuccin-latte omarchy-white))
    (let* ((colours (plist-put (romacs-pane-header-tests--colours theme 0.12) :style 'pill))
           (faces (romacs-pane-header-faces-derive colours))
           (bg (plist-get colours :bg))
           (fbg (romacs-pane-header-tests--attribute faces 'romacs-pane-header-float :background))
           (ffg (romacs-pane-header-tests--attribute faces 'romacs-pane-header-float :foreground))
           (bdr (romacs-pane-header-tests--attribute faces 'romacs-pane-header-float-border :foreground)))
      (ert-info ((format "%s bg=%s fbg=%s ffg=%s bdr=%s" theme bg fbg ffg bdr))
        (should (stringp fbg))
        (should (stringp ffg))
        (should (stringp bdr))
        (should (>= (romacs-color-contrast ffg fbg) 5.5))
        (should (>= (romacs-pane-header--dimmed-contrast ffg fbg bg 0.12) 4.8))
        (should (>= (romacs-color-contrast bdr fbg) 2.0)))))
  (let ((custom-theme-load-path (cons (expand-file-name "themes" data-directory) custom-theme-load-path))
        (enabled custom-enabled-themes))
    (unwind-protect
        (progn
          (mapc #'disable-theme custom-enabled-themes)
          (load-theme 'omarchy-catppuccin-latte t)
          (romacs-pane-header-refresh-faces)
          (let ((derived (romacs-pane-header-faces-derive (romacs-pane-header-colours))))
            (should (equal (face-background 'romacs-pane-header-float nil t)
                           (romacs-pane-header-tests--attribute derived 'romacs-pane-header-float :background)))
            (should (equal (face-foreground 'romacs-pane-header-float-border nil t)
                           (romacs-pane-header-tests--attribute derived 'romacs-pane-header-float-border :foreground)))))
      (mapc #'disable-theme custom-enabled-themes)
      (mapc (lambda (th) (enable-theme th)) (reverse enabled)))))

(ert-deftest romacs-pane-header-no-colour-is-written-in ()
  (let ((file (locate-library "romacs-pane-header.el" t)))
    (with-temp-buffer
      (insert-file-contents file)
      (should-not (re-search-forward "#[[:xdigit:]]\\{6\\}\\b" nil t))))
  (with-temp-buffer
    (insert-file-contents (locate-library "romacs-theme.el" t))
    (goto-char (point-min))
    (while (re-search-forward "^ *(romacs-pane-header[^ ]*" nil t)
      (should-not (string-match-p "#[[:xdigit:]]\\{6\\}" (buffer-substring (point) (line-end-position)))))))

;;; romacs-pane-header-tests.el ends here

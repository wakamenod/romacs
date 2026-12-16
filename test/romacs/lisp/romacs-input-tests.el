;;; romacs-input-tests.el --- Tests for window-anchored floating inputs  -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; Focused ERT tests for `romacs-input.el' and the `romacs-layer.el'
;; window-anchoring / lazy-sizing / pre-placement parameter hooks.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'romacs-layer)
(require 'romacs-input)
(require 'romacs-input-read)

;;; Pure geometry and wrapping

(ert-deftest romacs-input-geometry-clamps-width-and-height-to-window ()
  "Both width and height clamp inside the owning window's text rectangle."
  (let ((g (romacs-input-geometry 400 120 10 20 10 "line1\nline2\nline3\nline4\nline5"
                                  1 10 :header-lines 1)))
    ;; avail-w = 400 - 32 - 20 = 348 -> 34 cols.
    ;; avail-h = 120 - 12 - 22 - 20 = 66 -> 3 rows total -> 1 header + 2 body.
    (should-not (plist-get g :too-small))
    (should (= (plist-get g :columns) 34))
    (should (= (plist-get g :header) 1))
    (should (= (plist-get g :body) 2))
    (should (= (plist-get g :lines) 3))
    (should-not (plist-get g :fits))))

(ert-deftest romacs-input-geometry-drops-header-when-only-one-row-fits ()
  "When only 1 total row fits inside the window, drop the header and keep 1 editable row."
  (let ((g (romacs-input-geometry 400 76 10 20 10 "hi" 1 5 :header-lines 1)))
    ;; avail-h = 76 - 12 - 22 - 20 = 22 -> 1 row total -> header 0, body 1.
    (should-not (plist-get g :too-small))
    (should (= (plist-get g :header) 0))
    (should (= (plist-get g :body) 1))
    (should (= (plist-get g :lines) 1))
    (should (plist-get g :fits))))

(ert-deftest romacs-input-geometry-reports-too-small ()
  "Windows too short or too narrow for 1 editable row report :too-small t."
  (let ((short (romacs-input-geometry 400 60 10 20 10 "hi" 1 5 :header-lines 1))
        (narrow (romacs-input-geometry 100 300 10 20 10 "hi" 1 5 :header-lines 1)))
    (should (plist-get short :too-small))
    (should (plist-get narrow :too-small))))

(ert-deftest romacs-input-geometry-respects-max-columns-and-bounded-buffer-scan ()
  "Max-columns caps width and huge single-line buffers stop scanning at row cutoff."
  (with-temp-buffer
    ;; 200k-char line; bounded scan stops at limit=4 rows (~260 chars).
    (insert (make-string 200000 ?a))
    (let ((g (romacs-input-geometry 1200 600 10 20 10 (current-buffer) 1 3
                                    :min-columns 36 :max-columns 68 :header-lines 1)))
      (should-not (plist-get g :too-small))
      (should (= (plist-get g :columns) 68))
      (should (= (plist-get g :body) 3))
      (should (= (plist-get g :lines) 4))
      (should-not (plist-get g :fits)))))

(ert-deftest romacs-input-geometry-honours-display-overlay-and-extra-lines ()
  "String `display' overlays and :extra-lines-fn affect buffer row count cleanly."
  (with-temp-buffer
    (insert "hello " (make-string 300 ?x) " world")
    (let ((ov (make-overlay 7 307)))
      (overlay-put ov 'display "[img]")
      (let ((g (romacs-input-geometry 800 400 10 20 10 (current-buffer) 1 10
                                      :header-lines 1
                                      :extra-lines-fn (lambda (_buf _cols) 2))))
        ;; "hello [img] world" fits on 1 row + 2 extra rows = 3 body rows.
        (should (= (plist-get g :body) 3))
        (should (= (plist-get g :lines) 4))
        (should (plist-get g :fits))))))

;;; Pure hints, header, focus policy, default normalization

(ert-deftest romacs-input-format-hints-resolves-live-keys-and-normalises-escape ()
  "Live hints resolve commands from active keymaps and show ESC in `romacs-input-key'."
  (with-temp-buffer
    (romacs-input-mode)
    (let ((hint (romacs-input-format-hints
                 '((romacs-input-submit . "submit") (romacs-input-cancel . "cancel")))))
      (should (string-match-p "RET submit" hint))
      (should (string-match-p "ESC cancel" hint))
      (should-not (string-match-p "<escape>" hint))
      (let ((pos (string-search "RET" hint)))
        (should (eq (get-text-property pos 'face hint) 'romacs-input-key))))))

(ert-deftest romacs-input-format-header-aligns-and-truncates ()
  "Header places right hints flush-right when room allows, else truncates left."
  (let ((wide (romacs-input-format-header "Answer" "RET submit" 40))
        (tiny (romacs-input-format-header "Very long prompt title" "RET submit" 10)))
    (should (string-search "Answer" wide))
    (should (string-search "RET submit" wide))
    (should (text-property-not-all 0 (length wide) 'display nil wide))
    (should-not (string-search "RET submit" tiny))))

(ert-deftest romacs-input-should-return-focus-policy ()
  "Focus returns only when caller requested or input frame still owns focus."
  (let ((f1 (list 'frame-1))
        (f2 (list 'frame-2)))
    (should (romacs-input-should-return-focus-p t f2 f1))
    (should (romacs-input-should-return-focus-p nil f1 f1))
    (should-not (romacs-input-should-return-focus-p nil f2 f1))
    (should-not (romacs-input-should-return-focus-p nil f2 nil))))

(ert-deftest romacs-input-default-value-matches-gnu-read-string ()
  "Empty submission default normalises nil, string, and list identically to GNU."
  (should (equal (romacs-input--default-value nil) ""))
  (should (equal (romacs-input--default-value "solo") "solo"))
  (should (equal (romacs-input--default-value '("first" "second")) "first"))
  (should (equal (romacs-input--default-value '(nil "second")) "")))

;;; Single-line read fallback, input-method restoration, badge, and history

(ert-deftest romacs-input-read-string-fallback-preserves-args-and-input-method ()
  "In batch/non-glass, `romacs-input-read-string' delegates to `read-string' and restores IM."
  (with-temp-buffer
    (activate-input-method "cyrillic-translit")
    (let (seen)
      (cl-letf (((symbol-function 'read-string)
                 (lambda (prompt &optional init hist def inherit)
                   (setq seen (list prompt init hist def inherit current-input-method))
                   "αβγ")))
        (should (equal (romacs-input-read-string
                        "Answer: " :initial "α" :default '("x" "y")
                        :input-method "greek")
                       "αβγ")))
      (should (equal seen '("Answer: " "α" nil ("x" "y") t "greek")))
      (should (equal current-input-method "cyrillic-translit")))))

(ert-deftest romacs-input-read-string-fallback-restores-im-on-error-and-quit ()
  "Fallback restores origin buffer's input method even on error, quit, or buffer switch."
  (dolist (sig '(error quit))
    (with-temp-buffer
      (let ((origin (current-buffer))
            (other (generate-new-buffer " *romacs-input-other*")))
        (unwind-protect
            (progn
              (activate-input-method "cyrillic-translit")
              (with-current-buffer other (activate-input-method "german-postfix"))
              (cl-letf (((symbol-function 'read-string)
                         (lambda (&rest _)
                           (set-buffer other)
                           (signal sig '("interrupted")))))
                (should (eq sig (condition-case err
                                    (romacs-input-read-string "Answer: " :input-method "greek")
                                  ((error quit) (car err))))))
              (with-current-buffer origin
                (should (equal current-input-method "cyrillic-translit")))
              (with-current-buffer other
                (should (equal current-input-method "german-postfix"))))
          (kill-buffer other))))))

(ert-deftest romacs-input-im-badge-clears-on-deactivation-hook ()
  "Input-method badge shows active method and clears immediately on `off' override."
  (with-temp-buffer
    (romacs-input-mode)
    (should-not (romacs-input--im-badge))
    (activate-input-method "greek")
    (let ((badge (romacs-input--im-badge)))
      (should (stringp badge))
      (should-not (string-empty-p badge))
      (should (eq (get-text-property 0 'face badge) 'romacs-input-badge)))
    ;; `input-method-deactivate-hook' runs while `current-input-method' is still set:
    (should-not (romacs-input--im-badge 'off))))

(ert-deftest romacs-input-mode-history-and-submit-default ()
  "M-p/M-n walk history preserving unsent draft, and empty submit returns normalized default."
  (let* ((hist-sym (make-symbol "romacs-input-test-hist"))
         (exited nil))
    (set hist-sym '("recent" "older"))
    (with-temp-buffer
      (romacs-input-mode)
      (let ((state (romacs-input--read-create
                    :owner (current-buffer) :buffer (current-buffer)
                    :depth (1- (recursion-depth)) :title "Answer"
                    :history hist-sym :hist-list '("recent" "older")
                    :default '("fallback" "other"))))
        (setq romacs-input--read-state state)
        (push state romacs-input--active-reads)
        (unwind-protect
            (progn
              (insert "draft")
              (romacs-input-history-previous)
              (should (equal (buffer-string) "recent"))
              (romacs-input-history-previous)
              (should (equal (buffer-string) "older"))
              (romacs-input-history-next)
              (should (equal (buffer-string) "recent"))
              (romacs-input-history-next)
              (should (equal (buffer-string) "draft"))
              (erase-buffer)
              (cl-letf (((symbol-function 'exit-recursive-edit)
                         (lambda () (setq exited t))))
                (romacs-input-submit))
              (should exited)
              (should (romacs-input--read-submitted state))
              (should (equal (romacs-input--read-result state) "fallback")))
          (setq romacs-input--active-reads (delq state romacs-input--active-reads)))))))

(ert-deftest romacs-input-submit-refuses-nested-recursion-depth ()
  "Submit refuses to run at a mismatched recursion depth without mutating state."
  (let ((hist-sym (make-symbol "romacs-input-depth-hist"))
        (exited nil))
    (set hist-sym nil)
    (with-temp-buffer
      (romacs-input-mode)
      (insert "typed")
      (let ((state (romacs-input--read-create
                    :owner (current-buffer) :buffer (current-buffer)
                    ;; Simulate being inside an inner `recursive-edit' (depth + 2).
                    :depth (- (recursion-depth) 2) :title "Answer"
                    :history hist-sym)))
        (setq romacs-input--read-state state)
        (push state romacs-input--active-reads)
        (unwind-protect
            (cl-letf (((symbol-function 'exit-recursive-edit)
                       (lambda () (setq exited t))))
              (should-error (romacs-input-submit) :type 'user-error)
              (should-not exited)
              (should-not (romacs-input--read-submitted state))
              (should-not (symbol-value hist-sym)))
          (setq romacs-input--active-reads (delq state romacs-input--active-reads)))))))

(ert-deftest romacs-input-killing-prompt-buffer-cancels-read ()
  "Killing a selected prompt buffer cancels the read even when layer cleanup switches buffers."
  (let ((owner (generate-new-buffer " *romacs-input-kill-owner*"))
        (prompt-buf (generate-new-buffer " *romacs-input-kill-prompt*"))
        (aborted nil))
    (unwind-protect
        (let ((state (romacs-input--read-create
                      :owner owner :window (selected-window)
                      :root (romacs-chrome-root-frame) :buffer prompt-buf
                      :depth (recursion-depth) :title "Answer")))
          (cl-letf (((symbol-function 'romacs-input--read-fit)
                     (lambda (&rest _)
                       ;; Simulate `romacs-layer--frame' adding its depth-0 hook after setup,
                       ;; which deletes the child frame and switches `current-buffer' to owner.
                       (with-current-buffer prompt-buf
                         (add-hook 'kill-buffer-hook (lambda () (set-buffer owner)) nil t))
                       (selected-frame)))
                    ((symbol-function 'select-frame-set-input-focus) #'ignore)
                    ((symbol-function 'select-window) #'ignore)
                    ((symbol-function 'recursive-edit)
                     (lambda ()
                       (with-current-buffer prompt-buf
                         (kill-buffer prompt-buf))
                       (should (romacs-input--read-cancelled state))
                       (should (timerp (romacs-input--read-cancel-timer state)))
                       (setq aborted t)
                       (signal 'quit nil))))
            (should (eq 'quit (condition-case nil
                                  (romacs-input--read-run state nil nil)
                                (quit 'quit))))
            (should aborted)
            (should-not (memq state romacs-input--active-reads))
            (should-not (timerp (romacs-input--read-cancel-timer state)))))
      (when (buffer-live-p owner) (kill-buffer owner))
      (when (buffer-live-p prompt-buf) (kill-buffer prompt-buf)))))

(ert-deftest romacs-input-session-preserves-companion-esc-binding ()
  "A companion mode binding `ESC' ([?\\e]) is not shadowed by `[escape]'."
  (let* ((owner (generate-new-buffer " *romacs-input-esc-owner*"))
         (comp (generate-new-buffer " *romacs-input-esc-comp*"))
         (custom-cmd (lambda () (interactive)))
         (map (let ((m (make-sparse-keymap)))
                (define-key m (kbd "ESC") custom-cmd)
                m))
         session)
    (unwind-protect
        (with-current-buffer comp
          (use-local-map map)
          (setq session (romacs-input-create :owner owner :buffer comp))
          ;; Raw `[escape]' stays unbound so `local-function-key-map' translates it to `ESC'.
          (should-not (key-binding [escape]))
          (should (eq (key-binding [?\e]) custom-cmd))
          (should (eq (key-binding (kbd "C-g")) #'romacs-input-session-quit)))
      (when session (romacs-input-destroy session))
      (when (buffer-live-p owner) (kill-buffer owner))
      (when (buffer-live-p comp) (kill-buffer comp)))))

;;; Multi-line session lifecycle, pending pill, and teardown

(ert-deftest romacs-input-session-pending-pill-and-owner-kill-cleanup ()
  "Pending pills keep global hooks active across window switches; owner kill cleans up."
  (let* ((owner (generate-new-buffer " *romacs-input-owner*"))
         (comp (generate-new-buffer " *romacs-input-comp*"))
         (draft "unsent draft")
         (session (romacs-input-create
                   :owner owner :buffer comp
                   :pill-fn (lambda () (and draft (cons "draft pill" 'romacs-layer-glow))))))
    (unwind-protect
        (progn
          (should-not (memq #'romacs-input--follow window-configuration-change-hook))
          ;; Sync pill while owner is not shown: pending-pill keeps tracking alive.
          (romacs-input-sync-pill session)
          (should (romacs-input-session-pending-pill-p session))
          (should (memq #'romacs-input--follow window-configuration-change-hook))
          ;; Clearing pill releases global hooks once nothing tracks.
          (setq draft nil)
          (romacs-input-sync-pill session)
          (should-not (romacs-input-session-pending-pill-p session))
          (should-not (memq #'romacs-input--follow window-configuration-change-hook))
          ;; Re-arm pending pill, then kill owner: destroys session & removes hooks.
          (setq draft "again")
          (romacs-input-sync-pill session)
          (should (memq #'romacs-input--follow window-configuration-change-hook))
          (kill-buffer owner)
          (should (romacs-input-session-destroyed-p session))
          (should-not (memq session romacs-input--sessions))
          (should-not (memq #'romacs-input--follow window-configuration-change-hook)))
      (when (buffer-live-p owner) (kill-buffer owner))
      (when (buffer-live-p comp) (kill-buffer comp)))))

(ert-deftest romacs-input-session-attaches-placeholder-refit-and-dismiss-keys ()
  "Session attaches placeholder, auto-refit, and ESC/C-g without shadowing local binds."
  (let* ((owner (generate-new-buffer " *romacs-input-owner2*"))
         (comp (generate-new-buffer " *romacs-input-comp2*"))
         (fit-calls 0)
         (session (romacs-input-create
                   :owner owner :buffer comp :placeholder "Ask...")))
    (unwind-protect
        (with-current-buffer comp
          (should (overlayp (romacs-input-session-placeholder-ov session)))
          (should (string-search "Ask..." (overlay-get (romacs-input-session-placeholder-ov session) 'after-string)))
          (should (eq (key-binding [escape]) #'romacs-input-session-dismiss))
          (should (eq (key-binding (kbd "C-g")) #'romacs-input-session-quit))
          (setf (romacs-input-session-open-p session) t)
          (cl-letf (((symbol-function 'romacs-input-fit)
                     (lambda (&rest _) (setq fit-calls (1+ fit-calls)) nil)))
            (insert "hello\nworld")
            (should (> fit-calls 0))
            (should-not (overlay-get (romacs-input-session-placeholder-ov session) 'after-string))
            (erase-buffer)
            (should (string-search "Ask..." (overlay-get (romacs-input-session-placeholder-ov session) 'after-string))))
          (romacs-input-session-dismiss)
          (should-not (romacs-input-session-open-p session))
          (setf (romacs-input-session-frame session) nil)
      (romacs-input-destroy session)
          (should-not (romacs-input-session-placeholder-ov session))
          (should-not (eq (key-binding [escape]) #'romacs-input-session-dismiss)))
      (when (buffer-live-p owner) (kill-buffer owner))
      (when (buffer-live-p comp) (kill-buffer comp)))))

(ert-deftest romacs-input-session-suspend-retains-anchor-split ()
  "Opening in a short split retains that split for pill sync and recovery."
  (let* ((owner (generate-new-buffer " *romacs-input-split-owner*"))
         (comp (generate-new-buffer " *romacs-input-split-comp*"))
         (upper (selected-window))
         (lower nil)
         (pill-win nil)
         (session (romacs-input-create
                   :owner owner :buffer comp
                   :pill-fn (lambda () (cons "draft" 'romacs-layer-glow)))))
    (unwind-protect
        (progn
          (set-window-buffer upper owner)
          (setq lower (split-window upper nil 'below))
          (set-window-buffer lower owner)
          (select-window upper)
          (cl-letf (((symbol-function 'romacs-input-active-p) (lambda (&optional _) t))
                    ((symbol-function 'window-edges)
                     (lambda (w &rest _)
                       (if (eq w lower) (list 0 300 400 350) (list 0 0 400 300))))
                    ((symbol-function 'frame-char-width) (lambda (&rest _) 10))
                    ((symbol-function 'frame-char-height) (lambda (&rest _) 20))
                    ((symbol-function 'romacs-input--pill-show)
                     (lambda (_s w _l _r) (setq pill-win w))))
            ;; Open explicitly in the short lower split -> suspends, retains `lower'.
            (romacs-input-open session lower)
            (should (romacs-input-session-suspended-p session))
            (should (eq (romacs-input-session-window session) lower))
            ;; Follow while lower is still short must NOT jump to `upper'!
            (romacs-input--follow)
            (should (romacs-input-session-suspended-p session))
            (should (eq (romacs-input-session-window session) lower))
            (should-not (eq pill-win upper))))
      (setf (romacs-input-session-frame session) nil)
      (romacs-input-destroy session)
      (when (window-live-p lower) (delete-window lower))
      (when (buffer-live-p owner) (kill-buffer owner))
      (when (buffer-live-p comp) (kill-buffer comp)))))

;;; romacs-layer.el hooks: window-bottom-center, lazy text-size, anchor root

(ert-deftest romacs-layer-window-bottom-center-clamps-both-axes ()
  "`window-bottom-center' centres horizontally and clamps height to window text rect."
  (let ((win (selected-window))
        (root (romacs-chrome-root-frame)))
    (cl-letf (((symbol-function 'window-edges)
               (lambda (&rest _) (list 100 200 500 320)))
              ((symbol-function 'frame-char-width) (lambda (&rest _) 10))
              ((symbol-function 'frame-char-height) (lambda (&rest _) 20))
              ((symbol-function 'frame-text-width) (lambda (&rest _) 1000))
              ((symbol-function 'frame-internal-border-width) (lambda (&rest _) 0)))
      ;; Window rect: 400x120. Insets: side 16, bottom 22, top 12. Border: 10.
      ;; Requested: 20 cols (200px) x 10 lines (200px).
      ;; Clamped height: min(200, 120 - 12 - 22 - 20) = 66px.
      ;; Outer width = 220px -> centred x = 100 + (400 - 220)/2 = 190.
      ;; Outer height = 86px -> y = max(212, 320 - 22 - 86) = 212.
      (let ((placed (romacs-layer--placement `(window-bottom-center ,win 16 22 12) 20 10 10 root)))
        (should (equal placed '(190 212 200 66)))))))

(ert-deftest romacs-layer-show-skips-text-size-when-dimensions-given ()
  "`romacs-layer-show' skips `romacs-layer--text-size' when :columns and :lines are supplied."
  (let ((scanned nil)
        (params-seen nil))
    (with-temp-buffer
      (insert (make-string 5000 ?z))
      (cl-letf (((symbol-function 'romacs-layer--frame)
                 (lambda (&rest _) (selected-frame)))
                ((symbol-function 'romacs-layer--text-size)
                 (lambda (&rest _) (setq scanned t) '(10 . 1)))
                ((symbol-function 'modify-frame-parameters)
                 (lambda (_f p) (setq params-seen p)))
                ((symbol-function 'romacs-layer--placement)
                 (lambda (&rest _) '(10 20 200 40)))
                ((symbol-function 'romacs-layer--clamp)
                 (lambda (l tp w h _b &optional _r) (list l tp w h)))
                ((symbol-function 'set-frame-size) #'ignore)
                ((symbol-function 'set-frame-position) #'ignore)
                ((symbol-function 'frame-visible-p) (lambda (&rest _) t))
                ((symbol-function 'make-frame-visible) #'ignore))
        (romacs-layer-show (current-buffer)
                           :position 'center :columns 20 :lines 2
                           :parameters '((romacs-popup-kind . input) (no-accept-focus . nil)))
        (should-not scanned)
        (should (equal (alist-get 'romacs-popup-kind params-seen) 'input))
        (should (eq (alist-get 'no-accept-focus params-seen) nil))))))

(ert-deftest romacs-input-derive-faces-handles-named-colors-and-mid-gray ()
  "Named accents like `gold' and mid-gray `#666666' backgrounds derive legible >= 7:1 cards."
  (let ((saved (mapcar (lambda (f) (cons f (get f 'face-defface-spec)))
                       '(romacs-input-surface romacs-input-header romacs-input-badge
                         romacs-input-key romacs-input-hint romacs-input-placeholder))))
    (unwind-protect
        (cl-letf (((symbol-function 'face-background)
                   (lambda (face &rest _)
                     (if (eq face 'default) "#666666" nil)))
                  ((symbol-function 'face-foreground)
                   (lambda (face &rest _)
                     (pcase face
                       ('default "#ffffff")
                       ('romacs-layer-glow "gold")
                       ('romacs-popup-dim "gray70")
                       ('shadow "gray60")
                       (_ nil))))
                  ((symbol-function 'romacs-chrome-mix) (lambda (_amount) "#7a7a7a")))
          (romacs-input--derive-faces)
          (let* ((surf (plist-get (cdar (get 'romacs-input-surface 'face-defface-spec)) :background))
                 (fg (plist-get (cdar (get 'romacs-input-surface 'face-defface-spec)) :foreground))
                 (key (plist-get (cdar (get 'romacs-input-key 'face-defface-spec)) :foreground))
                 (badge (plist-get (cdar (get 'romacs-input-badge 'face-defface-spec)) :foreground)))
            (should (stringp surf))
            (should (stringp fg))
            (should (>= (romacs-color-contrast fg surf) 7.0))
            (should (>= (romacs-color-contrast key surf) 4.5))
            (should (>= (romacs-color-contrast badge surf) 4.5))))
      (dolist (pair saved)
        (when (cdr pair) (face-spec-set (car pair) (cdr pair) 'face-defface-spec))))))

(ert-deftest romacs-input-read-ignores-own-recursive-depth-without-touching-root-cursor ()
  "Floating read binds ignored recursive depth around `recursive-edit' and leaves root cursor untouched."
  (let* ((owner (generate-new-buffer " *ri-depth-owner*"))
         (buf (generate-new-buffer " *ri-depth-buf*"))
         (root (selected-frame))
         (romacs-input--active-reads nil)
         (romacs-pane-header-ignore-recursive-depth 0)
         (seen-depth nil)
         (root-set nil)
         (state (romacs-input--read-create :owner owner :window (selected-window)
                                           :root root :buffer buf :title "Answer"
                                           :placeholder "Type..." :depth 0)))
    (unwind-protect
        (cl-letf (((symbol-function 'romacs-input--read-fit) (lambda (&rest _) root))
                  ((symbol-function 'select-frame-set-input-focus) #'ignore)
                  ((symbol-function 'select-window) #'ignore)
                  ((symbol-function 'romacs-input--hide-frame) #'ignore)
                  ((symbol-function 'set-frame-parameter)
                   (lambda (f p _v) (when (and (eq f root) (eq p 'cursor-color)) (setq root-set t))))
                  ((symbol-function 'recursive-edit)
                   (lambda ()
                     (setq seen-depth romacs-pane-header-ignore-recursive-depth)
                     (setf (romacs-input--read-submitted state) t
                           (romacs-input--read-result state) "ok"))))
          (should (equal (romacs-input--read-run state nil nil) "ok"))
          (should (= seen-depth 1))
          (should (= romacs-pane-header-ignore-recursive-depth 0))
          (should-not root-set))
      (setq romacs-input--active-reads nil)
      (when (buffer-live-p owner) (kill-buffer owner))
      (when (buffer-live-p buf) (kill-buffer buf)))))

(ert-deftest romacs-input-hide-restores-focus-when-anchor-window-died ()
  "Hiding a focused floating session returns focus to root even if anchor window died."
  (let* ((owner (generate-new-buffer " *ri-dead-win-owner*"))
         (comp (generate-new-buffer " *ri-dead-win-comp*"))
         (session (romacs-input-create :owner owner :buffer comp))
         (focused nil))
    (unwind-protect
        (let ((root (selected-frame)))
          (setf (romacs-input-session-frame session) 'fake-child
                (romacs-input-session-window session) 'dead-win
                (romacs-input-session-open-p session) t)
          (cl-letf (((symbol-function 'selected-frame) (lambda () 'fake-child))
                    ((symbol-function 'window-live-p) (lambda (_) nil))
                    ((symbol-function 'frame-live-p) (lambda (f) (or (eq f root) (eq f 'fake-child))))
                    ((symbol-function 'romacs-chrome-root-frame) (lambda (&rest _) root))
                    ((symbol-function 'romacs-input--hide-frame) #'ignore)
                    ((symbol-function 'select-frame-set-input-focus)
                     (lambda (f) (setq focused f))))
            (romacs-input-hide session nil)
            (should (eq focused root))))
      (setf (romacs-input-session-frame session) nil)
      (romacs-input-destroy session)
      (when (buffer-live-p owner) (kill-buffer owner))
      (when (buffer-live-p comp) (kill-buffer comp)))))

(ert-deftest romacs-input-session-refit-runs-after-depth-zero-cleanup ()
  "Session `after-change-functions' refit runs after depth-0 domain cleanup hooks."
  (let* ((owner (generate-new-buffer " *ri-order-owner*"))
         (comp (generate-new-buffer " *ri-order-comp*"))
         (order nil)
         session)
    (unwind-protect
        (progn
          (with-current-buffer comp
            (add-hook 'after-change-functions (lambda (&rest _) (push 'cleanup order)) nil t))
          (setq session (romacs-input-create :owner owner :buffer comp))
          (setf (romacs-input-session-open-p session) t)
          (cl-letf (((symbol-function 'romacs-input-fit)
                     (lambda (&rest _) (push 'fit order))))
            (with-current-buffer comp
              (insert "x")))
          (should (equal (nreverse order) '(cleanup fit))))
      (when session (romacs-input-destroy session))
      (when (buffer-live-p owner) (kill-buffer owner))
      (when (buffer-live-p comp) (kill-buffer comp)))))

(ert-deftest romacs-input-kill-hook-runs-before-layer-and-preserves-current-buffer ()
  "Companion kill hook runs at depth -50 and preserves current buffer for later hooks."
  (let* ((owner (generate-new-buffer " *ri-kill-owner*"))
         (comp (generate-new-buffer " *ri-kill-comp*"))
         (session (romacs-input-create :owner owner :buffer comp))
         (layer-saw nil))
    (unwind-protect
        (progn
          (with-current-buffer comp
            (add-hook 'kill-buffer-hook
                      (lambda () (setq layer-saw (current-buffer)))
                      nil t))
          (cl-letf (((symbol-function 'romacs-input-destroy)
                     (lambda (s)
                       (setf (romacs-input-session-destroyed-p s) t)
                       (set-buffer owner))))
            (kill-buffer comp))
          (should (romacs-input-session-destroyed-p session))
          (should (eq layer-saw comp)))
      (when (buffer-live-p comp) (kill-buffer comp))
      (when (buffer-live-p owner) (kill-buffer owner))
      (setq romacs-input--sessions (delq session romacs-input--sessions)))))

(ert-deftest romacs-input-follow-recovery-passes-child-cursor-without-mutating-root ()
  "Recovering a suspended session passes child `cursor-color' without changing root."
  (let* ((owner (generate-new-buffer " *ri-rec-owner*"))
         (comp (generate-new-buffer " *ri-rec-comp*"))
         (win (selected-window))
         (root (selected-frame))
         (captured-params nil)
         (root-set nil)
         (session (romacs-input-create :owner owner :buffer comp)))
    (unwind-protect
        (progn
          (set-window-buffer win owner)
          (setf (romacs-input-session-window session) win
                (romacs-input-session-suspended-p session) t)
          (cl-letf (((symbol-function 'romacs-input-active-p) (lambda (&optional _) t))
                    ((symbol-function 'romacs-input--cursor-color) (lambda () "#8839ef"))
                    ((symbol-function 'set-frame-parameter)
                     (lambda (f p _v) (when (and (eq f root) (eq p 'cursor-color)) (setq root-set t))))
                    ((symbol-function 'window-edges) (lambda (&rest _) (list 0 0 800 400)))
                    ((symbol-function 'frame-char-width) (lambda (&rest _) 10))
                    ((symbol-function 'frame-char-height) (lambda (&rest _) 20))
                    ((symbol-function 'romacs-layer-show)
                     (lambda (_buf &rest plist)
                       (setq captured-params (plist-get plist :parameters))
                       root))
                    ((symbol-function 'set-window-margins) #'ignore)
                    ((symbol-function 'romacs-input--show-top) #'ignore)
                    ((symbol-function 'romacs-input--pill-hide) #'ignore))
            (romacs-input--follow)
            (should (romacs-input-session-open-p session))
            (should (equal (alist-get 'cursor-color captured-params) "#8839ef"))
            (should-not root-set)))
      (setf (romacs-input-session-frame session) nil)
      (romacs-input-destroy session)
      (when (buffer-live-p owner) (kill-buffer owner))
      (when (buffer-live-p comp) (kill-buffer comp)))))

(ert-deftest romacs-input-geometry-word-wraps-attachment-display-labels ()
  "Two attachment display labels with spaces word-wrap identically to rendered text."
  (with-temp-buffer
    (let* ((a "[img](/tmp/first.png)")
           (b "[img](/tmp/second.png)")
           (lbl-a "▣ alpha_long_word beta_long_word.png")
           (lbl-b "▣ gamma_long_word delta_long_word.png")
           (rendered (concat "Compare " lbl-a " and " lbl-b " please")))
      (insert "Compare ")
      (let ((a-beg (point)))
        (insert a)
        (overlay-put (make-overlay a-beg (point)) 'display lbl-a))
      (insert " and ")
      (let ((b-beg (point)))
        (insert b)
        (overlay-put (make-overlay b-beg (point)) 'display lbl-b))
      (insert " please")
      (dolist (width '(320 400 500))
        (let ((from-buf (romacs-input-geometry width 400 10 20 10 (current-buffer) 1 10 :header-lines 1))
              (from-str (romacs-input-geometry width 400 10 20 10 rendered 1 10 :header-lines 1)))
          (should (equal from-buf from-str)))))))

;;; A focused input under a menu taking keys (`romacs-floater')
;;
;; A batch Romacs has no child frames: the symbol `composer' stands for a
;; focused input's frame, its root window `input', a window split from
;; `home', the workspace window it is anchored to (`romacs-layer-anchor'),
;; the primitives asked of that frame answering for it.

(defmacro romacs-input-tests--as-composer (&rest body)
  "BODY with the frame `composer' a child of the selected frame, its root
window `input', anchored to `home' and shown while `visible'; each frame
focus is handed to is pushed on `focused'."
  (declare (indent 0))
  `(let ((live (symbol-function 'frame-live-p)) (shown (symbol-function 'frame-visible-p))
         (param (symbol-function 'frame-parameter)) (parent (symbol-function 'frame-parent))
         (frame-of (symbol-function 'window-frame)) (root-window (symbol-function 'frame-root-window)))
     (cl-letf (((symbol-function 'frame-live-p) (lambda (f) (or (eq f 'composer) (funcall live f))))
               ((symbol-function 'frame-visible-p) (lambda (f) (if (eq f 'composer) visible (funcall shown f))))
               ((symbol-function 'make-frame-invisible) (lambda (f &rest _) (when (eq f 'composer) (setq visible nil))))
               ((symbol-function 'frame-parameter)
                (lambda (f p) (if (eq f 'composer) (and (eq p 'romacs-layer-anchor) home) (funcall param f p))))
               ((symbol-function 'frame-parent)
                (lambda (&optional f) (if (eq f 'composer) (selected-frame) (funcall parent f))))
               ((symbol-function 'window-frame) (lambda (&optional w) (if (eq w input) 'composer (funcall frame-of w))))
               ((symbol-function 'frame-root-window)
                (lambda (&optional f) (if (eq f 'composer) input (funcall root-window f))))
               ((symbol-function 'select-frame-set-input-focus) (lambda (f &rest _) (push f focused))))
       ,@body)))

(defmacro romacs-input-tests--composing (rest &rest body)
  "BODY after typing C-h, then REST, events, from `input', the window of an
open input session's frame (`romacs-input-tests--as-composer') over `home',
in `menu', a menu shown in `window' taking keys, its map binding x y.
`hid' holds each (FRAME BUFFER) `romacs-floater-hide-functions' ran with,
`hidden' each menu hidden; a buffer shown outside it runs
`romacs-input--follow'."
  (declare (indent 1))
  `(let* ((home (selected-window)) (old (window-buffer home)) (window (split-window home))
          (input (split-window home nil 'left)) (owner (generate-new-buffer " *ri-owner*"))
          (comp (generate-new-buffer " *ri-comp*")) (menu (generate-new-buffer " *ri-menu*"))
          (session (romacs-input-create :owner owner :buffer comp))
          (visible t) (focused nil) (hid nil) (hidden nil)
          (romacs-floater-hide-functions (list (lambda (frame buffer) (push (list frame buffer) hid))))
          (romacs-floater--keys-buffer nil) (romacs-floater--keys-exit nil)
          (overriding-terminal-local-map overriding-terminal-local-map)
          (display-fn romacs-floater-outside-display-function)
          (romacs-floater-outside-display-function
           (lambda (&rest args) (prog1 (apply display-fn args) (romacs-input--follow))))
          (unread-command-events ,rest))
     (set-window-buffer home owner) (set-window-buffer input comp) (set-window-buffer window menu)
     (with-current-buffer menu
       (use-local-map (let ((map (make-sparse-keymap))) (define-key map (kbd "x y") #'ignore) map)))
     (setf (romacs-input-session-frame session) 'composer (romacs-input-session-window session) home
           (romacs-input-session-open-p session) t)
     (unwind-protect
         (romacs-input-tests--as-composer
           (cl-letf (((symbol-function 'romacs-popup-hide) (lambda (buffer) (push buffer hidden))))
             (select-window input)
             (romacs-popup-take-keys menu)
             (romacs-floater--menu-key (kbd "C-h"))
             ,@body))
       (when romacs-floater--keys-exit (funcall romacs-floater--keys-exit))
       (setf (romacs-input-session-frame session) nil)
       (romacs-input-destroy session)
       (select-window home)
       (delete-window input) (delete-window window) (set-window-buffer home old)
       (dolist (buffer (list owner comp menu (get-buffer "*Help*"))) (when (buffer-live-p buffer) (kill-buffer buffer))))))

(ert-deftest romacs-input-help-c-in-a-menu-keeps-the-composer-focused ()
  "C-h c over a focused input describes the menu's key and leaves the
input open, selected and shown, and the menu taking keys."
  (romacs-input-tests--composing (list ?c ?x ?y)
    (should (eq (selected-window) input))
    (should (romacs-input-session-open-p session))
    (should (eq visible t))
    (should-not hid)
    (should-not focused)
    (should-not hidden)
    (should (eq romacs-floater--keys-buffer menu))))

(ert-deftest romacs-input-help-k-in-a-menu-hides-the-composer-through-the-seam ()
  "C-h k over a focused input shows *Help* in the workspace window: the
input, the focused frame while the help command runs, hides through
`romacs-floater-hide-frame', focus goes back to the root once, and the
input is never selected again."
  (romacs-input-tests--composing (list ?k ?x ?y)
    (should (eq (window-buffer home) (get-buffer "*Help*")))
    (should-not (romacs-input-session-open-p session))
    (should-not visible)
    (should (equal hid (list (list 'composer comp))))
    (should (equal focused (list (selected-frame))))
    (should (eq (selected-window) home))
    (should (eq (current-buffer) (get-buffer "*Help*")))
    (should (equal hidden (list menu)))
    (should-not romacs-floater--keys-buffer)))

(ert-deftest romacs-input-hide-hands-focus-back-once ()
  "Hiding the focused input runs `romacs-floater-hide-functions' with its
frame and buffer and focuses the root once, selecting the owner's window."
  (let* ((home (selected-window)) (old (window-buffer home)) (input (split-window home nil 'left))
         (owner (generate-new-buffer " *ri-once-owner*")) (comp (generate-new-buffer " *ri-once-comp*"))
         (session (romacs-input-create :owner owner :buffer comp))
         (visible t) (focused nil) (hid nil)
         (romacs-floater-hide-functions (list (lambda (frame buffer) (push (list frame buffer) hid)))))
    (set-window-buffer home owner) (set-window-buffer input comp)
    (setf (romacs-input-session-frame session) 'composer (romacs-input-session-window session) home
          (romacs-input-session-open-p session) t)
    (unwind-protect
        (romacs-input-tests--as-composer
          (select-window input)
          (let ((romacs-floater--logical-frame 'composer)) (romacs-input-hide session))
          (should (equal hid (list (list 'composer comp))))
          (should (equal focused (list (selected-frame))))
          (should (eq (selected-window) home)))
      (setf (romacs-input-session-frame session) nil)
      (romacs-input-destroy session)
      (select-window home) (delete-window input) (set-window-buffer home old)
      (kill-buffer owner) (kill-buffer comp))))

(ert-deftest romacs-input-read-teardown-hides-through-the-seam ()
  "A floating read's teardown hides its frame through
`romacs-floater-hide-functions' and focuses its owner's root once."
  (let* ((home (selected-window)) (input (split-window home nil 'left))
         (buf (generate-new-buffer " *ri-read*")) (visible t) (focused nil) (hid nil)
         (romacs-floater-hide-functions (list (lambda (frame buffer) (push (list frame buffer) hid))))
         (romacs-input--active-reads nil)
         (state (romacs-input--read-create :owner (window-buffer home) :window home :root (selected-frame)
                                           :buffer buf :frame 'composer :depth 0)))
    (set-window-buffer input buf)
    (unwind-protect
        (romacs-input-tests--as-composer
          (select-window input)
          (let ((romacs-floater--logical-frame 'composer)) (romacs-input--read-teardown state))
          (should (equal hid (list (list 'composer buf))))
          (should (equal focused (list (selected-frame))))
          (should (eq (selected-window) home))
          (should-not (buffer-live-p buf)))
      (when (window-live-p input) (select-window home) (delete-window input))
      (when (buffer-live-p buf) (kill-buffer buf)))))

(ert-deftest romacs-input-shows-run-the-floater-show-functions ()
  "An input or pill layer shown anew runs `romacs-floater-show-functions'
with its frame and `input'; another kind's layer does not."
  (should (memq #'romacs-input--announce (default-value 'romacs-layer-show-functions)))
  (let* ((ran nil) (kind 'input) (param (symbol-function 'frame-parameter))
         (romacs-layer-show-functions (list #'romacs-input--announce))
         (romacs-floater-show-functions (list (lambda (frame kind) (push (list frame kind) ran)))))
    (cl-letf (((symbol-function 'frame-parameter)
               (lambda (f p) (if (eq f 'layer) (and (eq p 'romacs-popup-kind) kind) (funcall param f p)))))
      (run-hook-with-args 'romacs-layer-show-functions 'layer)
      (setq kind 'palette)
      (run-hook-with-args 'romacs-layer-show-functions 'layer))
    (should (equal ran '((layer input))))))

(ert-deftest romacs-input-anchors-at-the-workspace-window ()
  "A floating input anchors at the window the user works in, the one a
layer it was asked from is anchored to."
  (let* ((home (selected-window)) (input (split-window home nil 'left)) (visible t) (focused nil))
    (unwind-protect
        (romacs-input-tests--as-composer
          (select-window input)
          (should (eq (romacs-input--default-anchor-window) home)))
      (select-window home) (delete-window input))))

(provide 'romacs-input-tests)
;;; romacs-input-tests.el ends here

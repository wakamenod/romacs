;;; romacs-popup-keys-tests.el --- Menus that take keys -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>
(require 'ert)
(require 'cl-lib)
(require 'romacs-popup)

(defvar romacs-popup-keys-tests--ran nil)

(defun romacs-popup-keys-tests--down ()
  (interactive)
  (forward-line 1)
  (push (list (current-buffer) (selected-window) (point)) romacs-popup-keys-tests--ran))

(defvar-keymap romacs-popup-keys-tests-map
  :suppress t
  "n" #'romacs-popup-keys-tests--down)

(defun romacs-popup-keys-tests--unrecorded (keys)
  "KEYS as `romacs-floater--menu-key' requeues them: each event unrecorded."
  (mapcar (lambda (ev) (cons 'no-record ev)) (listify-key-sequence keys)))

(defmacro romacs-popup-keys-tests--with (&rest body)
  "BODY with `menu', a buffer of lines shown in `window' (a menu's stand-in),
taking keys, and `home', the window the user was in."
  (declare (indent 0))
  `(let ((menu (generate-new-buffer " *menu*"))
         (home (selected-window))
         (romacs-popup-keys-tests--ran nil)
         (romacs-floater--keys-buffer nil)
         (romacs-floater--keys-exit nil)
         (overriding-terminal-local-map overriding-terminal-local-map)
         (hidden nil))
     (with-current-buffer menu
       (insert "one\ntwo\nthree\n")
       (goto-char (point-min))
       (use-local-map romacs-popup-keys-tests-map))
     (let ((window (split-window home)))
       (set-window-buffer window menu)
       (unwind-protect
           (cl-letf (((symbol-function 'romacs-popup-hide) (lambda (buffer) (push buffer hidden))))
             (romacs-popup-take-keys menu)
             ,@body)
         (when romacs-floater--keys-exit (funcall romacs-floater--keys-exit))
         (delete-window window)
         (kill-buffer menu)))))

(ert-deftest romacs-popup-keys-run-in-the-menu ()
  (romacs-popup-keys-tests--with
    (should (memq romacs-floater--keys-map (cdr overriding-terminal-local-map)))
    (romacs-floater--menu-key (kbd "n"))
    ;; The menu's own command, in its buffer and window: point moves there.
    (should (equal (car romacs-popup-keys-tests--ran) (list menu window 5)))
    (should (= (window-point window) 5))
    (should (eq (selected-window) home))
    (should (eq romacs-floater--keys-buffer menu))))

(ert-deftest romacs-popup-keys-another-key-hides-and-runs ()
  (romacs-popup-keys-tests--with
    (let ((unread-command-events nil))
      (romacs-floater--menu-key (kbd "C-x"))
      ;; A keyboard macro recorded it as typed: replayed, it is not again.
      (should (equal unread-command-events (romacs-popup-keys-tests--unrecorded (kbd "C-x"))))
      (should (equal hidden (list menu)))
      (should-not romacs-floater--keys-buffer)
      (should-not (memq romacs-floater--keys-map (cdr overriding-terminal-local-map))))))

(ert-deftest romacs-popup-keys-a-remapped-key-is-the-menu-s ()
  ;; The menu's map remaps `self-insert-command': a letter stays in it.
  (romacs-popup-keys-tests--with
    (let ((unread-command-events nil))
      (should (eq (romacs-floater--menu-command (kbd "z") romacs-popup-keys-tests-map) 'undefined))
      (should (null unread-command-events)))))

(ert-deftest romacs-popup-keys-a-remap-whatever-the-user-s-buffer-binds ()
  ;; Typed from a buffer whose own map binds the letter (a chat's
  ;; transcript): the menu remaps the global command, so it stays the menu's.
  (with-temp-buffer
    (use-local-map (let ((map (make-sparse-keymap))) (define-key map "z" #'forward-char) map))
    (should (eq (romacs-floater--menu-command (kbd "z") romacs-popup-keys-tests-map) 'undefined))))

(ert-deftest romacs-popup-keys-a-function-key-reads-as-its-key ()
  ;; The menu reads raw events: M-<return> is bound as M-RET, <tab> as TAB.
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "M-RET") #'ignore)
    (define-key map (kbd "TAB") #'forward-char)
    (should (eq (romacs-floater--menu-command [M-return] map) #'ignore))
    (should (eq (romacs-floater--menu-command [tab] map) #'forward-char))
    (should-not (romacs-floater--menu-command [f5] map))))

(ert-deftest romacs-popup-keys-a-shown-buffer-goes-where-the-user-was ()
  ;; A command of the menu shows another buffer: in the user's window, the
  ;; menu hidden; its own buffer stays in the menu.
  (romacs-popup-keys-tests--with
    (let ((other (generate-new-buffer " *other*")) (where nil))
      (unwind-protect
          (progn
            (cl-letf (((symbol-function 'romacs-popup-keys-tests--down)
                       (lambda () (interactive) (setq where (display-buffer menu)))))
              (romacs-floater--menu-key (kbd "n")))
            (should (eq where window))
            (should-not hidden)
            (cl-letf (((symbol-function 'romacs-popup-keys-tests--down)
                       (lambda () (interactive) (pop-to-buffer other) (setq where (selected-window)))))
              (romacs-floater--menu-key (kbd "n")))
            (should (eq where home))
            (should (eq (window-buffer home) other))
            (should (equal hidden (list menu)))
            (should-not romacs-floater--keys-buffer)
            ;; Its map is gone, not back once the command's bindings end.
            (should-not (memq romacs-floater--keys-map (cdr overriding-terminal-local-map))))
        (kill-buffer other)))))

(ert-deftest romacs-popup-keys-quit-window-hides ()
  (romacs-popup-keys-tests--with
    (with-current-buffer menu
      (use-local-map (let ((map (make-sparse-keymap))) (define-key map "q" #'quit-window) map)))
    (romacs-floater--menu-key (kbd "q"))
    (should (equal hidden (list menu)))
    (should (eq (window-buffer window) menu))
    (should-not romacs-floater--keys-buffer)))

(ert-deftest romacs-popup-keys-its-post-command-hook-follows-each-key ()
  (romacs-popup-keys-tests--with
    (let ((seen nil))
      (with-current-buffer menu
        (add-hook 'post-command-hook (lambda () (push (point) seen)) nil t))
      (romacs-floater--menu-key (kbd "n"))
      (romacs-floater--menu-key (kbd "n"))
      (should (equal seen '(9 5))))))

(ert-deftest romacs-popup-keys-show-no-hints ()
  ;; The menu shows its keys itself: its map is no transient map's hints.
  (let ((romacs-popup--hint-maps (make-hash-table :test 'eq)))
    (advice-add 'set-transient-map :around #'romacs-popup--set-transient-map)
    (unwind-protect
        (romacs-popup-keys-tests--with
          (should-not (gethash romacs-floater--keys-map romacs-popup--hint-maps)))
      (advice-remove 'set-transient-map #'romacs-popup--set-transient-map))))

(ert-deftest romacs-popup-keys-one-map-however-often-asked ()
  (romacs-popup-keys-tests--with
    (romacs-popup-take-keys menu)
    (should (= (cl-count romacs-floater--keys-map (cdr overriding-terminal-local-map)) 1))))

(ert-deftest romacs-popup-keys-outside-pointer-and-wheel-dismiss ()
  (romacs-popup-keys-tests--with
    (let* ((other (selected-window))
           (click (vector (list 'mouse-1 (list other 1 '(0 . 0) 0))))
           (wheel (vector (list 'wheel-down (list other 1 '(0 . 0) 0))))
           (inside (vector (list 'mouse-1 (list window 1 '(0 . 0) 0)))))
      (should (romacs-floater--outside-mouse-p click window))
      (should (romacs-floater--outside-mouse-p wheel window))
      (should-not (romacs-floater--outside-mouse-p inside window))
      (let ((unread-command-events nil))
        (romacs-floater--menu-key click)
        (should (equal hidden (list menu)))
        (should-not romacs-floater--keys-buffer)
        (should (equal unread-command-events (romacs-popup-keys-tests--unrecorded click)))))))

(ert-deftest romacs-popup-keys-dismiss-ends-keys-and-hides ()
  (romacs-popup-keys-tests--with
    (romacs-popup-dismiss menu)
    (should (equal hidden (list menu)))
    (should-not romacs-floater--keys-buffer)))

(ert-deftest romacs-popup-keys-command-dismiss-clears-transient-map ()
  (romacs-popup-keys-tests--with
    (cl-letf (((symbol-function 'romacs-popup-keys-tests--down)
               (lambda () (interactive) (romacs-popup-dismiss menu))))
      (romacs-floater--menu-key (kbd "n")))
    (should (equal hidden (list menu)))
    (should-not romacs-floater--keys-buffer)
    (should-not romacs-floater--keys-exit)
    (should-not (memq romacs-floater--keys-map (cdr overriding-terminal-local-map)))))

(ert-deftest romacs-popup-keys-command-dismiss-before-error-clears-map ()
  (romacs-popup-keys-tests--with
    (cl-letf (((symbol-function 'romacs-popup-keys-tests--down)
               (lambda () (interactive) (romacs-popup-dismiss menu) (user-error "abort"))))
      (should-error (romacs-floater--menu-key (kbd "n")) :type 'user-error))
    (should-not romacs-floater--keys-buffer)
    (should-not (memq romacs-floater--keys-map (cdr overriding-terminal-local-map)))))

(ert-deftest romacs-popup-keys-orphaned-map-is-popped-before-unread ()
  (romacs-popup-keys-tests--with
    (setq romacs-floater--keys-buffer nil romacs-floater--keys-exit nil)
    (should (memq romacs-floater--keys-map (cdr overriding-terminal-local-map)))
    (let ((unread-command-events nil))
      (romacs-floater--menu-key (kbd "x"))
      (should (equal unread-command-events (romacs-popup-keys-tests--unrecorded (kbd "x"))))
      (should-not (memq romacs-floater--keys-map (cdr overriding-terminal-local-map))))))

(ert-deftest romacs-popup-keys-a-command-s-transient-map-stays-on-top ()
  ;; A menu command activates a map of its own (C-u's, a repeat map): it
  ;; takes keys first, the menu's beneath it, and the menu's is on top again
  ;; once it ends.
  (romacs-popup-keys-tests--with
    (let* ((inner (make-sparse-keymap)) (exit nil))
      (cl-letf (((symbol-function 'romacs-popup-keys-tests--down)
                 (lambda () (interactive) (setq exit (set-transient-map inner t)))))
        (romacs-floater--menu-key (kbd "n")))
      (should (eq (cadr overriding-terminal-local-map) inner))
      (should (memq romacs-floater--keys-map (cddr overriding-terminal-local-map)))
      (should (eq romacs-floater--keys-buffer menu))
      (funcall exit)
      (should (eq (cadr overriding-terminal-local-map) romacs-floater--keys-map)))))

(ert-deftest romacs-popup-keys-a-one-shot-map-s-key-keeps-the-menu ()
  ;; C-u's map, armed for one key: that key's command keeps the menu, whose
  ;; map is on top again after it.
  (romacs-popup-keys-tests--with
    (let ((inner (make-sparse-keymap)) (pre-command-hook pre-command-hook))
      (define-key inner "2" #'ignore)
      (cl-letf (((symbol-function 'romacs-popup-keys-tests--down)
                 (lambda () (interactive) (set-transient-map inner))))
        (romacs-floater--menu-key (kbd "n")))
      (let ((this-command #'ignore)) (run-hooks 'pre-command-hook))
      (should (eq romacs-floater--keys-buffer menu))
      (should (eq (cadr overriding-terminal-local-map) romacs-floater--keys-map)))))

(ert-deftest romacs-popup-keys-restore-keeps-the-maps-below-the-menu ()
  ;; A map active before the menu stays beneath it.
  (let ((overriding-terminal-local-map nil) (outer (make-sparse-keymap)) (inner (make-sparse-keymap)))
    (internal-push-keymap outer 'overriding-terminal-local-map)
    (internal-push-keymap inner 'overriding-terminal-local-map)
    (romacs-floater--keys-restore outer)
    (should (equal (cdr overriding-terminal-local-map)
                   (list inner romacs-floater--keys-map outer 'add-keymap-witness)))
    ;; Never twice.
    (romacs-floater--keys-restore outer)
    (should (= (cl-count romacs-floater--keys-map overriding-terminal-local-map) 1))))

(ert-deftest romacs-popup-keys-a-successor-on-exit-opens-keeps-its-map ()
  (romacs-popup-keys-tests--with
    (let ((next (generate-new-buffer " *next*")))
      (unwind-protect
          (progn
            (romacs-floater--keys-done)
            (cl-letf (((symbol-function 'romacs-floater--keys-window) (lambda () window)))
              (romacs-popup-take-keys menu (lambda () (romacs-popup-take-keys next))))
            (romacs-popup-dismiss)
            (should (eq romacs-floater--keys-buffer next))
            (should (memq romacs-floater--keys-map (cdr overriding-terminal-local-map))))
        (kill-buffer next)))))

(ert-deftest romacs-popup-keys-a-minibuffer-opened-over-the-menu-ends-it ()
  ;; A timer's prompt over the idle menu: the key typed there ends the
  ;; menu, so the minibuffer reads it.  One a menu command reads, its map
  ;; set aside, keeps it.
  (romacs-popup-keys-tests--with
    (cl-letf (((symbol-function 'minibuffer-depth) (lambda () 1)))
      (internal-pop-keymap romacs-floater--keys-map 'overriding-terminal-local-map)
      (let ((this-command #'self-insert-command)) (run-hooks 'pre-command-hook))
      (should (eq romacs-floater--keys-buffer menu))
      (internal-push-keymap romacs-floater--keys-map 'overriding-terminal-local-map)
      (let ((this-command #'romacs-floater-menu-key)) (run-hooks 'pre-command-hook))
      (should-not romacs-floater--keys-buffer)
      (should (equal hidden (list menu)))
      (should-not (memq romacs-floater--keys-map (cdr overriding-terminal-local-map))))))

(ert-deftest romacs-popup-keys-help-prefix-describes-menu-bindings ()
  (romacs-popup-keys-tests--with
    (should (eq (romacs-floater--menu-command (kbd "C-h") romacs-popup-keys-tests-map) 'help-command))
    (should (eq (romacs-floater--menu-command (kbd "C-h k") romacs-popup-keys-tests-map) #'describe-key))
    (should (eq (romacs-floater--menu-command [f1 ?m] romacs-popup-keys-tests-map) #'describe-mode))
    (let ((seen-buf nil) (seen-binding nil) (help-buf (generate-new-buffer " *help-test*")))
      (unwind-protect
          (progn
            ;; C-h c keeps the menu open and reads the menu buffer's own binding.
            (cl-letf (((symbol-function 'read-event) (lambda (&rest _) ?c))
                      ((symbol-function 'describe-key-briefly)
                       (lambda () (interactive)
                         (setq seen-buf (current-buffer)
                               seen-binding (key-binding (kbd "n"))))))
              (romacs-floater--menu-key (kbd "C-h")))
            (should (eq seen-buf menu))
            (should (eq seen-binding #'romacs-popup-keys-tests--down))
            (should-not hidden)
            (should (eq romacs-floater--keys-buffer menu))
            ;; C-h k displaying a help buffer puts it in the user's window and dismisses the menu.
            (setq seen-buf nil seen-binding nil)
            (cl-letf (((symbol-function 'read-event) (lambda (&rest _) ?k))
                      ((symbol-function 'describe-key)
                       (lambda () (interactive)
                         (setq seen-buf (current-buffer)
                               seen-binding (key-binding (kbd "n")))
                         (display-buffer help-buf))))
              (romacs-floater--menu-key (kbd "C-h")))
            (should (eq seen-buf menu))
            (should (eq seen-binding #'romacs-popup-keys-tests--down))
            (should (eq (window-buffer home) help-buf))
            (should (equal hidden (list menu)))
            (should-not romacs-floater--keys-buffer))
        (kill-buffer help-buf)))))

;;;; Help keys, run for real
;;
;; A global help key's command runs with the workspace window selected,
;; so the root frame, and the menu's buffer current: it reads and
;; describes the menu's keys, and its help shows in the workspace window.
;; A batch Romacs has no child frames: `input' below, a split window,
;; stands for a focused input layer anchored to `home'.

(defun romacs-popup-keys-tests--two ()
  (interactive)
  (push 'two romacs-popup-keys-tests--ran))

(defun romacs-popup-keys-tests--open ()
  (interactive)
  (display-buffer (get-buffer-create " *opened*")))

(defmacro romacs-popup-keys-tests--typed (spec &rest body)
  "BODY after typing in the menu of `romacs-popup-keys-tests--with', in
text mode, its map binding `x y' and RET too.  SPEC is (FIRST REST
INPUT): FIRST, a key vector, is typed and REST, events, read after it.
With INPUT, it is typed from `input', a window standing for a focused
input layer anchored to `home', hidden once `gone' holds it, as a
window change after a buffer shows outside the menu makes it.  `said'
holds each message with the window selected and the buffer current;
`old' is home's buffer, restored after."
  (declare (indent 1))
  (pcase-let ((`(,first ,rest ,input) spec))
    `(romacs-popup-keys-tests--with
       (with-current-buffer menu
         (text-mode)
         (use-local-map (let ((map (make-sparse-keymap)))
                          (set-keymap-parent map romacs-popup-keys-tests-map)
                          (define-key map (kbd "x y") #'romacs-popup-keys-tests--two)
                          (define-key map (kbd "RET") #'romacs-popup-keys-tests--open)
                          map)))
       (let* ((said nil) (gone nil) (old (window-buffer home))
              (input (and ,input (split-window home nil 'left)))
              (message-fn (symbol-function 'message))
              (display-fn romacs-floater-outside-display-function)
              (unread-command-events ,rest))
         (ignore gone)
         (unwind-protect
             (cl-letf* (((symbol-function 'message)
                         (lambda (format &rest args)
                           (when format
                             (push (list (apply #'format-message format args) (selected-window) (current-buffer)) said))
                           (apply message-fn format args))))
               (when input
                 (select-window input)
                 (cl-letf* (((symbol-function 'romacs-layer-workspace-window) (lambda (&optional _) home))
                            ((symbol-function 'romacs-floater-window-shown-p)
                             (lambda (w) (and (window-live-p w) (not (memq w gone)))))
                            (window-configuration-change-hook (list (lambda () (push input gone))))
                            (romacs-floater-outside-display-function
                             (lambda (&rest args)
                               (prog1 (apply display-fn args) (run-hooks 'window-configuration-change-hook)))))
                   (romacs-floater--menu-key ,first)
                   ,@body))
               (unless input
                 (romacs-floater--menu-key ,first)
                 ,@body))
           (when (window-live-p input) (select-window home) (delete-window input))
           (set-window-buffer home old)
           (dolist (name '("*Help*" " *opened*" " *Metahelp*"))
             (when (get-buffer name) (kill-buffer name))))))))

(defun romacs-popup-keys-tests--told (said)
  "The message of SAID telling what a key runs."
  (seq-find (lambda (m) (string-match-p "runs the command" (car m))) said))

(defun romacs-popup-keys-tests--help-text ()
  "The *Help* buffer's text."
  (with-current-buffer "*Help*" (buffer-substring-no-properties (point-min) (point-max))))

(ert-deftest romacs-popup-keys-help-c-reads-the-menu-s-keys ()
  (romacs-popup-keys-tests--typed ((kbd "C-h") (list ?c ?x ?y))
    (let ((told (romacs-popup-keys-tests--told said)))
      (should (string-match-p "x y runs the command romacs-popup-keys-tests--two" (car told)))
      ;; Asked from the workspace window, never the menu's.
      (should (eq (nth 1 told) home))
      (should (eq (nth 2 told) menu)))
    (should-not hidden)
    (should (eq romacs-floater--keys-buffer menu))
    (should (eq (selected-window) home))
    (should (memq romacs-floater--keys-map (cdr overriding-terminal-local-map)))))

(ert-deftest romacs-popup-keys-help-k-describes-the-menu-s-key-in-home ()
  (romacs-popup-keys-tests--typed ((kbd "C-h") (list ?k ?x ?y))
    (should (eq (window-buffer home) (get-buffer "*Help*")))
    (should (string-match-p "x y runs the command romacs-popup-keys-tests--two"
                            (romacs-popup-keys-tests--help-text)))
    (should (eq (window-buffer window) menu))
    (should (equal hidden (list menu)))
    (should-not romacs-floater--keys-buffer)))

(ert-deftest romacs-popup-keys-help-m-and-b-describe-the-menu ()
  (romacs-popup-keys-tests--typed ((kbd "C-h") (list ?m))
    (should (eq (window-buffer home) (get-buffer "*Help*")))
    (should (string-match-p "Major mode text-mode" (romacs-popup-keys-tests--help-text)))
    (should (equal hidden (list menu))))
  (romacs-popup-keys-tests--typed ((kbd "C-h") (list ?b))
    (should (eq (window-buffer home) (get-buffer "*Help*")))
    (should (string-match-p "romacs-popup-keys-tests--two" (romacs-popup-keys-tests--help-text)))
    (should (equal hidden (list menu)))))

(ert-deftest romacs-popup-keys-help-for-help-stays-in-the-root ()
  ;; `help--help-screen' compares the frame it pops its screen in with the
  ;; one selected when it started, iconifying a new one: both the root's.
  (dolist (rest (list (list ?? ?\C-z) (list help-char ?\C-z)))
    (let ((iconified nil) (popped nil) (pop (symbol-function 'pop-to-buffer)))
      (cl-letf (((symbol-function 'iconify-frame) (lambda (&rest args) (push args iconified)))
                ((symbol-function 'pop-to-buffer)
                 (lambda (&rest args)
                   (push (list (selected-window) (selected-frame)) popped)
                   (prog1 (apply pop args) (push (window-frame) popped)))))
        (romacs-popup-keys-tests--typed ((kbd "C-h") rest)
          (should (= (length popped) 2))
          (should (eq (car (nth 1 popped)) home))
          (should (eq (cadr (nth 1 popped)) (car popped)))
          (should-not iconified)
          (should (eq (frame-visible-p (window-frame home)) t))
          ;; Its screen showed in home, which has its buffer back.
          (should (eq (window-buffer home) old))
          (should (equal hidden (list menu))))))))

(ert-deftest romacs-popup-keys-help-f-and-v-show-in-home ()
  (cl-letf (((symbol-function 'completing-read) (lambda (&rest _) "car")))
    (romacs-popup-keys-tests--typed ((kbd "C-h") (list ?f))
      (should (eq (window-buffer home) (get-buffer "*Help*")))
      (should (string-match-p "\\bcar\\b" (romacs-popup-keys-tests--help-text)))
      (should (equal hidden (list menu)))
      (should-not romacs-floater--keys-buffer)))
  (cl-letf (((symbol-function 'completing-read) (lambda (&rest _) "fill-column")))
    (romacs-popup-keys-tests--typed ((kbd "C-h") (list ?v))
      (should (eq (window-buffer home) (get-buffer "*Help*")))
      (should (string-match-p "fill-column" (romacs-popup-keys-tests--help-text)))
      (should (equal hidden (list menu))))))

(ert-deftest romacs-popup-keys-help-c-from-an-input-keeps-its-focus ()
  (romacs-popup-keys-tests--typed ((kbd "C-h") (list ?c ?x ?y) t)
    (let ((told (romacs-popup-keys-tests--told said)))
      (should (string-match-p "romacs-popup-keys-tests--two" (car told)))
      (should (eq (nth 1 told) home)))
    (should (eq (selected-window) input))
    (should-not gone)
    (should-not hidden)
    (should (eq romacs-floater--keys-buffer menu))))

(ert-deftest romacs-popup-keys-help-k-from-an-input-never-reselects-it ()
  (romacs-popup-keys-tests--typed ((kbd "C-h") (list ?k ?x ?y) t)
    (should (eq (window-buffer home) (get-buffer "*Help*")))
    (should-not (eq (window-buffer input) (get-buffer "*Help*")))
    (should (equal gone (list input)))
    (should (eq (selected-window) home))
    ;; Its buffer current, never the hidden input's.
    (should (eq (current-buffer) (window-buffer home)))
    (should (equal hidden (list menu)))))

(ert-deftest romacs-popup-keys-a-menu-command-from-an-input-opens-in-home ()
  (romacs-popup-keys-tests--typed ((kbd "RET") nil t)
    (should (eq (window-buffer home) (get-buffer " *opened*")))
    (should-not (eq (window-buffer input) (get-buffer " *opened*")))
    (should (eq (window-buffer window) menu))
    (should (equal gone (list input)))
    ;; The menu's window was selected for the command: the workspace now.
    (should (eq (selected-window) home))
    (should (equal hidden (list menu)))
    (should-not romacs-floater--keys-buffer)))

(ert-deftest romacs-popup-keys-help-screen-keys-describe-the-menu ()
  ;; A help key of `help-for-help''s screen runs for the menu too.
  (dolist (rest (list (list ?? ?k ?x ?y) (list help-char ?k ?x ?y)))
    (romacs-popup-keys-tests--typed ((kbd "C-h") rest)
      (should (eq (window-buffer home) (get-buffer "*Help*")))
      (should (string-match-p "x y runs the command romacs-popup-keys-tests--two"
                              (romacs-popup-keys-tests--help-text)))
      (should (equal hidden (list menu)))
      ;; `call-interactively' is advised only while the help command runs.
      (should-not (advice-member-p #'romacs-floater--help-advice 'call-interactively))))
  (romacs-popup-keys-tests--typed ((kbd "C-h") (list ?? ?m))
    (should (string-match-p "Major mode text-mode" (romacs-popup-keys-tests--help-text))))
  (romacs-popup-keys-tests--typed ((kbd "C-h") (list ?? ?b))
    (should (string-match-p "romacs-popup-keys-tests--two" (romacs-popup-keys-tests--help-text)))))

(ert-deftest romacs-popup-keys-a-command-that-closes-the-menu-keeps-its-selection ()
  ;; A menu command dismisses the menu and opens a window of its own (a
  ;; picked date's input): that window stays selected, its buffer current.
  (romacs-popup-keys-tests--with
    (let* ((other (split-window home nil 'left)) (buffer (generate-new-buffer " *picked*")))
      (set-window-buffer other buffer)
      (unwind-protect
          (cl-letf (((symbol-function 'romacs-popup-keys-tests--down)
                     (lambda () (interactive) (romacs-popup-dismiss menu) (select-window other))))
            (romacs-floater--menu-key (kbd "n"))
            (should (eq (selected-window) other))
            (should (eq (current-buffer) buffer))
            (should (equal hidden (list menu)))
            (should-not romacs-floater--keys-buffer))
        (select-window home)
        (delete-window other)
        (kill-buffer buffer)))))

(provide 'romacs-popup-keys-tests)
;;; romacs-popup-keys-tests.el ends here

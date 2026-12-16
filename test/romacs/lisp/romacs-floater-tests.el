;;; romacs-floater-tests.el --- Floaters: kinds, focus and hiding  -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; A batch Romacs has one frame and no child frames, so the frame tree
;; here is a fake one: symbols for windows and frames, the window and
;; frame primitives answered from two tables.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'romacs-popup)

(defmacro romacs-floater-tests--world (windows frames selected &rest body)
  "BODY in a fake frame tree.  WINDOWS is a list of (WINDOW FRAME
MINIBUFFER-P BUFFER), FRAMES of (FRAME PARENT VISIBLE PARAMETERS
FIRST-WINDOW), SELECTED the selected window.  BODY sees them as `ws',
`fs' and `sel', and `msw' (the window a minibuffer was entered from),
`focused' (frames given input focus) and `chosen' (windows selected)."
  (declare (indent 3))
  `(let* ((ws (copy-tree ,windows)) (fs (copy-tree ,frames)) (sel ,selected) (msw nil) (focused nil) (chosen nil))
     (ignore msw focused chosen)
     (cl-letf* (((symbol-function 'window-live-p) (lambda (w) (and (assq w ws) t)))
                ((symbol-function 'window-minibuffer-p) (lambda (&optional w) (nth 2 (assq (or w sel) ws))))
                ((symbol-function 'window-frame) (lambda (&optional w) (nth 1 (assq (or w sel) ws))))
                ((symbol-function 'window-buffer) (lambda (&optional w) (nth 3 (assq (or w sel) ws))))
                ((symbol-function 'buffer-live-p)
                 (lambda (b) (or (and b (symbolp b)) (and (bufferp b) (buffer-name b) t))))
                ((symbol-function 'framep) (lambda (f) (and (assq f fs) t)))
                ((symbol-function 'frame-live-p) (lambda (f) (and (assq f fs) t)))
                ((symbol-function 'frame-parent) (lambda (&optional f) (nth 1 (assq f fs))))
                ((symbol-function 'frame-visible-p) (lambda (f) (nth 2 (assq f fs))))
                ((symbol-function 'frame-parameter) (lambda (f p) (alist-get p (nth 3 (assq f fs)))))
                ((symbol-function 'make-frame-invisible) (lambda (f &rest _) (setf (nth 2 (assq f fs)) nil)))
                ((symbol-function 'frame-selected-window) (lambda (&optional f) (nth 4 (assq f fs))))
                ((symbol-function 'frame-root-window) (lambda (&optional f) (nth 4 (assq f fs))))
                ((symbol-function 'frame-first-window) (lambda (&optional f) (nth 4 (assq f fs))))
                ((symbol-function 'get-mru-window) #'ignore)
                ((symbol-function 'selected-window) (lambda () sel))
                ((symbol-function 'selected-frame) (lambda () (nth 1 (assq sel ws))))
                ((symbol-function 'minibuffer-selected-window) (lambda () msw))
                ((symbol-function 'select-frame-set-input-focus) (lambda (f &rest _) (push f focused)))
                ((symbol-function 'select-window) (lambda (w &rest _) (push w chosen) (setq sel w))))
       ,@body)))

(defconst romacs-floater-tests--root
  '((w1 root nil b1) (w2 root nil b2) (mini root t mb))
  "The root frame's windows: two of text and the minibuffer's.")

;;;; The workspace window

(ert-deftest romacs-floater-workspace-window-is-the-selected-root-window ()
  (romacs-floater-tests--world romacs-floater-tests--root '((root nil t nil w2)) 'w1
    (should (eq (romacs-layer-workspace-window) 'w1))
    (should (eq (romacs-chrome-root-frame 'w1) 'root))
    (should (eq (romacs-chrome-root-frame) 'root))))

(ert-deftest romacs-floater-workspace-window-from-the-minibuffer ()
  (romacs-floater-tests--world romacs-floater-tests--root '((root nil t nil w1)) 'mini
    (setq msw 'w2)
    (should (eq (romacs-layer-workspace-window) 'w2))
    ;; With no window it was entered from: the root's selected one.
    (setq msw nil)
    (should (eq (romacs-layer-workspace-window) 'w1))))

(ert-deftest romacs-floater-workspace-window-from-an-anchored-child ()
  ;; A focused input in a child frame: the window it is anchored to.
  (romacs-floater-tests--world (cons '(cw child nil cb) romacs-floater-tests--root)
      '((root nil t nil w1) (child root t ((romacs-layer-anchor . w2)) cw)) 'cw
    (should (eq (romacs-chrome-root-frame 'cw) 'root))
    (should (eq (romacs-layer-workspace-window) 'w2))
    (should (eq (romacs-layer-workspace-window 'child) 'w2))
    ;; A minibuffer entered from that input.
    (setq sel 'mini msw 'cw)
    (should (eq (romacs-layer-workspace-window) 'w2))))

(ert-deftest romacs-floater-workspace-window-through-nested-children ()
  (romacs-floater-tests--world (append '((aw a nil ab) (bw b nil bb)) romacs-floater-tests--root)
      '((root nil t nil w1) (a root t ((romacs-layer-anchor . w2)) aw) (b a t ((romacs-layer-anchor . aw)) bw)) 'bw
    (should (eq (romacs-chrome-root-frame 'b) 'root))
    (should (eq (romacs-layer-workspace-window) 'w2))))

(ert-deftest romacs-floater-workspace-window-never-a-layer-s ()
  ;; No anchor, or a cycle of them: the root's own window.
  (romacs-floater-tests--world (append '((aw a nil ab) (bw b nil bb)) romacs-floater-tests--root)
      '((root nil t nil w1) (a root t ((romacs-layer-anchor . bw)) aw) (b root t ((romacs-layer-anchor . aw)) bw)) 'bw
    (should (eq (romacs-layer-workspace-window) 'w1))
    (setf (nth 3 (assq 'b fs)) nil)
    (should (eq (romacs-layer-workspace-window) 'w1))
    ;; The root's selected window the minibuffer's: its first.
    (setf (nth 4 (assq 'root fs)) 'mini)
    (cl-letf (((symbol-function 'frame-first-window) (lambda (&optional _) 'w2)))
      (should (eq (romacs-layer-workspace-window) 'w2)))))

;;;; Focus and hiding

(ert-deftest romacs-floater-focused-frame-is-the-logical-one ()
  (romacs-floater-tests--world (cons '(cw child nil cb) romacs-floater-tests--root)
      '((root nil t nil w1) (child root t nil cw)) 'w1
    (should (eq (romacs-floater-focused-frame) 'root))
    (let ((romacs-floater--logical-frame 'child))
      (should (eq (romacs-floater-focused-frame) 'child))
      (should (romacs-floater-should-return-focus-p nil 'child))
      (should-not (romacs-floater-should-return-focus-p nil 'root)))
    (let ((romacs-floater--logical-frame 'gone))
      (should (eq (romacs-floater-focused-frame) 'root)))
    (should (romacs-floater-should-return-focus-p t 'child))
    (should (romacs-floater-should-return-focus-p nil 'child 'child))))

(ert-deftest romacs-floater-shown-needs-every-ancestor-visible ()
  (romacs-floater-tests--world (cons '(cw child nil cb) romacs-floater-tests--root)
      '((root nil t nil w1) (child root t nil cw)) 'w1
    (should (romacs-floater-window-shown-p 'cw))
    (setf (nth 2 (assq 'root fs)) 'icon)
    (should-not (romacs-floater-frame-shown-p 'child))
    (should-not (romacs-floater-window-shown-p 'cw))
    (should-not (romacs-floater-window-shown-p 'gone))))

(ert-deftest romacs-floater-hide-frame-hands-focus-back ()
  ;; The focused input hides: its root is focused and its anchor selected,
  ;; once, after the hide functions ran.
  (romacs-floater-tests--world (cons '(cw child nil cb) romacs-floater-tests--root)
      '((root nil t nil w1) (child root t ((romacs-layer-anchor . w2)) cw)) 'cw
    (let* ((ran nil)
           (romacs-floater-hide-functions (list (lambda (frame buffer) (push (list frame buffer) ran)))))
      (should (romacs-floater-hide-frame 'child :anchor 'w2 :owner 'b2))
      (should-not (nth 2 (assq 'child fs)))
      (should (equal ran '((child cb))))
      (should (equal focused '(root)))
      (should (equal chosen '(w2)))
      ;; Hidden already: nothing more.
      (should-not (romacs-floater-hide-frame 'child))
      (should (equal ran '((child cb)))))))

(ert-deftest romacs-floater-hide-frame-leaves-focus-alone ()
  ;; A layer the user is not in hides with no focus change.
  (romacs-floater-tests--world (cons '(cw child nil cb) romacs-floater-tests--root)
      '((root nil t nil w1) (child root t nil cw)) 'w1
    (should (romacs-floater-hide-frame 'child :anchor 'w2))
    (should-not focused)
    (should-not chosen)))

(ert-deftest romacs-floater-hide-frame-honours-logical-focus ()
  ;; A menu command runs with the menu's window selected; the input it was
  ;; typed in is still where the user is.
  (romacs-floater-tests--world (append '((cw child nil cb) (mw menu nil mb)) romacs-floater-tests--root)
      '((root nil t nil w1) (child root t nil cw) (menu root t nil mw)) 'mw
    (let ((romacs-floater--logical-frame 'child))
      (romacs-floater-hide-frame 'child :anchor 'w2)
      (should (equal focused '(root)))
      (should (equal chosen '(w2))))
    ;; The menu hiding itself while its command runs: no focus moves.
    (setq focused nil chosen nil)
    (let ((romacs-floater--logical-frame 'child))
      (romacs-floater-hide-frame 'menu)
      (should-not focused))))

(ert-deftest romacs-floater-return-focus-never-selects-a-dead-or-hidden-frame ()
  (romacs-floater-tests--world (cons '(cw child nil cb) romacs-floater-tests--root)
      '((root nil t nil w1) (child root nil nil cw)) 'w1
    ;; The anchor is gone: the root only.
    (romacs-floater-return-focus 'child 'dead)
    (should (equal focused '(root)))
    (should-not chosen)
    ;; The anchor shows another buffer than its owner: the root only.
    (setq focused nil)
    (romacs-floater-return-focus 'child 'w2 'b1)
    (should (equal focused '(root)))
    (should-not chosen)
    ;; An anchor in a hidden frame is never selected.
    (setq focused nil)
    (romacs-floater-return-focus 'child 'cw)
    (should-not chosen)
    ;; The root hidden itself: nothing.
    (setq focused nil)
    (setf (nth 2 (assq 'root fs)) nil)
    (romacs-floater-return-focus 'child 'w2)
    (should-not focused)
    (should-not chosen)))

(ert-deftest romacs-floater-hide-finds-the-buffer-s-frame ()
  (romacs-floater-tests--world (cons '(cw child nil cb) romacs-floater-tests--root)
      '((root nil t nil w1) (child root t nil cw)) 'w1
    (with-temp-buffer
      (let ((romacs-layer--frames (make-hash-table :test 'eq)))
        (puthash (current-buffer) 'child romacs-layer--frames)
        (should (romacs-floater-hide (current-buffer)))
        (should-not (nth 2 (assq 'child fs)))
        (should-not (romacs-floater-hide (current-buffer)))))))

;;;; Hooks through romacs-popup

(ert-deftest romacs-floater-popup-show-and-hide-run-the-hooks ()
  (romacs-floater-tests--world (cons '(cw child nil nil) romacs-floater-tests--root)
      '((root nil t nil w1) (child root nil nil cw)) 'w1
    (with-temp-buffer
      (let* ((buffer (current-buffer))
             (romacs-layer--frames (make-hash-table :test 'eq))
             (params nil) (shown nil) (hidden nil) (romacs-layer-show-functions nil)
             (romacs-floater-show-functions (list (lambda (frame kind) (push (list frame kind) shown))))
             (romacs-floater-hide-functions (list (lambda (frame buffer) (push (list frame buffer) hidden)))))
        (setf (nth 3 (assq 'cw ws)) buffer)
        (puthash buffer 'child romacs-layer--frames)
        (cl-letf (((symbol-function 'romacs-layer--frame) (lambda (&rest _) 'child))
                  ((symbol-function 'romacs-layer--frame-of) (lambda (&rest _) 'child))
                  ((symbol-function 'modify-frame-parameters) (lambda (_f p) (setq params (append p params))))
                  ((symbol-function 'set-window-hscroll) #'ignore)
                  ((symbol-function 'romacs-layer--placement) (lambda (&rest _) '(10 20 200 40)))
                  ((symbol-function 'romacs-layer--clamp) (lambda (l tp w h &rest _) (list l tp w h)))
                  ((symbol-function 'set-frame-size) #'ignore)
                  ((symbol-function 'set-frame-position) #'ignore)
                  ((symbol-function 'set-window-start) #'ignore)
                  ((symbol-function 'make-frame-visible) (lambda (f) (setf (nth 2 (assq f fs)) t))))
          (should (eq (romacs-popup-show 'card buffer :anchor '(10 . 20) :columns 20 :lines 2) 'child))
          (should (equal shown '((child card))))
          (should (eq (alist-get 'romacs-layer-interaction params) 'passive))
          (should (eq (alist-get 'romacs-popup-kind params) 'card))
          (romacs-popup-hide buffer)
          (should (equal hidden (list (list 'child buffer))))
          (should-not (nth 2 (assq 'child fs))))))))

(ert-deftest romacs-floater-popup-show-runs-no-hook-when-not-shown ()
  ;; A `cursor' menu whose position is off its window shows nothing.
  (romacs-floater-tests--world (cons '(cw child nil nil) romacs-floater-tests--root)
      '((root nil t nil w1) (child root nil nil cw)) 'w1
    (with-temp-buffer
      (let* ((buffer (current-buffer)) (shown nil) (romacs-layer-show-functions nil)
             (romacs-layer--frames (make-hash-table :test 'eq))
             (romacs-floater-show-functions (list (lambda (&rest args) (push args shown)))))
        (puthash buffer 'child romacs-layer--frames)
        (cl-letf (((symbol-function 'romacs-layer--frame) (lambda (&rest _) 'child))
                  ((symbol-function 'modify-frame-parameters) #'ignore)
                  ((symbol-function 'set-window-hscroll) #'ignore)
                  ((symbol-function 'romacs-layer--placement) #'ignore))
          (should-not (romacs-popup-show 'cursor buffer :anchor '(w1 . 1) :columns 10 :lines 1))
          (should-not shown))))))

;;;; Introspection

(ert-deftest romacs-floater-info-and-layers-describe-a-floater ()
  (romacs-floater-tests--world (cons '(cw child nil cb) romacs-floater-tests--root)
      '((root nil t nil w1)
        (child root t ((romacs-popup-kind . input) (romacs-layer-interaction . focusable)
                       (romacs-layer-anchor . w2))
               cw)
        (plain root t nil cw))
      'w1
    (cl-letf (((symbol-function 'frame-position) (lambda (_) '(5 . 6)))
              ((symbol-function 'frame-text-cols) (lambda (_) 30))
              ((symbol-function 'frame-text-lines) (lambda (_) 2))
              ((symbol-function 'visible-frame-list) (lambda () '(root child plain)))
              ((symbol-function 'romacs--minibuffer-host) #'ignore))
      (let ((info (romacs-floater-info 'child)))
        (should (equal (plist-get info :buffer) 'cb))
        (should (eq (plist-get info :kind) 'input))
        (should (eq (plist-get info :interaction) 'focusable))
        (should (eq (plist-get info :anchor) 'w2))
        (should (eq (plist-get info :visible) t))
        (should-not (plist-get info :taking-keys))
        (should (equal (plist-get info :size) '(30 . 2))))
      (should-not (romacs-floater-info 'root))
      (should-not (romacs-floater-info 'gone))
      (let ((layers (romacs-layers)))
        (should (equal (mapcar (lambda (l) (plist-get l :frame)) layers) '(child plain)))
        (should (eq (plist-get (car layers) :interaction) 'focusable))
        (should (eq (plist-get (car layers) :anchor) 'w2))
        ;; Untagged: passive.
        (should (eq (plist-get (cadr layers) :interaction) 'passive))))))

;;;; Customization

(ert-deftest romacs-floater-kinds-are-the-popup-look ()
  (should (equal (alist-get 'card romacs-popup-look) '(:radius 8 :padding 12 :interaction passive)))
  (should (eq (plist-get (alist-get 'input romacs-floater-kinds) :interaction) 'focusable))
  (let ((romacs-floater-kinds (cons '(sheet :radius 4 :padding 6 :interaction transient) romacs-floater-kinds)))
    (should (equal (plist-get (alist-get 'sheet romacs-popup-look) :padding) 6))
    (should (equal (romacs-floater-interaction-parameters 'sheet)
                   (alist-get 'transient romacs-floater-interactions)))
    (let ((romacs-layer-glass t))
      (should (eq (alist-get 'child-frame-border-width (romacs-popup--parameters 'sheet 'romacs-popup)) 6))))
  ;; A menu taking keys is `transient' while it does.
  (with-temp-buffer
    (let ((romacs-floater--keys-buffer (current-buffer)))
      (should (eq (alist-get 'romacs-layer-interaction
                             (romacs-floater-interaction-parameters 'palette (current-buffer)))
                  'transient)))))

(ert-deftest romacs-floater-outside-display-is-customizable ()
  (let* ((home (selected-window)) (menu (split-window home))
         (other (generate-new-buffer " *other*")) (seen nil) (left 0)
         (leave (lambda () (setq left (1+ left)))))
    (unwind-protect
        (let ((action (romacs-floater--outside home menu leave)))
          ;; The menu's own buffer stays the menu's.
          (should-not (funcall action (window-buffer menu) nil))
          (let ((romacs-floater-outside-display-function
                 (lambda (buffer alist workspace leave-fn)
                   (setq seen (list buffer alist workspace)) (funcall leave-fn) 'mine)))
            (should (eq (funcall action other '((x . 1))) 'mine))
            (should (equal seen (list other '((x . 1)) home))))
          (should (= left 1))
          ;; The default: in the workspace window, the menu leaving.
          (let ((old (window-buffer home)))
            (should (eq (funcall action other nil) home))
            (should (eq (window-buffer home) other))
            (should (= left 2))
            (set-window-buffer home old)
            ;; A strongly dedicated workspace: to `display-buffer''s other actions.
            (set-window-dedicated-p home t)
            (unwind-protect
                (progn (should-not (funcall action other nil))
                       (should (eq (window-buffer home) old))
                       (should (= left 3)))
              (set-window-dedicated-p home nil))))
      (delete-window menu)
      (kill-buffer other))))

(provide 'romacs-floater-tests)
;;; romacs-floater-tests.el ends here

;;; romacs-browser-ime-tests.el --- The input method in a page, and the browser's switches  -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; What a browser buffer does with the display's composition steps, where
;; it puts the candidate window, and which Chromium switches its options
;; start the browser with.  No helper runs: the page's primitives are
;; stood in for.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'romacs-browser)
(require 'romacs-browser-mode)

(ert-deftest romacs-browser-ime-composes-in-the-page-only-while-keys-go-there ()
  (let ((romacs-browser-ime-in-page t))
    (should (romacs-browser-ime--wanted 'insert))
    (should (romacs-browser-ime--wanted 'passthrough))
    (should-not (romacs-browser-ime--wanted 'normal)))
  (let ((romacs-browser-ime-in-page nil))
    (should-not (romacs-browser-ime--wanted 'insert))))

(ert-deftest romacs-browser-ime-steps-become-the-pages-ime-calls ()
  (let (calls)
    (cl-letf (((symbol-function 'romacs-browser--live-p) (lambda () t))
              ((symbol-function 'romacs-browser--ime) (lambda (&rest args) (push args calls))))
      (with-temp-buffer
        (setq-local romacs-browser-page 7)
        (romacs-browser-ime-step 'preedit "にほん" 0 3)
        (romacs-browser-ime-step 'preedit "" nil nil)
        (romacs-browser-ime-step 'commit "日本" nil nil)))
    (should (equal (nreverse calls)
                   '((7 compose "にほん" 0 3) (7 cancel) (7 commit "日本"))))))

(ert-deftest romacs-browser-ime-an-ended-composition-forgets-its-anchor ()
  (let ((romacs-browser-ime--composing nil))
    (cl-letf (((symbol-function 'romacs-browser--live-p) (lambda () t))
              ((symbol-function 'romacs-browser--ime) #'ignore))
      (with-temp-buffer
        (setq-local romacs-browser-page 7)
        (romacs-browser-ime-step 'preedit "に" 1 1)
        (setq romacs-surface-ime-anchor '(1 2 3 4))
        (romacs-browser-ime-step 'preedit "" nil nil)
        (should-not romacs-surface-ime-anchor)
        (should-not romacs-browser-ime--composing)))))

(ert-deftest romacs-browser-ime-follows-the-key-state-and-finishes-on-leaving ()
  (let ((romacs-browser-ime-in-page t) (romacs-browser-ime--composing nil) calls)
    (cl-letf (((symbol-function 'romacs-browser--live-p) (lambda () t))
              ((symbol-function 'romacs-browser--ime) (lambda (&rest args) (push args calls))))
      (with-temp-buffer
        (setq-local romacs-browser-page 7)
        (setq-local romacs-browser-key-state 'normal)
        (romacs-browser--set-key-state 'insert)
        (should (eq romacs-surface-ime-function #'romacs-browser-ime-step))
        (romacs-browser-ime-step 'preedit "に" 1 1)
        (setq romacs-surface-ime-anchor '(1 2 3 4))
        (romacs-browser--set-key-state 'normal)
        (should-not romacs-surface-ime-function)
        (should-not romacs-surface-ime-anchor)
        (should-not romacs-browser-ime--composing)
        ;; Nothing composes: leaving again tells the page nothing.
        (romacs-browser--set-key-state 'insert)
        (romacs-browser--set-key-state 'normal)))
    (should (equal (nreverse calls) '((7 compose "に" 1 1) (7 finish))))))

(ert-deftest romacs-browser-ime-finishes-once-when-the-selection-leaves-the-buffer ()
  (let ((romacs-browser-ime--composing nil) calls)
    (cl-letf (((symbol-function 'romacs-browser--live-p) (lambda () t))
              ((symbol-function 'romacs-browser--ime) (lambda (&rest args) (push args calls))))
      (let ((page-buffer (generate-new-buffer " *ime-page*")))
        (unwind-protect
            (progn
              (with-current-buffer page-buffer
                (setq-local romacs-browser-page 7)
                (romacs-browser-ime-step 'preedit "にほん" 3 3))
              ;; The selected window shows another buffer.
              (romacs-browser-ime--follow-selection)
              (romacs-browser-ime--follow-selection)
              (should-not romacs-browser-ime--composing))
          (kill-buffer page-buffer))))
    (should (equal (nreverse calls) '((7 compose "にほん" 3 3) (7 finish))))))

(ert-deftest romacs-browser-ime-keeps-text-committed-after-the-page-is-gone ()
  (let ((kill-ring nil) (romacs-browser-ime--composing nil) calls)
    (cl-letf (((symbol-function 'romacs-browser--live-p) (lambda () nil))
              ((symbol-function 'romacs-browser--ime) (lambda (&rest args) (push args calls))))
      (with-temp-buffer
        (setq-local romacs-browser-page 7)
        (romacs-browser-ime-step 'preedit "にほん" 3 3)
        (romacs-browser-ime-step 'commit "日本" nil nil)))
    (should-not calls)
    (should (equal kill-ring '("日本")))))

(ert-deftest romacs-browser-ime-unrouted-steps-keep-only-committed-text ()
  (let ((kill-ring nil))
    (romacs--surface-ime-dispatch '(romacs-surface-ime preedit "に" 1 1 nil))
    (romacs--surface-ime-dispatch '(romacs-surface-ime commit "" nil nil nil))
    (should-not kill-ring)
    (romacs--surface-ime-dispatch '(romacs-surface-ime commit "日本" nil nil nil))
    (should (equal kill-ring '("日本")))))

(ert-deftest romacs-browser-ime-routed-steps-reach-their-buffer ()
  (let (seen)
    (with-temp-buffer
      (setq-local romacs-surface-ime-function (lambda (&rest args) (push (cons (current-buffer) args) seen)))
      (let ((buffer (current-buffer)))
        (with-temp-buffer
          (romacs--surface-ime-dispatch `(romacs-surface-ime commit "日本" nil nil ,buffer)))
        (should (equal seen `((,buffer commit "日本" nil nil))))))))

(ert-deftest romacs-browser-ime-anchor-is-the-bounds-from-the-windows-body ()
  (let ((window (selected-window)))
    (pcase-let ((`(,left ,top . ,_) (window-body-pixel-edges window)))
      (should (equal (romacs-browser-ime--anchor '(:x 10 :y 20 :width 2 :height 18) window)
                     (list (+ left 10) (+ top 20) 2 18))))
    (should-not (romacs-browser-ime--anchor '(:x nil) window))
    (should-not (romacs-browser-ime--anchor '(:x 1 :y 1 :width 1 :height 1) nil))))

(ert-deftest romacs-browser-switches-follow-the-locale-and-sandbox-options ()
  (cl-letf (((symbol-function 'romacs--input-source) (lambda (&rest _) "ja-JP")))
    (let ((romacs-browser-locale nil) (romacs-browser-sandbox t))
      (should (equal (romacs-browser--switches) '("--lang=ja-JP"))))
    (let ((romacs-browser-locale "fr-FR") (romacs-browser-sandbox nil))
      (should (equal (romacs-browser--switches) '("--lang=fr-FR" "--no-sandbox")))))
  (cl-letf (((symbol-function 'romacs--input-source) (lambda (&rest _) nil)))
    (let ((romacs-browser-locale nil) (romacs-browser-sandbox t))
      (should-not (romacs-browser--switches)))))

(provide 'romacs-browser-ime-tests)
;;; romacs-browser-ime-tests.el ends here

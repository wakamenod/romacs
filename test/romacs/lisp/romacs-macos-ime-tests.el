;;; romacs-macos-ime-tests.el --- emacs-plus's macOS input-source functions  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; What romacs-macos-ime.el decides: which source each function selects,
;; when the input method counts as active, and what the sticky pair
;; remembers.  The display's requests are recorded, not sent; without a
;; display, as in batch, the real requests answer nil.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'romacs-macos-ime)

(defmacro romacs-macos-ime-tests--with-display (answers &rest body)
  "Run BODY with `romacs--input-source' answering from ANSWERS.
ANSWERS is an alist from a request's symbol to its answer; each request
is recorded, (REQUEST ARG), in `requests', which BODY sees."
  (declare (indent 1) (debug t))
  `(let ((requests nil)
         (mac-default-input-source nil)
         (mac-default-input-ascii nil))
     (cl-letf (((symbol-function 'romacs--input-source)
                (lambda (request &optional arg)
                  (push (list request arg) requests)
                  (cdr (assq request ,answers)))))
       ,@body)))

(ert-deftest romacs-macos-ime-target-follows-the-variables-then-macos ()
  (should (equal (romacs-macos-ime--target t "com.example.IM") '(select "com.example.IM")))
  (should (equal (romacs-macos-ime--target nil "com.apple.keylayout.US") '(select "com.apple.keylayout.US")))
  (should (equal (romacs-macos-ime--target nil nil) '(select-ascii-capable)))
  (should (equal (romacs-macos-ime--target nil 'not-a-string) '(select-ascii-capable)))
  (should (equal (romacs-macos-ime--target t nil) '(select-language "ja"))))

(ert-deftest romacs-macos-ime-toggle-selects-the-default-source-by-id ()
  (romacs-macos-ime-tests--with-display '((select . t))
    (setq mac-default-input-source "com.example.IM")
    (should (eq (mac-toggle-input-source t) t))
    (should (equal requests '((select "com.example.IM"))))))

(ert-deftest romacs-macos-ime-deactivating-selects-the-ascii-keyboard ()
  (romacs-macos-ime-tests--with-display '((select-ascii-capable . t))
    (should-not (mac-toggle-input-source nil))
    (should (equal requests '((select-ascii-capable nil))))))

(ert-deftest romacs-macos-ime-activating-asks-for-a-japanese-users-source-at-once ()
  "Without `mac-default-input-source', activating is one request: the
display selects the preferred language's source when it is Japanese."
  (romacs-macos-ime-tests--with-display '((select-language . t))
    (should (eq (mac-toggle-input-source t) t))
    (should (equal requests '((select-language "ja"))))))

(ert-deftest romacs-macos-ime-locale-source-asks-for-the-preferred-language ()
  (romacs-macos-ime-tests--with-display '((language . "ja-JP") (for-language . "com.example.JA"))
    (should (equal (mac-get-locale-input-source) "com.example.JA")))
  (romacs-macos-ime-tests--with-display nil
    (should-not (mac-get-locale-input-source))
    (should (equal requests '((language nil))))))

(ert-deftest romacs-macos-ime-active-is-any-source-but-an-ascii-layout ()
  (dolist (case '(("com.apple.keylayout.ABC" . nil) ("com.apple.keylayout.US" . nil)
                  ("com.apple.inputmethod.Kotoeri.RomajiTyping.Roman" . nil)
                  ("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese" . t)
                  ("com.apple.keylayout.ABC-QWERTZ" . t)
                  (nil . nil)))
    (romacs-macos-ime-tests--with-display `((current . ,(car case)))
      (should (eq (and (mac-ime-active-p) t) (cdr case)))))
  (romacs-macos-ime-tests--with-display '((current . "com.example.Dvorak"))
    (setq mac-default-input-ascii "com.example.Dvorak")
    (should-not (mac-ime-active-p))))

(ert-deftest romacs-macos-ime-sticky-pair-restores-what-it-found ()
  (let ((mac-ime--before-action nil) (activated 0) (deactivated 0))
    (cl-letf (((symbol-function 'mac-ime-activate) (lambda () (cl-incf activated)))
              ((symbol-function 'mac-ime-deactivate) (lambda () (cl-incf deactivated)))
              ((symbol-function 'mac-ime-active-p) (lambda () t)))
      (mac-ime-deactivate-sticky)
      (mac-ime-activate-sticky))
    (should (equal (list activated deactivated) '(1 1)))
    (cl-letf (((symbol-function 'mac-ime-activate) (lambda () (cl-incf activated)))
              ((symbol-function 'mac-ime-deactivate) (lambda () (cl-incf deactivated)))
              ((symbol-function 'mac-ime-active-p) (lambda () nil)))
      (mac-ime-deactivate-sticky)
      (mac-ime-activate-sticky))
    (should (equal (list activated deactivated) '(1 1)))))

(ert-deftest romacs-macos-ime-activate-runs-the-input-method-hooks ()
  (romacs-macos-ime-tests--with-display nil
    (let ((ran nil))
      (with-temp-buffer
        (let ((input-method-activate-hook (list (lambda () (push 'on ran))))
              (input-method-deactivate-hook (list (lambda () (push 'off ran)))))
          (mac-ime-activate)
          (should (local-variable-p 'input-method-function))
          (mac-ime-deactivate)
          (should-not (local-variable-p 'input-method-function))))
      (should (equal ran '(off on))))))

(ert-deftest romacs-macos-ime-registered-checks-the-enabled-sources ()
  (romacs-macos-ime-tests--with-display '((list "com.apple.keylayout.ABC" "com.example.IM"))
    (should (eq (mac-input-source-registerd-p "com.example.IM") t))
    (should-not (mac-input-source-registerd-p "com.example.Other"))
    (setq mac-default-input-source "com.apple.keylayout.ABC")
    (should (eq (mac-input-source-registerd-p) t))))

(ert-deftest romacs-macos-ime-parameters-give-titles-and-take-new-ones ()
  (let ((mac-input-method-parameters (copy-tree mac-input-method-parameters)))
    (should (equal (mac-get-input-method-title "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese") "あ"))
    (should (equal (mac-get-input-method-title "com.justsystems.inputmethod.atok23.Japanese.HalfWidthEiji") "半英"))
    (mac-set-input-method-parameter "com.example.IM" 'title "E")
    (mac-set-input-method-parameter "com.example.IM" 'cursor-color "red")
    (mac-set-input-method-parameter "com.example.IM" 'title "F")
    (should (equal (mac-get-input-method-parameter "com.example.IM" 'title) '(title . "F")))
    (should (equal (mac-get-cursor-color "com.example.IM") "red"))))

(ert-deftest romacs-macos-ime-does-nothing-without-a-display ()
  "Batch has no display: every request answers nil and nothing signals."
  (skip-unless noninteractive)
  (should-not (mac-get-current-input-source))
  (should-not (mac-input-source-is-ascii-capable))
  (should-not (mac-get-input-source-list))
  (should-not (mac-get-locale-input-source))
  (should-not (mac-ime-active-p))
  (with-temp-buffer
    (mac-ime-deactivate)
    (mac-ime-activate)
    (mac-ime-deactivate-sticky)
    (mac-ime-activate-sticky)
    (mac-ime-toggle)))

(ert-deftest romacs-macos-ime-request-names-are-checked ()
  (should-error (romacs--input-source 'no-such-request))
  (should-error (romacs--input-source 'select))
  (should-error (romacs--input-source 'select-language))
  (should-error (romacs--input-source 'select 'not-a-string) :type 'wrong-type-argument)
  (should-error (romacs--input-source "current") :type 'wrong-type-argument))

(ert-deftest romacs-macos-ime-a-request-without-an-argument-ignores-one ()
  "Batch has no display: the request answers nil, whatever ARG is."
  (skip-unless noninteractive)
  (should-not (romacs--input-source 'current t))
  (should-not (romacs--input-source 'list 'anything))
  (should-not (romacs--input-source 'select-ascii-capable 7)))

(provide 'romacs-macos-ime-tests)
;;; romacs-macos-ime-tests.el ends here

;;; romacs-macos-tests.el --- GNU NS's modifier variables  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; What romacs-macos.el makes of GNU NS's modifier variables.  The
;; policy is pure Lisp; the display, which only macOS has, is not needed.

;;; Code:

(require 'ert)
(require 'romacs-macos)

(defmacro romacs-macos-tests--with-defaults (&rest body)
  "Run BODY with every modifier variable at GNU's default."
  (declare (indent 0) (debug t))
  `(let ((ns-command-modifier 'super) (ns-right-command-modifier 'left)
         (ns-alternate-modifier 'meta) (ns-right-alternate-modifier 'left)
         (ns-control-modifier 'control) (ns-right-control-modifier 'left)
         (mac-command-key-is-meta nil) (mac-option-key-is-meta nil))
     ,@body))

(ert-deftest romacs-macos-family-resolves-left-and-the-legacy-flag ()
  (should (equal (romacs-macos--family 'super 'left nil) '(super super)))
  (should (equal (romacs-macos--family 'meta 'none nil) '(meta none)))
  (should (equal (romacs-macos--family 'super 'hyper t) '(meta meta)))
  (let ((plist '(:ordinary none :function meta :mouse super)))
    (should (equal (romacs-macos--family plist 'left nil) (list plist plist)))))

(ert-deftest romacs-macos-policy-follows-gnu-defaults-and-the-variables ()
  (romacs-macos-tests--with-defaults
    (should (equal (romacs-macos-modifier-policy)
                   '(super super meta meta control control)))
    (let ((ns-command-modifier 'meta) (ns-alternate-modifier 'super)
          (ns-right-alternate-modifier 'none))
      (should (equal (romacs-macos-modifier-policy)
                     '(meta meta super none control control))))
    (let ((mac-option-key-is-meta t) (ns-alternate-modifier 'none))
      (should (equal (seq-take (seq-drop (romacs-macos-modifier-policy) 2) 2)
                     '(meta meta))))))

(ert-deftest romacs-macos-policy-reads-a-changing-variable-through-its-alias ()
  "A watcher sees the new value before the variable holds it, under
whichever name was set."
  (romacs-macos-tests--with-defaults
    (should (equal (romacs-macos-modifier-policy 'mac-command-modifier 'meta)
                   '(meta meta meta meta control control)))
    (should (equal (romacs-macos-modifier-policy 'mac-right-option-modifier 'none)
                   '(super super meta none control control)))
    (should (equal (romacs-macos-modifier-policy 'ns-option-modifier 'hyper)
                   '(super super hyper hyper control control)))))

(ert-deftest romacs-macos-policy-passes-a-plist-for-each-kind ()
  (romacs-macos-tests--with-defaults
    (let* ((plist '(:ordinary none :function meta))
           (ns-alternate-modifier plist))
      (should (equal (seq-take (seq-drop (romacs-macos-modifier-policy) 2) 2)
                     (list plist plist))))))

(ert-deftest romacs-macos-policy-reaches-no-display-in-batch ()
  (romacs-macos-tests--with-defaults
    (should-not (romacs-macos-send-modifier-policy))
    (should-not (romacs--set-modifier-policy 'M 'S 'no-such 7 '(:mouse s) nil))))

(provide 'romacs-macos-tests)
;;; romacs-macos-tests.el ends here

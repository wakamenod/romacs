;;; romacs-gui-confirm-tests.el --- A confirmation's answer keys -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;; lisp/session/romacs-startup.el's `romacs-gui-confirm', in batch, which
;; does not load that file on its own.

(require 'ert)
(require 'cl-lib)
(require 'romacs-popup)
(load (expand-file-name "../../../lisp/session/romacs-startup.el"
                        (file-name-directory (or load-file-name buffer-file-name)))
      nil t)

(ert-deftest romacs-gui-confirm-dismisses-a-menu-taking-keys ()
  ;; A menu's map over every key would take `y' and `n': it goes first,
  ;; and they answer.
  (let ((menu (generate-new-buffer " *menu*"))
        (romacs-floater--keys-buffer nil) (romacs-floater--keys-exit nil)
        (overriding-terminal-local-map nil) (pre-command-hook nil)
        (romacs-gui-pending nil) (hidden nil))
    (unwind-protect
        (with-temp-buffer
          (cl-letf (((symbol-function 'romacs-popup-hide) (lambda (buffer) (push buffer hidden))))
            (romacs-popup-take-keys menu)
            (romacs-gui-confirm 'quit)
            (should (equal hidden (list menu)))
            (should-not romacs-floater--keys-buffer)
            (should-not (memq romacs-floater--keys-map overriding-terminal-local-map))
            (should (eq (lookup-key (current-local-map) "y") 'romacs-gui-answer-yes))
            (romacs-gui-answer-no)))
      (kill-buffer menu))))

(provide 'romacs-gui-confirm-tests)
;;; romacs-gui-confirm-tests.el ends here

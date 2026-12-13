;;; romacs-test-cef.el --- Stand-in CEF runtimes for the browser's tests -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; The browser stages the runtime it finds and starts its helper there,
;; so the tests' stand-in helper (`romacs-browser-resources/stub-helper.py')
;; needs a directory that looks like a runtime to this system: `libcef.so'
;; beside `icudtl.dat' on Linux, CEF's framework on macOS.  The stand-in
;; reads its marks (`STUB-ABI', `STUB-LOG', ...) from where the stage puts
;; the runtime's files.

;;; Code:

(defconst romacs-test-cef-framework "Chromium Embedded Framework.framework"
  "The directory CEF's macOS runtime is.")

(defun romacs-test-cef-home (dir)
  "Where the runtime made in DIR keeps its files: the framework on macOS."
  (if (eq system-type 'darwin) (expand-file-name romacs-test-cef-framework dir) dir))

(defun romacs-test-cef-runtime (dir &rest marks)
  "Make DIR a stand-in CEF runtime for this system, MARKS empty files in it.
Each mark is written beside the runtime's data, where the stand-in helper
looks for it once staged.  Return DIR."
  (let ((home (romacs-test-cef-home dir)))
    (make-directory (if (eq system-type 'darwin) (expand-file-name "Resources" home) home) t)
    (dolist (file (append (if (eq system-type 'darwin) '("Resources/icudtl.dat") '("libcef.so" "icudtl.dat"))
                          marks))
      (write-region "" nil (expand-file-name file home) nil 'silent)))
  dir)

(provide 'romacs-test-cef)
;;; romacs-test-cef.el ends here

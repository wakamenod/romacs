;;; romacs-remote-tests.el --- ERT tests for native `romacs-remote' -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'romacs-remote)
(require 'romacs-remote-ui)
(require 'tramp)

(ert-deftest romacs-remote-test-path-syntax-and-tramp-compat ()
  "Remote path parsing, `file-remote-p', `file-local-name', and TRAMP shim."
  (should (equal (file-remote-p "/ssh:thanos@theodora#2222:/etc/hosts")
                 "/ssh:thanos@theodora#2222:"))
  (should (equal (file-remote-p "/ssh:thanos@theodora#2222:/etc/hosts" 'method) "ssh"))
  (should (equal (file-remote-p "/ssh:thanos@theodora#2222:/etc/hosts" 'user) "thanos"))
  (should (equal (file-remote-p "/ssh:thanos@theodora#2222:/etc/hosts" 'host) "theodora"))
  (should (equal (file-remote-p "/ssh:thanos@theodora#2222:/etc/hosts" 'localname) "/etc/hosts"))
  (should (equal (file-remote-p "/tailscale:racknerd:/var/log" 'method) "tailscale"))
  (should (equal (file-local-name "/tailscale:racknerd:/var/log") "/var/log"))
  (should-not (file-remote-p "/etc/hosts"))
  (should-not (file-remote-p "/:/ssh:quoted:/tmp"))
  (let ((vec (tramp-dissect-file-name "/ssh:alice@box#2200:/srv/app")))
    (should (tramp-file-name-p vec))
    (should (equal (tramp-file-name-method vec) "ssh"))
    (should (equal (tramp-file-name-user vec) "alice"))
    (should (equal (tramp-file-name-host vec) "box"))
    (should (equal (tramp-file-name-port vec) "2200"))
    (should (equal (tramp-file-name-localname vec) "/srv/app"))
    (should (equal (tramp-make-tramp-file-name vec) "/ssh:alice@box#2200:/srv/app"))))

(ert-deftest romacs-remote-test-mock-file-io-dir-and-vc ()
  "End-to-end file I/O, directory listing, Dired, and VC probe over `/mock:'."
  (let* ((tmp (make-temp-file "romacs-remote-ert-" t))
         (rdir (concat "/mock:local:" tmp "/"))
         (rfile (concat rdir "notes.txt")))
    (unwind-protect
        (progn
          (make-directory (concat rdir ".git") t)
          (with-temp-buffer
            (insert "line one\nline two\n")
            (write-region (point-min) (point-max) rfile nil 'silent))
          (should (file-exists-p rfile))
          (should (file-regular-p rfile))
          (should (file-directory-p rdir))
          (should (file-readable-p rfile))
          (should (file-writable-p rfile))
          (with-temp-buffer
            (insert-file-contents rfile t)
            (should (equal (buffer-string) "line one\nline two\n"))
            (should (equal buffer-file-name rfile))
            (should (verify-visited-file-modtime (current-buffer))))
          (let ((entries (directory-files-and-attributes rdir)))
            (should (assoc "notes.txt" entries)))
          (with-temp-buffer
            (insert-directory rdir "-al" nil t)
            (should (string-match-p "notes\\.txt" (buffer-string))))
          ;; Copy, rename, symlink, delete
          (let ((copy-path (concat rdir "copy.txt"))
                (moved-path (concat rdir "moved.txt"))
                (link-path (concat rdir "link.txt")))
            (copy-file rfile copy-path t)
            (should (file-exists-p copy-path))
            (rename-file copy-path moved-path t)
            (should-not (file-exists-p copy-path))
            (should (file-exists-p moved-path))
            (make-symbolic-link "moved.txt" link-path t)
            (should (equal (file-symlink-p link-path) "moved.txt"))
            (delete-file link-path)
            (delete-file moved-path)
            (should-not (file-exists-p moved-path)))
          ;; Compound open-probe detects Git root in 1 RTT
          (let ((probe (romacs--remote-open-probe rfile t)))
            (should (eq (plist-get probe :vc-kind) 'Git))
            (should (plist-get probe :readable))))
      (ignore-errors (delete-directory tmp t)))))

;; Copy and rename refusals

(defun romacs-remote-test--contents (file)
  "FILE's text."
  (with-temp-buffer (insert-file-contents file) (buffer-string)))

(defun romacs-remote-test--write (file text)
  "Make FILE hold TEXT."
  (with-temp-buffer (insert text) (write-region nil nil file nil 'silent)))

(ert-deftest romacs-remote-test-copy-rename-refuse-existing-target ()
  "Remote `copy-file' and `rename-file' never replace an existing target
unasked: OK-IF-ALREADY-EXISTS nil refuses, and an integer refuses
when the question is declined, as GNU's do."
  (let* ((tmp (make-temp-file "romacs-remote-ert-" t))
         (rdir (concat "/mock:local:" tmp "/"))
         (local (expand-file-name "local.txt" tmp))
         (source (concat rdir "source.txt"))
         (target (concat rdir "target.txt"))
         (local-target (expand-file-name "local-target.txt" tmp)))
    (unwind-protect
        (progn
          (romacs-remote-test--write local "new")
          (romacs-remote-test--write source "new")
          (romacs-remote-test--write target "old")
          (romacs-remote-test--write local-target "old")
          (dolist (ok '(nil 1))
            (cl-letf (((symbol-function 'yes-or-no-p) #'ignore))
              (should-error (copy-file local target ok) :type 'file-already-exists)
              (should-error (copy-file source target ok) :type 'file-already-exists)
              (should-error (copy-file source local-target ok) :type 'file-already-exists)
              (should-error (rename-file source target ok) :type 'file-already-exists)))
          (should (equal (romacs-remote-test--contents target) "old"))
          (should (equal (romacs-remote-test--contents local-target) "old"))
          (should (file-exists-p source))
          (copy-file local target t)
          (should (equal (romacs-remote-test--contents target) "new")))
      (ignore-errors (delete-directory tmp t)))))

(ert-deftest romacs-remote-test-destination-appears-during-read ()
  "A late local destination survives both copy and cross-host rename."
  (let* ((tmp (make-temp-file "romacs-remote-ert-" t))
         (source (concat "/mock:local:" tmp "/source"))
         (target (expand-file-name "target" tmp))
         (read-file (symbol-function 'romacs--remote-read-file)))
    (unwind-protect
        (progn
          (romacs-remote-test--write source "source")
          (dolist (op '(copy-file rename-file))
            (cl-letf (((symbol-function 'romacs--remote-read-file)
                       (lambda (file)
                         (romacs-remote-test--write target "late")
                         (funcall read-file file))))
              (should-error (funcall op source target) :type 'file-already-exists))
            (should (equal (romacs-remote-test--contents target) "late"))
            (should (file-exists-p source))
            (delete-file target)))
      (delete-directory tmp t))))

(ert-deftest romacs-remote-test-new-and-dangling-destinations ()
  "Copy to a new name, but leave a dangling link alone."
  (let* ((tmp (make-temp-file "romacs-remote-ert-" t))
         (remote (concat "/mock:local:" tmp "/"))
         (source (expand-file-name "source" tmp))
         (link (expand-file-name "link" tmp))
         (missing (expand-file-name "missing" tmp)))
    (unwind-protect
        (progn
          (romacs-remote-test--write source "source")
          (copy-file source (concat remote "copy"))
          (rename-file (concat remote "copy") (concat remote "renamed"))
          (make-symbolic-link missing link)
          (should-error (copy-file (concat remote "renamed") link)
                        :type 'file-already-exists)
          (should-not (file-exists-p missing))
          (should (equal (file-symlink-p link) missing)))
      (delete-directory tmp t))))

(ert-deftest romacs-remote-test-visited-link-tracks-target ()
  "A visiting save through a link must notice later edits to its target."
  (let* ((tmp (make-temp-file "romacs-remote-ert-" t))
         (real (expand-file-name "real" tmp))
         (link (expand-file-name "link" tmp))
         (remote (concat "/mock:local:" link)))
    (unwind-protect
        (with-temp-buffer
          (romacs-remote-test--write real "one")
          (make-symbolic-link real link)
          (insert "two")
          (write-region nil nil remote nil t)
          (should (file-symlink-p link))
          (should (verify-visited-file-modtime (current-buffer)))
          (set-file-times real (seconds-to-time 1000000000))
          (should-not (verify-visited-file-modtime (current-buffer)))
          (set-visited-file-modtime)
          (should (verify-visited-file-modtime (current-buffer))))
      (delete-directory tmp t))))

(ert-deftest romacs-remote-test-copy-directory-target ()
  "Remote `copy-directory' copies to NEWNAME itself, nests only under a
directory name, and COPY-CONTENTS puts the children straight in, as GNU."
  (let* ((tmp (make-temp-file "romacs-remote-ert-" t))
         (rdir (concat "/mock:local:" tmp "/"))
         (src (concat rdir "a")))
    (unwind-protect
        (progn
          (make-directory (concat src "/sub") t)
          (romacs-remote-test--write (concat src "/sub/f.txt") "f")
          (copy-directory src (concat rdir "b"))
          (should (file-exists-p (concat rdir "b/sub/f.txt")))
          (should-not (file-exists-p (concat rdir "b/a")))
          (copy-directory src (concat rdir "b/"))
          (should (file-exists-p (concat rdir "b/a/sub/f.txt")))
          (make-directory (concat rdir "c"))
          (copy-directory src (concat rdir "c/") nil nil t)
          (should (file-exists-p (concat rdir "c/sub/f.txt")))
          (should-not (file-exists-p (concat rdir "c/a"))))
      (ignore-errors (delete-directory tmp t)))))

(ert-deftest romacs-remote-test-file-in-directory-p-self ()
  "A remote directory counts as inside itself, as in GNU."
  (let* ((tmp (make-temp-file "romacs-remote-ert-" t))
         (rdir (concat "/mock:local:" tmp)))
    (unwind-protect
        (progn
          (make-directory (concat rdir "/sub"))
          (should (file-in-directory-p rdir rdir))
          (should (file-in-directory-p (concat rdir "/") rdir))
          (should (file-in-directory-p (concat rdir "/sub") rdir))
          (should-not (file-in-directory-p (concat rdir "x") rdir)))
      (ignore-errors (delete-directory tmp t)))))

(ert-deftest romacs-remote-test-mock-process-file-and-async-process ()
  "Synchronous `process-file' and multiplexed async `make-process' over `/mock:'."
  (let* ((tmp (make-temp-file "romacs-remote-proc-" t))
         (default-directory (concat "/mock:local:" tmp "/")))
    (unwind-protect
        (progn
          (with-temp-buffer
            (should (eql 0 (process-file "echo" nil t nil "hello-sync")))
            (should (equal (buffer-string) "hello-sync\n")))
          (let* ((collected "")
                 (done nil)
                 (proc (make-process
                        :name "mock-async"
                        :command '("cat")
                        :connection-type 'pipe
                        :file-handler t
                        :filter (lambda (_p chunk) (setq collected (concat collected chunk)))
                        :sentinel (lambda (p _ev)
                                    (when (memq (process-status p) '(exit signal))
                                      (setq done (process-exit-status p)))))))
            (process-send-string proc "streamed-over-mux\n")
            (process-send-eof proc)
            (let ((deadline (+ (float-time) 3.0)))
              (while (and (null done) (< (float-time) deadline))
                (accept-process-output proc 0.05)))
            (should (equal collected "streamed-over-mux\n"))
            (should (eql done 0))))
      (ignore-errors (delete-directory tmp t)))))

(ert-deftest romacs-remote-test-shell-command-output-targets ()
  "Remote `shell-command' follows GNU's output rules: a non-buffer
OUTPUT-BUFFER inserts at point (so `shell-command-to-string' works),
nil fills *Shell Command Output*, and a trailing `&' starts a process."
  (let* ((tmp (make-temp-file "romacs-remote-proc-" t))
         (default-directory (concat "/mock:local:" tmp "/")))
    (unwind-protect
        (progn
          (should (equal (shell-command-to-string "echo x") "x\n"))
          (with-temp-buffer
            (insert "ab")
            (goto-char 2)
            (should (eql 0 (shell-command "echo y" '(4))))
            (should (equal (buffer-string) "ay\nb"))
            (should (eql (point) 2))
            (should (eql (mark t) 4)))
          (should (eql 0 (shell-command "echo z")))
          (should (equal (with-current-buffer "*Shell Command Output*" (buffer-string)) "z\n"))
          (let ((proc (cl-letf (((symbol-function 'romacs-remote--process-file)
                                 (lambda (&rest _) (error "Synchronous run"))))
                        (shell-command "echo w &")))
                (deadline (+ (float-time) 3.0)))
            (should (processp proc))
            (while (and (process-live-p proc) (< (float-time) deadline))
              (accept-process-output proc 0.05))
            (should (string-match-p "\\`w\r?\n" (with-current-buffer "*Async Shell Command*"
                                                 (buffer-string))))))
      (ignore-errors (delete-directory tmp t)))))

(ert-deftest romacs-remote-test-dashboard-renders ()
  "Interactive `romacs-remote' dashboard renders without error."
  (save-window-excursion
    (romacs-remote)
    (with-current-buffer "*romacs-remote*"
      (should (derived-mode-p 'romacs-remote-mode))
      (should (string-match-p "Active Connections" (buffer-string))))
    (kill-buffer "*romacs-remote*")))

(ert-deftest romacs-remote-test-q-batch-loads-at-first-remote-name ()
  "`emacs -Q --batch' knows remote file names, as GNU's TRAMP autoloads do.
Local names leave `romacs-remote' unloaded; the first remote one loads it,
and the regexp registered beforehand is the library's own."
  (let ((form "(prin1 (list (file-remote-p \"/tmp\") (expand-file-name \"x\" \"/tmp\")
                            (featurep 'romacs-remote) (file-remote-p \"/ssh:example:/tmp\")
                            (featurep 'romacs-remote)
                            (equal (car (rassq 'romacs-remote-file-name-handler file-name-handler-alist))
                                   romacs-remote-file-name-regexp)))"))
    (with-temp-buffer
      (should (zerop (call-process (expand-file-name invocation-name invocation-directory) nil '(t nil) nil
                                   "-Q" "--batch" "--eval" form)))
      (should (equal (car (read-from-string (buffer-string)))
                     '(nil "/tmp/x" nil "/ssh:example:" t t))))))

(provide 'romacs-remote-tests)
;;; romacs-remote-tests.el ends here

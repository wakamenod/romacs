;;; romacs-browser-log-tests.el --- Tests for browser diagnostic logging  -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; Verifies `$XDG_STATE_HOME/romacs/browser.log' diagnostic logging across
;; Lisp page error/death events, 4 KiB line bounds, 0600 permissions, log
;; rotation, stub and real-CEF helper launch/stderr/exit capture, and
;; `M-x romacs-browser-log'.  Every test isolates `ROMACS_BROWSER_LOG' and
;; `XDG_STATE_HOME' inside its own temporary directory so external logs are
;; never touched or deleted.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'romacs-test-cef (expand-file-name "romacs-test-cef" (file-name-directory (or load-file-name buffer-file-name))))
(require 'romacs-browser-mode)

(defconst romacs-browser-log-tests--stub
  (expand-file-name "romacs-browser-resources/stub-helper.py"
                    (file-name-directory (or load-file-name buffer-file-name)))
  "Stand-in browser helper script requiring no CEF.")

(defun romacs-browser-log-tests--cef-helper ()
  "Return the real `romacs-browser' helper path if present, else nil."
  (let* ((named (getenv "ROMACS_BROWSER_TEST_HELPER"))
         (helper (if (member named '(nil ""))
                     (expand-file-name "romacs-browser" invocation-directory)
                   named)))
    (and (file-regular-p helper) (file-executable-p helper) helper)))

(defun romacs-browser-log-tests--read-file (path)
  "Return contents of PATH as a string, or empty string if missing."
  (if (file-exists-p path)
      (with-temp-buffer
        (insert-file-contents path)
        (buffer-string))
    ""))

(defun romacs-browser-log-tests--scrub-env (env)
  "Return ENV without `ROMACS_BROWSER_LOG' or `XDG_STATE_HOME' entries."
  (cl-remove-if (lambda (entry)
                  (or (string-prefix-p "ROMACS_BROWSER_LOG=" entry)
                      (string-prefix-p "XDG_STATE_HOME=" entry)))
                env))

(defmacro romacs-browser-log-tests--with-temp-log (mode &rest body)
  "Run BODY with an isolated temporary directory `dir' and log path `log-file'.
When MODE is `override', binds `ROMACS_BROWSER_LOG' inside `dir'; when MODE
is `xdg', unsets `ROMACS_BROWSER_LOG' and binds `XDG_STATE_HOME' inside `dir'."
  (declare (indent 1))
  `(let* ((dir (make-temp-file "romacs-browser-log-test" t))
          (base (romacs-browser-log-tests--scrub-env process-environment))
          (process-environment
           ,(if (eq mode 'xdg)
                '(cons (concat "XDG_STATE_HOME=" dir) base)
              '(cons (concat "ROMACS_BROWSER_LOG=" (expand-file-name "browser.log" dir)) base)))
          (log-file (romacs-browser-log-file)))
     (unwind-protect
         (progn
           (should (string-prefix-p (file-name-as-directory (expand-file-name dir))
                                    (expand-file-name log-file)))
           ,@body)
       (delete-directory dir t))))

(defun romacs-browser-log-tests--run-child (log-file form)
  "Run FORM in a child Romacs `--batch' with `ROMACS_BROWSER_LOG' at LOG-FILE."
  (let* ((browser-dir (file-name-directory (locate-library "romacs-browser")))
         (base (romacs-browser-log-tests--scrub-env process-environment))
         (process-environment
          (append (list (concat "ROMACS_BROWSER_LOG=" log-file)
                        "ROMACS_WORLD=off")
                  base)))
    (with-temp-buffer
      (let ((status (call-process (expand-file-name invocation-name invocation-directory)
                                  nil t nil "-Q" "--batch"
                                  "-L" browser-dir
                                  "--eval" (prin1-to-string form))))
        (unless (eql status 0)
          (ert-fail (format "child exited with %S:\n%s" status (buffer-string))))))))

(ert-deftest romacs-browser-log-events-record-errors-only ()
  "Page error/death events log 0600 timestamped lines via XDG fallback; normal events do not."
  (romacs-browser-log-tests--with-temp-log xdg
    (should (string-suffix-p "/romacs/browser.log" log-file))
    (with-temp-buffer
      (romacs-browser-mode)
      (setq romacs-browser-page 7
            romacs-browser-state '(:url "https://example.test/doc" :title "Doc"))
      ;; Normal events must not log.
      (romacs-browser-log--on-event 7 'state '(:url "https://example.test/doc"))
      (romacs-browser-log--on-event 7 'load-finished '(:status 200))
      (should-not (file-exists-p log-file))
      ;; Error and death edges log single-line UTC-timestamped entries.
      (romacs-browser-log--on-event 7 'load-failed '(:status -105))
      (romacs-browser-log--on-event 7 'crashed '(:status 9))
      (romacs-browser-log--on-event 7 'start-failed '(:status 0 :message "line1\nline2"))
      (romacs-browser-log--on-event 7 'dead '(:status 0)))
    (should (= (logand (file-modes log-file) #o777) #o600))
    (let ((text (romacs-browser-log-tests--read-file log-file)))
      (should (string-match-p
               "[0-9]\\{4\\}-[0-9]\\{2\\}-[0-9]\\{2\\}T[0-9]\\{2\\}:[0-9]\\{2\\}:[0-9]\\{2\\}Z \\[page:7\\] load-failed status=-105 url=https://example\\.test/doc"
               text))
      (should (string-match-p "\\[page:7\\] crashed status=9 url=https://example\\.test/doc" text))
      (should (string-match-p "\\[page:7\\] start-failed status=0 url=https://example\\.test/doc line1 line2" text))
      (should (string-match-p "\\[page:7\\] dead status=0 url=https://example\\.test/doc" text))
      (should (= (length (split-string text "\n" t)) 4)))))

(ert-deftest romacs-browser-log-rotates-and-bounds-line-size ()
  "Lisp log appender truncates lines to 4 KiB, sets mode 0600, and rotates at the limit."
  (romacs-browser-log-tests--with-temp-log override
    ;; Oversized multibyte line is bounded to 4 KiB.
    (romacs-browser-log--append (make-string 6000 ?é))
    (should (= (logand (file-modes log-file) #o777) #o600))
    (should (<= (file-attribute-size (file-attributes log-file))
                romacs-browser-log-max-line-bytes))
    (delete-file log-file)
    ;; Rotation past size cap.
    (let ((romacs-browser-log-max-bytes 180))
      (dotimes (i 12)
        (romacs-browser-log--append (format "2026-01-01T00:00:00Z [page:1] load-failed #%02d padding" i)))
      (should (file-exists-p log-file))
      (should (file-exists-p (concat log-file ".1")))
      (should (= (logand (file-modes log-file) #o777) #o600))
      (should (<= (file-attribute-size (file-attributes log-file)) 180))
      (should (<= (file-attribute-size (file-attributes (concat log-file ".1"))) 180))
      (should (string-match-p "#11" (romacs-browser-log-tests--read-file log-file))))))

(ert-deftest romacs-browser-log-viewer-opens-refreshes-and-clears ()
  "`M-x romacs-browser-log' shows empty notice, recorded entries, refreshes on `g', clears on `c'."
  (romacs-browser-log-tests--with-temp-log override
    (let ((buf nil))
      (unwind-protect
          (progn
            (setq buf (romacs-browser-log))
            (should (equal (buffer-name buf) "*Romacs Browser Log*"))
            (with-current-buffer buf
              (should (derived-mode-p 'romacs-browser-log-mode))
              (should buffer-read-only)
              (should (string-match-p "No browser diagnostic log yet" (buffer-string)))
              (should (eq (get-text-property (point-min) 'face) 'romacs-browser-log-empty))
              ;; Write first entry and refresh via `g' (`revert-buffer').
              (romacs-browser-log--append "2026-01-01T00:00:01Z [page:1] load-failed status=-6 url=file:///a")
              (let ((cmd (lookup-key (current-local-map) "g")))
                (should cmd)
                (call-interactively cmd))
              (should (string-match-p "status=-6 url=file:///a" (buffer-string)))
              (should (= (point) (point-max)))
              ;; Append second entry and refresh again.
              (romacs-browser-log--append "2026-01-01T00:00:02Z [page:1] crashed status=9 url=file:///a")
              (revert-buffer nil t)
              (should (string-match-p "crashed status=9" (buffer-string)))
              (should (= (point) (point-max)))
              ;; Clear via `c'.
              (should (eq (lookup-key (current-local-map) "c") #'romacs-browser-log-clear))
              (romacs-browser-log-clear)
              (should (string-match-p "No browser diagnostic log yet" (buffer-string)))))
        (when (buffer-live-p buf) (kill-buffer buf))))))

(defun romacs-browser-log-tests--wait-expr (log-file needle)
  "Return a Lisp form that waits up to 5s until LOG-FILE contains NEEDLE."
  `(let ((deadline (+ (float-time) 5.0)))
     (while (and (< (float-time) deadline)
                 (not (and (file-exists-p ,log-file)
                           (string-match-p
                            ,(regexp-quote needle)
                            (with-temp-buffer (insert-file-contents ,log-file) (buffer-string))))))
       (sleep-for 0.02))))

(ert-deftest romacs-browser-log-records-stub-helper-launch-stderr-and-exit ()
  "Service records helper launch, live stderr lines, and exit status in an isolated 0600 log."
  (romacs-browser-log-tests--with-temp-log override
    (let* ((cef (expand-file-name "cef" dir))
           (page-file (expand-file-name "index.html" dir)))
      (romacs-test-cef-runtime cef)
      (write-region "<!doctype html><title>StubLog</title>" nil page-file nil 'silent)
      (romacs-browser-log-tests--run-child
       log-file
       `(progn
          (require 'romacs-browser)
          (setq romacs-browser-cef-path '(,cef)
                romacs-browser-helper-program ,romacs-browser-log-tests--stub)
          (let ((page (romacs-browser-open-page ,(concat "file://" page-file))))
            (romacs-browser-wait-load page 20)
            (romacs-browser-call page "Stub.stderr" '(:msg "ert-live-stderr-line") 10)
            ,(romacs-browser-log-tests--wait-expr log-file "ert-live-stderr-line")
            (romacs-browser-shutdown)
            ,(romacs-browser-log-tests--wait-expr log-file "[exit]"))))
      (should (= (logand (file-modes log-file) #o777) #o600))
      (let ((text (romacs-browser-log-tests--read-file log-file)))
        (should (string-match-p "\\[start\\] launch pid=" text))
        (should (string-match-p "\\[helper:[0-9]+\\] .*ert-live-stderr-line" text))
        (should (string-match-p "\\[exit\\] pid=[0-9]+ code=0 paints=[0-9]+ paints_dropped=[0-9]+" text))))))

(ert-deftest romacs-browser-log-records-real-helper-launch-and-exit-cef ()
  "Real CEF helper launch and exit appear in an isolated 0600 `browser.log'."
  (let ((helper (romacs-browser-log-tests--cef-helper)))
    (unless (file-exists-p "/usr/lib/cef/libcef.so") (ert-skip "no CEF at /usr/lib/cef"))
    (unless helper (ert-skip "no browser helper (ROMACS_BROWSER_TEST_HELPER)"))
    (romacs-browser-log-tests--with-temp-log override
      (let ((page-file (expand-file-name "hello.html" dir)))
        (write-region "<!doctype html><title>HelloLog</title><p>Hi</p>" nil page-file nil 'silent)
        (romacs-browser-log-tests--run-child
         log-file
         `(progn
            (require 'romacs-browser)
            (setq romacs-browser-cef-path '("/usr/lib/cef")
                  romacs-browser-helper-program ,helper)
            (let ((page (romacs-browser-open-page ,(concat "file://" page-file))))
              (romacs-browser-wait-load page 30)
              (romacs-browser-shutdown)
              ,(romacs-browser-log-tests--wait-expr log-file "[exit]"))))
        (should (= (logand (file-modes log-file) #o777) #o600))
        (let ((text (romacs-browser-log-tests--read-file log-file)))
          (should (string-match-p "\\[start\\] launch pid=[0-9]+ mode=headless" text))
          (should (string-match-p "cef=/usr/lib/cef" text))
          (should (string-match-p "\\[exit\\] pid=[0-9]+ .* paints=[0-9]+ paints_dropped=[0-9]+" text)))))))

(provide 'romacs-browser-log-tests)
;;; romacs-browser-log-tests.el ends here

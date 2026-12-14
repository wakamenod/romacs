;;; romacs-browser-tests.el --- Web pages through the browser helper  -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; Each test of a page runs twice: against the stand-in helper in
;; romacs-browser-resources/stub-helper.py, which needs no CEF and checks
;; the session's side (the service, the waits, the events), and against
;; the real helper on the system's CEF, which needs both: the helper named
;; by ROMACS_BROWSER_TEST_HELPER (else `romacs-browser' beside Romacs) and
;; a CEF at /usr/lib/cef.  Without them the real tests skip.

;;; Code:

(require 'ert)
(require 'seq)
(require 'cl-lib)
(require 'romacs-test-cef (expand-file-name "romacs-test-cef" (file-name-directory (or load-file-name buffer-file-name))))
(require 'romacs-browser)

(declare-function romacs-browser-status "prims/browser.rs" ())
(declare-function romacs-browser-page-state "prims/browser.rs" (id))
(declare-function romacs--call-deadline "prims/keyboard.rs" (generation &optional milliseconds))
(declare-function romacs--idle-round "prims/keyboard.rs" (&optional auto-save))

(ert-deftest romacs-browser-forgotten-world-cannot-publish-a-late-answer ()
  "A close during installation or evaluation invalidates the whole call."
  (dolist (stage '(install call))
    (let ((romacs-browser--worlds (make-hash-table :test #'equal)))
      (cl-letf (((symbol-function 'romacs-browser-call)
                 (lambda (_page method &rest _)
                   (if (equal method "Page.getFrameTree") '(:frameTree (:frame (:id "f")))
                     '(:executionContextId 7))))
                ((symbol-function 'romacs-browser--world-eval)
                 (lambda (page _context expression &rest _)
                   (when (eq stage (if (equal expression "install") 'install 'call))
                     (romacs-browser-world-forget page))
                   "answer")))
        (should-error (romacs-browser-world-call 1 '("name" "global" "install") "read" nil))
        (should (= (hash-table-count romacs-browser--worlds) 0))))))

(ert-deftest romacs-browser-overlapping-world-installers-survive-a-short-probe ()
  "A short probe can time out while a longer read is still installing."
  (let ((romacs-browser--worlds (make-hash-table :test #'equal))
        (world '("name" "global" "install"))
        (calls 0))
    (cl-letf (((symbol-function 'romacs-browser--world-make)
               (lambda (page spec _deadline)
                 (when (= 2 (cl-incf calls)) (error "Probe timed out"))
                 (should-error (romacs-browser-world-call page spec "head" nil 0.5))
                 (cons 7 "token")))
              ((symbol-function 'romacs-browser--world-eval)
               (lambda (_page context &rest _) context)))
      (should (= (romacs-browser-world-call 1 world "read" nil) 7))
      (should (= (romacs-browser-world-call 1 world "head" nil) 7))
      (should (= calls 2)))))

(defconst romacs-browser-tests--resources
  (expand-file-name "romacs-browser-resources" (file-name-directory (or load-file-name buffer-file-name)))
  "The tests' own files.")

(defconst romacs-browser-tests--stub (expand-file-name "stub-helper.py" romacs-browser-tests--resources)
  "The stand-in helper.")

(defun romacs-browser-tests--cef-helper ()
  "The real helper to test, or nil."
  (let* ((named (getenv "ROMACS_BROWSER_TEST_HELPER"))
         (helper (if (member named '(nil "")) (expand-file-name "romacs-browser" invocation-directory) named)))
    (and (file-regular-p helper) (file-executable-p helper) helper)))

(defun romacs-browser-tests--fake-cef (dir &rest marks)
  "Make DIR look like a CEF runtime, with the stand-in's MARKS in it."
  (apply #'romacs-test-cef-runtime dir marks))

(defun romacs-browser-tests--page (dir name title)
  "Write the page NAME in DIR, titled TITLE; its file:// URL."
  (let ((file (expand-file-name name dir)))
    (write-region (format "<!doctype html><title>%s</title><p>%s</p>" title title) nil file nil 'silent)
    (concat "file://" file)))

(defun romacs-browser-tests--start-failure (page)
  "Wait for PAGE's start to fail; the message its `start-failed' event gives."
  (should (plist-get (romacs-browser-wait-load page 30) :dead))
  (plist-get (cddr (seq-find (lambda (event) (and (eql (car event) page) (eq (cadr event) 'start-failed)))
                             (romacs-browser--take-events)))
             :message))

(defmacro romacs-browser-tests--with (kind &rest body)
  "Run BODY with the browser on KIND, `stub' or `cef', in a fresh helper.
BODY sees `dir', a temporary directory."
  (declare (indent 1))
  `(let* ((dir (make-temp-file "romacs-browser-tests" t))
          (romacs-browser-helper-program
           (if (eq ,kind 'stub) romacs-browser-tests--stub (romacs-browser-tests--cef-helper)))
          (romacs-browser-cef-path
           (if (eq ,kind 'stub) (list (romacs-browser-tests--fake-cef (expand-file-name "cef" dir))) '("/usr/lib/cef"))))
     (when (eq ,kind 'cef)
       (unless (file-exists-p "/usr/lib/cef/libcef.so") (ert-skip "no CEF at /usr/lib/cef"))
       (unless romacs-browser-helper-program (ert-skip "no browser helper (ROMACS_BROWSER_TEST_HELPER)")))
     (romacs-browser-shutdown)
     (let ((opened nil))
       (unwind-protect
           (cl-letf* ((open (symbol-function 'romacs-browser--open))
                      ((symbol-function 'romacs-browser--open)
                       (lambda (&rest args) (car (push (apply open args) opened)))))
             ,@body)
         ;; Its pages, dead now, leave as the test found the session.
         (romacs-browser-shutdown)
         (dolist (page opened) (ignore-errors (romacs-browser--close page)))
         (romacs--browser-dispatch)
         (delete-directory dir t)))))

(defmacro romacs-browser-tests--deftest (name doc &rest body)
  "Define NAME-stub and NAME-cef, each with DOC, running BODY on that browser."
  (declare (indent 1) (doc-string 2))
  `(progn
     ,@(mapcar (lambda (kind)
                 `(ert-deftest ,(intern (format "%s-%s" name kind)) ()
                    ,doc
                    (romacs-browser-tests--with ',kind ,@body)))
               '(stub cef))))

(romacs-browser-tests--deftest romacs-browser-load-gives-title-and-url
  "A page's load ends with its title and URL in its state.  The status
counts the display's paints, and a session with no display's helper is
not called headless: there is no window it fails to paint."
  (let* ((url (romacs-browser-tests--page dir "a.html" "First fixture"))
         (page (romacs-browser-open-page url))
         (state (romacs-browser-wait-load page 30))
         (status (romacs-browser-status)))
    (should (equal (plist-get state :title) "First fixture"))
    (should (equal (plist-get state :url) url))
    (should-not (plist-get state :loading))
    (should-not (plist-get state :dead))
    (should (plist-get status :running))
    (should (natnump (plist-get status :paints)))
    (should (natnump (plist-get status :paints-dropped)))
    (should-not (plist-get status :headless))))

(romacs-browser-tests--deftest romacs-browser-wait-follows-the-latest-load
  "A navigation sent at once after the open is the load a wait ends on:
the blank page's end, which may come after it, does not end the wait."
  (let* ((url (romacs-browser-tests--page dir "b.html" "Second"))
         (page (romacs-browser-open-page "about:blank")))
    (romacs-browser-navigate page url)
    (let ((state (romacs-browser-wait-load page 30)))
      (should (equal (plist-get state :url) url))
      (should (equal (plist-get state :title) "Second"))
      (should-not (plist-get state :loading)))))

(defun romacs-browser-tests--load-failed-p (page)
  "Whether a `load-failed' event of PAGE is among the queued events."
  (seq-find (lambda (event) (and (eql (car event) page) (eq (cadr event) 'load-failed)))
            (romacs-browser--take-events)))

(romacs-browser-tests--deftest romacs-browser-failed-load-settles
  "A load that fails before it commits (a refused connection, a missing
file) ends the wait with a `load-failed' event, done loading."
  (dolist (url (list "http://127.0.0.1:1/" (concat "file://" (expand-file-name "missing.html" dir))))
    (let* ((page (romacs-browser-open-page url))
           (state (romacs-browser-wait-load page 30)))
      (should-not (plist-get state :loading))
      (should (romacs-browser-tests--load-failed-p page))
      (let ((next (romacs-browser-tests--page dir "b.html" "B")))
        (romacs-browser-navigate page url)
        (romacs-browser-wait-load page 30)
        (should (romacs-browser-tests--load-failed-p page))
        (romacs-browser-navigate page next)
        (should (equal (plist-get (romacs-browser-wait-load page 30) :title) "B"))))))

(romacs-browser-tests--deftest romacs-browser-wait-follows-a-navigation-past-a-rewritten-url
  "An open whose URL CEF rewrites (no trailing slash, a `./' in a file
path), followed at once by a navigation, settles on the navigation."
  (dolist (first (list "https://example.invalid"
                       (concat "file://" dir "/./" (file-name-nondirectory (romacs-browser-tests--page dir "a.html" "A")))))
    (let* ((url (romacs-browser-tests--page dir "b.html" "Second"))
           (page (romacs-browser-open-page first)))
      (romacs-browser-navigate page url)
      (let ((state (romacs-browser-wait-load page 30)))
        (should (equal (plist-get state :url) url))
        (should (equal (plist-get state :title) "Second"))))))

(declare-function romacs-browser--go "prims/browser.rs" (id how))

(romacs-browser-tests--deftest romacs-browser-reload-that-fails-settles
  "A reload whose page is gone fails before it commits, and that ends its
wait, done loading."
  (let* ((url (romacs-browser-tests--page dir "a.html" "A"))
         (page (romacs-browser-open-page url)))
    (romacs-browser-wait-load page 30)
    (romacs-browser--take-events)
    (delete-file (expand-file-name "a.html" dir))
    (romacs-browser--go page 'reload)
    (should-not (plist-get (romacs-browser-wait-load page 10) :loading))
    (should (romacs-browser-tests--load-failed-p page))))

(romacs-browser-tests--deftest romacs-browser-reload-of-a-failed-url-settles
  "A reload of a URL whose load failed, now there, settles on its own load."
  (let* ((url (concat "file://" (expand-file-name "b.html" dir)))
         (page (romacs-browser-open-page url)))
    (romacs-browser-wait-load page 30)
    (should (romacs-browser-tests--load-failed-p page))
    (romacs-browser-tests--page dir "b.html" "B")
    (romacs-browser--go page 'reload)
    (should (equal (plist-get (romacs-browser-wait-load page 10) :title) "B"))))

(romacs-browser-tests--deftest romacs-browser-loads-queued-behind-an-error-page-settle
  "Two navigations asked for right after a load that fails settle on the
last of them."
  (let ((page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "A")))
        (last (romacs-browser-tests--page dir "c.html" "C")))
    (romacs-browser-wait-load page 30)
    (romacs-browser-navigate page (concat "file://" (expand-file-name "missing.html" dir)))
    (romacs-browser-navigate page (romacs-browser-tests--page dir "b.html" "B"))
    (romacs-browser-navigate page last)
    (let ((state (romacs-browser-wait-load page 10)))
      (should (equal (plist-get state :url) last))
      (should (equal (plist-get state :title) "C")))))

(romacs-browser-tests--deftest romacs-browser-fragment-navigation-settles
  "A move to a fragment of the page's own document loads nothing, and its
wait ends at once on the new address."
  (let* ((url (romacs-browser-tests--page dir "a.html" "A"))
         (page (romacs-browser-open-page url)))
    (romacs-browser-wait-load page 30)
    (romacs-browser-navigate page (concat url "#there"))
    (should (equal (plist-get (romacs-browser-wait-load page 5) :url) (concat url "#there")))))

(romacs-browser-tests--deftest romacs-browser-call-evaluates
  "A DevTools call answers with its result as Lisp data."
  (let ((page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "A"))))
    (romacs-browser-wait-load page 30)
    (let ((result (romacs-browser-call page "Runtime.evaluate" '(:expression "1+1" :returnByValue t) 30)))
      (should (equal (plist-get (plist-get result :result) :value) 2)))
    (should-error (romacs-browser-call page "No.suchMethod" nil 30))))

(romacs-browser-tests--deftest romacs-browser-navigation-is-an-event
  "A navigation's new title arrives as an event the idle round dispatches,
in the buffer that owns the page; nothing is dispatched once drained."
  (let* ((seen nil)
         (romacs-browser-page-functions
          (list (lambda (page type plist) (push (list page type (plist-get plist :title) (current-buffer)) seen))))
         (buffer (generate-new-buffer " *page*"))
         (page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "First") buffer)))
    (unwind-protect
        (progn
          (romacs-browser-wait-load page 30)
          (romacs--idle-round nil)
          (setq seen nil)
          (romacs-browser-navigate page (romacs-browser-tests--page dir "b.html" "Second"))
          (should (equal (plist-get (romacs-browser-wait-load page 30) :title) "Second"))
          (romacs--idle-round nil)
          (should (member (list page 'state "Second" buffer) seen))
          (should (assq 'load-finished (mapcar #'cdr seen)))
          (should (equal (plist-get (buffer-local-value 'romacs-browser-state buffer) :title) "Second"))
          ;; CEF may report `loading' nil after the load's event: once the
          ;; page is quiet, a round delivers nothing.
          (let ((until (+ (float-time) 10)))
            (while (progn (setq seen nil) (romacs--idle-round nil) (and seen (< (float-time) until)))
              (sleep-for 0.1)))
          (should-not seen))
      (kill-buffer buffer))))

(romacs-browser-tests--deftest romacs-browser-close-sends-closed
  "Closing a page ends it with a `closed' event."
  (let* ((seen nil)
         (romacs-browser-page-functions (list (lambda (page type _) (push (cons page type) seen))))
         (page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "A"))))
    (romacs-browser-wait-load page 30)
    (romacs-browser-close-page page)
    (let ((until (+ (float-time) 30)))
      (while (and (not (member (cons page 'closed) seen)) (< (float-time) until))
        (sleep-for 0.05)
        (romacs--browser-dispatch)))
    (should (member (cons page 'closed) seen))))

(romacs-browser-tests--deftest romacs-browser-quit-ends-a-call
  "A quit (here, the call's budget spent, as C-g) ends a call the page
never answers; the next call still works."
  (let ((page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "A")))
        (started nil))
    (romacs-browser-wait-load page 30)
    (setq started (float-time))
    (romacs--call-deadline 1 300)
    (unwind-protect
        ;; `should-error' never catches `quit'.
        (should (eq (condition-case nil
                        (romacs-browser-call page "Runtime.evaluate" '(:expression "new Promise(()=>{})" :awaitPromise t))
                      (quit 'quit))
                    'quit))
      (romacs--call-deadline nil))
    (should (< (- (float-time) started) 10))
    (should (equal (plist-get (plist-get (romacs-browser-call page "Runtime.evaluate" '(:expression "1+1") 30) :result) :value) 2))))

(ert-deftest romacs-browser-json-is-text-the-helper-takes ()
  "Non-ASCII JSON stays characters, so DevTools calls and world calls
carry it whole."
  (let ((json (romacs-browser-json (list :find "caf\u00e9\u00a0\U0001F600"))))
    (should (multibyte-string-p json))
    (should (equal json "{\"find\":\"caf\u00e9\u00a0\U0001F600\"}"))
    (should (json-serialize (list :expression json)))))

(ert-deftest romacs-browser-no-cef-says-what-to-do ()
  "With no CEF runtime on the path, opening a page gives it a
`start-failed' event with the plain message, and `romacs-browser-status'
keeps it."
  (romacs-browser-tests--with 'stub
    (let* ((romacs-browser-cef-path (list (expand-file-name "not-cef" dir)))
           (expected (format (if (eq system-type 'darwin)
                                 "The browser could not start.\nNo CEF runtime (Chromium Embedded Framework.framework) in %s.\n\
Unpack a CEF binary distribution for macOS, and add its directory to `romacs-browser-cef-path'."
                               "The browser could not start.\nNo CEF runtime (libcef.so beside icudtl.dat) in %s.\n\
Install your distribution's cef package (Arch: pacman -S cef), or add its directory to `romacs-browser-cef-path'.")
                             (expand-file-name "not-cef" dir)))
           (page (romacs-browser-open-page "about:blank")))
      (should (equal (romacs-browser-tests--start-failure page) expected))
      (should (equal (plist-get (romacs-browser-status) :error) expected))
      (should-not (plist-get (romacs-browser-status) :running))
      (should (equal (cadr (should-error (romacs-browser-call page "Runtime.evaluate" nil 5))) expected)))))

(ert-deftest romacs-browser-open-returns-at-once ()
  "Opening a page never waits for the helper to start: its requests wait
for it, and a wait on the page waits for its load."
  (romacs-browser-tests--with 'stub
    (let* ((romacs-browser-cef-path (list (romacs-browser-tests--fake-cef (expand-file-name "cef-slow" dir) "STUB-SLOW")))
           (url (romacs-browser-tests--page dir "a.html" "A"))
           (started (float-time))
           (page (romacs-browser-open-page "about:blank")))
      (should (< (- (float-time) started) 0.05))
      (should (plist-get (romacs-browser-status) :starting))
      (romacs-browser-navigate page url)
      (should (equal (plist-get (romacs-browser-wait-load page 30) :title) "A"))
      (should (plist-get (romacs-browser-status) :running)))))

(ert-deftest romacs-browser-falls-back-past-a-mismatched-cef ()
  "A runtime whose helper exits for its ABI is noted and the next is used;
when none starts, each is named with the helper's reason."
  (romacs-browser-tests--with 'stub
    (let* ((bad (romacs-browser-tests--fake-cef (expand-file-name "old-cef" dir) "STUB-ABI"))
           (romacs-browser-cef-path (cons bad romacs-browser-cef-path))
           (page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "A"))))
      (should (equal (plist-get (romacs-browser-wait-load page 30) :title) "A"))
      (should (equal (plist-get (romacs-browser-status) :cef-dir) (car (last romacs-browser-cef-path)))))
    (romacs-browser-shutdown)
    (let* ((romacs-browser-cef-path (list (romacs-browser-tests--fake-cef (expand-file-name "old-cef" dir) "STUB-ABI")))
           (message (romacs-browser-tests--start-failure (romacs-browser-open-page "about:blank"))))
      (should (string-match-p "old-cef: this libcef does not serve the API the helper was built for: cef_api_hash" message)))))

(ert-deftest romacs-browser-locked-profile-uses-a-temporary-one ()
  "A profile another session holds is replaced by a temporary one, and
the status says so."
  (romacs-browser-tests--with 'stub
    (let* ((romacs-browser-cef-path (list (romacs-browser-tests--fake-cef (expand-file-name "cef-locked" dir) "STUB-LOCKED")))
           (noninteractive nil)
           (romacs-browser-profile-directory (expand-file-name "profile/" dir))
           (page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "A"))))
      (should (equal (plist-get (romacs-browser-wait-load page 30) :title) "A"))
      (should (string-match-p "in use by another session" (plist-get (romacs-browser-status) :note))))))

(ert-deftest romacs-browser-helper-death-kills-pages ()
  "When the helper ends, its pages are dead and a `dead' event says so."
  (romacs-browser-tests--with 'stub
    (let* ((seen nil)
           (romacs-browser-page-functions (list (lambda (page type _) (push (cons page type) seen))))
           (page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "A"))))
      (romacs-browser-wait-load page 30)
      (romacs-browser-shutdown)
      (romacs--browser-dispatch)
      (should (member (cons page 'dead) seen))
      (should (plist-get (romacs-browser-page-state page) :dead))
      (should (plist-get (romacs-browser-wait-load page 1) :dead)))))

(romacs-browser-tests--deftest romacs-browser-timeout-ends-a-call
  "TIMEOUT ends a call the page never answers with an error, inside
`inhibit-quit' too, and the next call still works."
  (let ((page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "A")))
        (never '(:expression "new Promise(()=>{})" :awaitPromise t)))
    (romacs-browser-wait-load page 30)
    (should (string-match-p "Timed out" (cadr (should-error (romacs-browser-call page "Runtime.evaluate" never 0.2)))))
    (let ((inhibit-quit t))
      (should (string-match-p "Timed out" (cadr (should-error (romacs-browser-call page "Runtime.evaluate" never 0.2))))))
    (should (equal (plist-get (plist-get (romacs-browser-call page "Runtime.evaluate" '(:expression "1+1") 30) :result) :value) 2))))

(ert-deftest romacs-browser-helper-dying-fails-calls-and-restarts ()
  "When the helper dies under a waiting call, the call fails, the page is
dead with a `dead' event, and the next page starts a new helper."
  (romacs-browser-tests--with 'stub
    (let* ((seen nil)
           (romacs-browser-page-functions (list (lambda (page type _) (push (cons page type) seen))))
           (page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "A"))))
      (romacs-browser-wait-load page 30)
      (should (equal (cadr (should-error (romacs-browser-call page "Stub.exit" nil 30))) "browser helper exited"))
      (romacs--browser-dispatch)
      (should (member (cons page 'dead) seen))
      (should (plist-get (romacs-browser-page-state page) :dead))
      (should-not (plist-get (romacs-browser-status) :running))
      (let ((next (romacs-browser-open-page (romacs-browser-tests--page dir "b.html" "B"))))
        (should (equal (plist-get (romacs-browser-wait-load next 30) :title) "B"))
        (should (plist-get (romacs-browser-status) :running))))))

(ert-deftest romacs-browser-reopen-never-waits-for-the-old-helper ()
  "A page opened after the helper died returns at once, while the old
helper process lingers; the old one is ended in the background."
  (romacs-browser-tests--with 'stub
    (let ((page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "A"))))
      (romacs-browser-wait-load page 30)
      (should (equal (cadr (should-error (romacs-browser-call page "Stub.hang-up" nil 30))) "browser helper exited"))
      (let* ((started (float-time))
             (next (romacs-browser-open-page (romacs-browser-tests--page dir "b.html" "B"))))
        (should (< (- (float-time) started) 0.05))
        (should (equal (plist-get (romacs-browser-wait-load next 30) :title) "B"))))))

(ert-deftest romacs-browser-oversized-request-is-an-error ()
  "A request over the record limit signals an error, starts no load, and
the page still answers after it."
  (romacs-browser-tests--with 'stub
    (let ((page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "A"))))
      (romacs-browser-wait-load page 30)
      (should (string-match-p "over the .* byte limit"
                              (cadr (should-error (romacs-browser-navigate page (make-string (* 17 1024 1024) ?a))))))
      ;; The refused navigation started no load: a wait ends at once.
      (let ((started (float-time)))
        (should-not (plist-get (romacs-browser-wait-load page 5) :loading))
        (should (< (- (float-time) started) 1)))
      (should (string-match-p "over the .* byte limit"
                              (cadr (should-error (romacs-browser-open-page (make-string (* 17 1024 1024) ?a))))))
      (should (equal (plist-get (plist-get (romacs-browser-call page "Runtime.evaluate" '(:expression "1+1") 30) :result) :value) 2)))))

(ert-deftest romacs-browser-open-right-after-shutdown-lives ()
  "A page opened right after a shutdown belongs to the next helper: the
old helper's end never marks it dead."
  (romacs-browser-tests--with 'stub
    (dotimes (i 20)
      (let ((page (romacs-browser-open-page (romacs-browser-tests--page dir (format "p%d.html" i) "P"))))
        (romacs-browser-shutdown)
        (let ((next (romacs-browser-open-page (romacs-browser-tests--page dir (format "q%d.html" i) "Q"))))
          (should (plist-get (romacs-browser-page-state page) :dead))
          (should (equal (plist-get (romacs-browser-wait-load next 30) :title) "Q"))
          (should-not (plist-get (romacs-browser-page-state next) :dead)))))))

(ert-deftest romacs-browser-temporary-profiles-go-with-their-helper ()
  "A helper's temporary profile is removed once it has ended, in the
background."
  (romacs-browser-tests--with 'stub
    (let* ((profiles (expand-file-name "romacs/browser/profiles" (or (getenv "XDG_RUNTIME_DIR") temporary-file-directory)))
           ;; This helper's only: another session's, or an earlier test's
           ;; helper's, may be ending beside it.
           (mine (format "\\`romacs-browser-%d-" (emacs-pid)))
           (list (lambda () (and (file-directory-p profiles) (directory-files profiles nil mine))))
           (before (funcall list))
           (count (lambda () (length (cl-set-difference (funcall list) before :test #'equal))))
           (page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "A"))))
      (romacs-browser-wait-load page 30)
      (should (= (funcall count) 1))
      (romacs-browser-shutdown)
      (let ((until (+ (float-time) 10)))
        (while (and (> (funcall count) 0) (< (float-time) until)) (sleep-for 0.05)))
      (should (= (funcall count) 0)))))

;; A child session's exit right after `romacs-browser-shutdown', with
;; the real helper: CEF writes its profile until it has exited.
(ert-deftest romacs-browser-exit-after-shutdown-leaves-no-profile ()
  "A session that shuts its browser down and exits at once leaves no
temporary profile: its exit waits for the helper the shutdown let go of."
  (romacs-browser-tests--with 'cef
    (let* ((run (expand-file-name "run" dir))
           (profiles (expand-file-name "romacs/browser/profiles" run))
           (form `(progn (require 'romacs-browser)
                         (setq romacs-browser-helper-program ,romacs-browser-helper-program
                               romacs-browser-cef-path ',romacs-browser-cef-path)
                         (romacs-browser-wait-load (romacs-browser-open-page ,(romacs-browser-tests--page dir "a.html" "A")) 30)
                         (message "profiles: %S" (directory-files ,profiles nil "\\`romacs-browser-"))
                         (romacs-browser-shutdown)))
           (process-environment (cons (concat "XDG_RUNTIME_DIR=" run) process-environment)))
      (with-temp-buffer
        (should (eql 0 (call-process (expand-file-name invocation-name invocation-directory) nil t nil
                                     "--batch" "--eval" (prin1-to-string form))))
        ;; The child had a profile to remove.
        (goto-char (point-min))
        (should (re-search-forward "^profiles: (\"romacs-browser-" nil t)))
      (should-not (directory-files profiles nil "\\`romacs-browser-")))))

(ert-deftest romacs-browser-popup-in-a-fresh-session-gets-its-buffer ()
  "A session that only opened a page, no browser buffer, its popup code
not loaded, handles the page's `popup' event: the handler loads, and the
popup gets its buffer."
  (romacs-browser-tests--with 'stub
    (let ((form `(progn (require 'romacs-browser)
                        (setq romacs-browser-helper-program ,romacs-browser-helper-program
                              romacs-browser-cef-path ',romacs-browser-cef-path)
                        (let* ((page (romacs-browser-open-page ,(romacs-browser-tests--page dir "a.html" "A")))
                               (popup (progn (romacs-browser-wait-load page 30)
                                             (plist-get (romacs-browser-call page "Stub.popup" nil 30) :page)))
                               (until (+ (float-time) 30)))
                          (message "loaded before: %S" (featurep 'romacs-browser-popup))
                          (while (and (not (gethash popup romacs-browser--buffers)) (< (float-time) until))
                            (romacs--browser-dispatch)
                            (sleep-for 0.02))
                          (message "popup buffer: %S" (buffer-live-p (gethash popup romacs-browser--buffers))))
                        (romacs-browser-shutdown))))
      (with-temp-buffer
        (should (eql 0 (call-process (expand-file-name invocation-name invocation-directory) nil t nil
                                     "--batch" "--eval" (prin1-to-string form))))
        (goto-char (point-min))
        (should (search-forward "loaded before: nil" nil t))
        (should (search-forward "popup buffer: t" nil t))))))

(defun romacs-browser-tests--kill-renderers ()
  "Kill this session's helper's renderers a second from now, as a crash
does.  Headless CEF ignores `Page.crash' and chrome://crash; a renderer
is a fork of the sandboxed zygote's own fork, so they are its
grandchildren."
  (start-process "kill-renderers" nil "sh" "-c"
                 (format "sleep 1; h=$(pgrep -P %d -x romacs-browser); for z in $(pgrep -P $h -f -- '--type=zygote --enable'); do for c in $(pgrep -P $z); do kill -9 $(pgrep -P $c); done; done"
                         (emacs-pid))))

(ert-deftest romacs-browser-crash-fails-its-calls ()
  "A call whose page's renderer crashes fails at once, and the page is
dead: the call awaits a promise that never settles."
  (romacs-browser-tests--with 'cef
    (let ((page (romacs-browser-open-page (romacs-browser-tests--page dir "a.html" "A")))
          (started nil))
      (romacs-browser-wait-load page 30)
      (romacs-browser-tests--kill-renderers)
      (setq started (float-time))
      (should (string-match-p "crashed" (cadr (should-error (romacs-browser-call page "Runtime.evaluate" '(:expression "new Promise(() => {})" :awaitPromise t) 30)))))
      (should (< (- (float-time) started) 10))
      (let ((until (+ (float-time) 10)))
        (while (and (not (plist-get (romacs-browser-page-state page) :dead)) (< (float-time) until)) (sleep-for 0.05)))
      (should (plist-get (romacs-browser-page-state page) :dead)))))

(defun romacs-browser-tests--close-all (pages)
  "Close PAGES, each owned by a buffer, and deliver events until each is closed."
  (let* ((open (copy-sequence pages))
         (romacs-browser-page-functions
          (list (lambda (page type _) (when (eq type 'closed) (setq open (delq page open))))))
         (until (+ (float-time) 30)))
    (mapc #'romacs-browser-close-page pages)
    (while (and open (< (float-time) until))
      (sleep-for 0.02)
      (romacs--browser-dispatch))
    (should-not open)))

(ert-deftest romacs-browser-closed-pages-leave ()
  "Closed pages leave the session's tables, live ones and dead ones (their
helper gone, or none started) alike; a dead page stays until closed."
  (romacs-browser-tests--with 'stub
    (let* ((buffer (generate-new-buffer " *pages*"))
           (open (lambda (n) (cl-loop for i below n
                                      collect (romacs-browser-open-page
                                               (romacs-browser-tests--page dir (format "p%d.html" i) "P")
                                               buffer)))))
      (unwind-protect
          (progn
            (romacs-browser-tests--close-all (funcall open 50))
            (should (= (plist-get (romacs-browser-status) :pages) 0))
            (should (= (hash-table-count romacs-browser--buffers) 0))
            (let ((dead (funcall open 20)))
              (romacs-browser-wait-load (car (last dead)) 30)
              (romacs-browser-shutdown)
              (should (= (plist-get (romacs-browser-status) :pages) 20))
              (should (plist-get (romacs-browser-page-state (car dead)) :dead))
              (romacs-browser-tests--close-all dead))
            (let* ((romacs-browser-cef-path (list (expand-file-name "not-cef" dir)))
                   (failed (funcall open 5)))
              (romacs-browser-wait-load (car (last failed)) 30)
              (romacs-browser-tests--close-all failed))
            (should (= (plist-get (romacs-browser-status) :pages) 0))
            (should (= (hash-table-count romacs-browser--buffers) 0)))
        (kill-buffer buffer)))))

(provide 'romacs-browser-tests)
;;; romacs-browser-tests.el ends here

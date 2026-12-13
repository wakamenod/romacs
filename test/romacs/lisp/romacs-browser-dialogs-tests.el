;;; romacs-browser-dialogs-tests.el --- A page's questions and downloads  -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; romacs-browser-dialogs.el and romacs-browser-downloads.el: how each
;; question is asked and answered (the minibuffer stubbed), what a
;; session with no user answers, the session's permission memory, the
;; downloads' names and records; and the seam end to end on the stand-in
;; helper (romacs-browser-resources/stub-helper.py), which asks as a page
;; does and logs the answers it gets.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'romacs-test-cef (expand-file-name "romacs-test-cef" (file-name-directory (or load-file-name buffer-file-name))))
(require 'romacs-browser)
(require 'romacs-browser-dialogs)
(require 'romacs-browser-downloads)

(declare-function romacs-browser--call "prims/browser.rs" (id method params &optional timeout))

(defconst romacs-browser-dialogs-tests--stub
  (expand-file-name "romacs-browser-resources/stub-helper.py"
                    (file-name-directory (or load-file-name buffer-file-name)))
  "The stand-in helper.")

(defmacro romacs-browser-dialogs-tests--downloads (&rest body)
  "Run BODY with no downloads known."
  (declare (indent 0))
  `(let ((romacs-browser-downloads nil)
         (romacs-browser-downloads--by-id (make-hash-table))
         (romacs-browser-downloads--active (make-hash-table))
         (romacs-browser-downloads--taken (make-hash-table :test #'equal))
         (romacs-browser-downloads--badge ""))
     ,@body))

(defmacro romacs-browser-dialogs-tests--answers (&rest body)
  "Run BODY with an empty queue and permission memory, the answers it
gives collected in `answers', each (PROMPT OK . VALUES), oldest first."
  (declare (indent 0))
  `(let ((answers nil)
         (romacs-browser-dialogs--queue nil)
         (romacs-browser-dialogs--timer nil)
         (romacs-browser-dialogs--asking nil)
         (romacs-browser-permissions nil))
     (cl-letf (((symbol-function 'romacs-browser-answer)
                (lambda (prompt ok &optional values) (setq answers (append answers (list (cl-list* prompt ok values)))))))
       (unwind-protect (progn ,@body)
         (when romacs-browser-dialogs--timer (cancel-timer romacs-browser-dialogs--timer))))))

(ert-deftest romacs-browser-dialogs-queue-in-order-and-forget-gone-questions ()
  "Questions queue in order from their events, one timer asks them, and a
question its page no longer waits on leaves the queue unasked."
  (romacs-browser-dialogs-tests--answers
    (let ((noninteractive t))
      (romacs-browser--deliver 1 'prompt '(:prompt 1 :type confirm :message "A"))
      (romacs-browser--deliver 1 'prompt '(:prompt 2 :type alert :message "B"))
      (romacs-browser--deliver 1 'prompt '(:prompt 3 :type confirm :message "C"))
      (should (timerp romacs-browser-dialogs--timer))
      (romacs-browser--deliver 1 'prompt-gone '(:prompt 2))
      (should (equal (mapcar (lambda (item) (plist-get (cdr item) :prompt)) romacs-browser-dialogs--queue) '(1 3)))
      (romacs-browser-dialogs--next)
      (romacs-browser-dialogs--next)
      (should (equal answers '((1 nil) (3 nil))))
      (should-not romacs-browser-dialogs--queue))))

(ert-deftest romacs-browser-dialogs-one-question-at-a-time ()
  "A question that comes while another is asked waits for its answer,
even when the timer fires inside the first one's minibuffer."
  (romacs-browser-dialogs-tests--answers
    (let* ((noninteractive nil) (open 0) (most 0)
           (romacs-browser-dialogs-ask-function
            (lambda (_page plist)
              (setq open (1+ open) most (max most open))
              (when (eql (plist-get plist :prompt) 1)
                (romacs-browser--deliver 1 'prompt '(:prompt 2 :type confirm))
                (romacs-browser-dialogs--next))
              (setq open (1- open))
              (list t))))
      (romacs-browser--deliver 1 'prompt '(:prompt 1 :type confirm))
      (romacs-browser-dialogs--next)
      (should (equal (mapcar #'car answers) '(1)))
      (should (timerp romacs-browser-dialogs--timer))
      (romacs-browser-dialogs--next)
      (should (equal (mapcar #'car answers) '(1 2)))
      (should (= most 1)))))

(ert-deftest romacs-browser-dialogs-unattended-answers ()
  "With no user, an alert is seen, a download goes to the download
directory, and every other question is refused."
  (romacs-browser-dialogs-tests--answers
    (let* ((noninteractive t)
           (romacs-browser-downloads--taken (make-hash-table :test #'equal))
           (dir (make-temp-file "romacs-browser-dialogs" t))
           (romacs-browser-download-directory (expand-file-name "saved/" dir))
           (romacs-browser-download-prompt nil))
      (unwind-protect
          (progn
            (dolist (type '(alert confirm prompt before-unload file permission auth))
              (romacs-browser-dialogs--settle 1 (list :prompt type :type type)))
            (romacs-browser-dialogs--settle 1 '(:prompt 9 :type download :name "a.zip"))
            (should (equal (mapcar #'cadr answers) '(t nil nil nil nil nil nil t)))
            (should (equal (cddr (car (last answers))) (list (expand-file-name "saved/a.zip" dir))))
            (should (file-directory-p romacs-browser-download-directory)))
        (delete-directory dir t)))))

(ert-deftest romacs-browser-dialogs-a-quit-or-an-error-refuses-once ()
  "A question the user quits, or whose asking fails, is refused, once."
  (romacs-browser-dialogs-tests--answers
    (let ((noninteractive nil))
      (dolist (fault '(quit error))
        (let ((romacs-browser-dialogs-ask-function (lambda (_page _plist) (signal fault nil))))
          (romacs-browser-dialogs--settle 1 (list :prompt fault :type 'confirm))))
      (should (equal answers '((quit nil) (error nil)))))))

(ert-deftest romacs-browser-dialogs-ask-each-kind ()
  "Each kind of question is asked the Emacs way and answered as the
helper takes it."
  (cl-letf (((symbol-function 'y-or-n-p) (lambda (_prompt) t))
            ((symbol-function 'read-string) (lambda (_prompt &optional initial &rest _) (if (equal initial "x") "typed" "ann")))
            ((symbol-function 'read-passwd) (lambda (&rest _) "pw"))
            ((symbol-function 'read-file-name) (lambda (&rest _) "/tmp/a.txt"))
            ((symbol-function 'read-directory-name) (lambda (&rest _) "/tmp/"))
            ((symbol-function 'message) #'ignore))
    (let ((ask (lambda (plist) (romacs-browser-dialogs-ask 1 plist))))
      (should (equal (funcall ask '(:type alert :origin "https://a.example/" :message "Hi")) '(t)))
      (should (equal (funcall ask '(:type confirm :origin "https://a.example/" :message "Sure?")) '(t)))
      (should (equal (funcall ask '(:type prompt :origin "" :message "Name?" :default "x")) '(t "typed")))
      (should (equal (funcall ask '(:type before-unload :message "" :reload nil)) '(t)))
      (should (equal (funcall ask '(:type file :mode open :title "" :default "" :accept (".txt"))) '(t "/tmp/a.txt")))
      (should (equal (funcall ask '(:type file :mode folder :title "" :default "" :accept nil)) '(t "/tmp/")))
      (should (equal (funcall ask '(:type auth :origin "http://h/" :host "h" :port 80 :realm "r" :scheme "basic" :proxy nil))
                     '(t "ann" "pw")))
      (should (equal (funcall ask '(:type unknown)) '(nil))))))

(ert-deftest romacs-browser-dialogs-permissions-kept-for-the-session ()
  "A session choice answers the same origin's same permissions after it
without asking; a once choice keeps nothing; a kept denial wins."
  (let ((romacs-browser-permissions nil) (asked 0) (choice ?a))
    (cl-letf (((symbol-function 'read-multiple-choice) (lambda (&rest _) (setq asked (1+ asked)) (list choice))))
      (let ((ask (lambda (origin permissions)
                   (romacs-browser-dialogs--permission (list :origin origin :permissions permissions)))))
        (should (equal (funcall ask "https://a.example" '("camera")) '(t)))
        (should (equal (funcall ask "https://a.example" '("camera")) '(t)))
        (should (= asked 1))
        (setq choice ?y)
        (should (equal (funcall ask "https://b.example" '("camera")) '(t)))
        (should (equal (funcall ask "https://b.example" '("camera")) '(t)))
        (should (= asked 3))
        (setq choice ?d)
        (should (equal (funcall ask "https://a.example" '("microphone")) '(nil)))
        (should (equal (funcall ask "https://a.example" '("camera" "microphone")) '(nil)))
        (should (= asked 4))
        (romacs-browser-forget-permissions)
        (should-not romacs-browser-permissions)))))

(ert-deftest romacs-browser-downloads-fresh-names ()
  "A download takes the suggested name, numbered before its extension
while a file of that name exists or another download was given it."
  (let ((dir (make-temp-file "romacs-browser-downloads" t))
        (romacs-browser-downloads--taken (make-hash-table :test #'equal)))
    (unwind-protect
        (progn
          (should (equal (romacs-browser-downloads--fresh-name dir "a.tar.gz") (expand-file-name "a.tar.gz" dir)))
          (write-region "" nil (expand-file-name "a.tar.gz" dir) nil 'silent)
          (should (equal (romacs-browser-downloads--fresh-name dir "a.tar.gz") (expand-file-name "a.tar (1).gz" dir)))
          (should (equal (romacs-browser-downloads--fresh-name dir "") (expand-file-name "download" dir)))
          (should (equal (romacs-browser-downloads--fresh-name dir "../x") (expand-file-name "x" dir)))
          (let ((romacs-browser-download-directory dir) (romacs-browser-download-prompt nil))
            (should (equal (list (romacs-browser-downloads-destination '(:name "b.bin"))
                                 (romacs-browser-downloads-destination '(:name "b.bin")))
                           (list (expand-file-name "b.bin" dir) (expand-file-name "b (1).bin" dir))))
            (romacs-browser-dialogs-tests--downloads
              (should (equal (romacs-browser-downloads-destination '(:name "b.bin")) (expand-file-name "b.bin" dir)))
              (cl-letf (((symbol-function 'message) #'ignore))
                (romacs-browser-downloads-update 1 (list :download 1 :status 'complete :path (expand-file-name "b.bin" dir))))
              ;; An ended download's file is free again.
              (should (equal (romacs-browser-downloads-destination '(:name "b.bin")) (expand-file-name "b.bin" dir))))))
      (delete-directory dir t))))

(ert-deftest romacs-browser-downloads-ask-before-replacing ()
  "Asked where to save, an existing file is taken only once the user says
to replace it; else the question is asked again."
  (let* ((dir (make-temp-file "romacs-browser-downloads" t))
         (old (expand-file-name "old.bin" dir))
         (romacs-browser-download-directory dir)
         (romacs-browser-download-prompt t)
         (romacs-browser-downloads--taken (make-hash-table :test #'equal))
         (chosen (list old old (expand-file-name "new.bin" dir)))
         (replace '(nil t)))
    (write-region "" nil old nil 'silent)
    (unwind-protect
        (cl-letf (((symbol-function 'read-file-name) (lambda (&rest _) (pop chosen)))
                  ((symbol-function 'y-or-n-p) (lambda (_) (pop replace))))
          (should (equal (romacs-browser-downloads-destination '(:name "old.bin")) old))
          (should (equal chosen (list (expand-file-name "new.bin" dir))))
          (should (equal (romacs-browser-downloads-destination '(:name "old.bin")) (expand-file-name "new.bin" dir))))
      (delete-directory dir t))))

(ert-deftest romacs-browser-downloads-are-recorded-and-said ()
  "A download's changes replace its record, newest first; its start and
end are said, its progress shows in the badge while it runs."
  (romacs-browser-dialogs-tests--downloads
    (let ((said nil))
      (cl-letf (((symbol-function 'message) (lambda (format &rest args) (push (apply #'format format args) said))))
        (romacs-browser-downloads-update 1 '(:download 4 :status progress :url "u" :path "/d/a.bin" :received 5 :total 10 :speed 1))
        (should (equal (substring-no-properties (romacs-browser-downloads-badge)) " ↓1 50%"))
        (romacs-browser-downloads-update 1 '(:download 4 :status progress :url "u" :path "/d/a.bin" :received 8 :total 10 :speed 1))
        (romacs-browser-downloads-update 1 '(:download 4 :status complete :url "u" :path "/d/a.bin" :received 10 :total 10 :speed 0))
        (should (= (length romacs-browser-downloads) 1))
        (should (eq (plist-get (car romacs-browser-downloads) :status) 'complete))
        (should (eql (plist-get (car romacs-browser-downloads) :page) 1))
        (should (equal (reverse said) '("Download: a.bin 50%" "Download: a.bin done")))
        (should (equal (romacs-browser-downloads-badge) ""))))))

(ert-deftest romacs-browser-dialogs-the-seam-end-to-end ()
  "On the stand-in helper: a page's confirm fails the call that raised it,
reaches the queue as a `prompt' event, and the refusal a session with no
user gives reaches the helper; a download's path does too, and its end
is recorded."
  (let* ((dir (make-temp-file "romacs-browser-dialogs" t))
         (cef (expand-file-name "cef" dir))
         (log (expand-file-name "requests" dir))
         (romacs-browser-helper-program romacs-browser-dialogs-tests--stub)
         (romacs-browser-cef-path (list cef))
         (romacs-browser-download-directory (expand-file-name "saved/" dir))
         (romacs-browser-download-prompt nil)
         (romacs-browser-downloads nil)
         (romacs-browser-downloads--by-id (make-hash-table))
         (romacs-browser-downloads--active (make-hash-table))
         (romacs-browser-downloads--taken (make-hash-table :test #'equal))
         (romacs-browser-dialogs--queue nil)
         (romacs-browser-dialogs--asking nil)
         (noninteractive t))
    (romacs-test-cef-runtime cef)
    (write-region log nil (expand-file-name "STUB-LOG" (romacs-test-cef-home cef)) nil 'silent)
    (romacs-browser-shutdown)
    (unwind-protect
        (let ((page (romacs-browser-open-page "about:blank")))
          (romacs-browser-wait-load page 30)
          (should-error (romacs-browser--call page "Stub.confirm" "{}" 10))
          (romacs--browser-dispatch)
          (should (eq (plist-get (cdar romacs-browser-dialogs--queue) :type) 'confirm))
          (romacs-browser-dialogs--next)
          (romacs-browser--call page "Stub.download" "{}" 10)
          (let ((deadline (+ (float-time) 10)))
            (while (and (not romacs-browser-downloads) (< (float-time) deadline))
              (romacs--browser-dispatch)
              (sleep-for 0.05)))
          (romacs-browser-dialogs--next)
          (should (eq (plist-get (car romacs-browser-downloads) :status) 'complete))
          (let ((deadline (+ (float-time) 10)) lines)
            (while (and (< (length lines) 2) (< (float-time) deadline))
              (sleep-for 0.05)
              (setq lines (and (file-exists-p log)
                               (with-temp-buffer (insert-file-contents log) (split-string (buffer-string) "\n" t)))))
            (should (member "answer 1 0" lines))
            (should (member (format "answer 2 1 %s" (expand-file-name "saved/data.bin" dir)) lines))))
      (when romacs-browser-dialogs--timer (cancel-timer romacs-browser-dialogs--timer))
      (romacs-browser-shutdown)
      (romacs-browser--take-events)
      (delete-directory dir t))))

(provide 'romacs-browser-dialogs-tests)
;;; romacs-browser-dialogs-tests.el ends here

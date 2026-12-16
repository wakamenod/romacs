;;; romacs-agent-board-tests.el --- The agent board -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>
(require 'ert)
(require 'cl-lib)
(require 'romacs-mcp)

;; Loading romacs-agent installs romacs-agent-tools: the endpoint's
;; registrations are left as they were.
(let ((romacs-mcp-call-function romacs-mcp-call-function)
      (romacs-mcp-tools (copy-alist romacs-mcp-tools)))
  (require 'romacs-agent)
  (let ((load-path (cons (file-name-directory load-file-name) load-path)))
  (require 'romacs-agent-test-stored))
(require 'romacs-agent-board)
  (require 'romacs-agent-menu)
  (require 'romacs-agent-watch))

(defvar romacs-agent-history-per-project)

(defun romacs-agent-board-tests--rows (&rest view)
  "Return the board rows for VIEW using fresh summaries of the test sessions."
  (romacs-agent-board-rows
   (let ((romacs-agent--summaries (make-hash-table :test #'equal)))
     (mapcar (lambda (session) (romacs-agent-summary (romacs-agent-id session)))
             (hash-table-values romacs-agent--sessions)))
   (plist-get view :history)
   view))

(defmacro romacs-agent-board-tests--with (&rest body)
  "BODY with a registry of its own, `mk' making a session in it (ID TITLE
STATE AGE &rest FIELDS), and `rows' the board's rows for a VIEW plist."
  (declare (indent 0))
  `(let ((romacs-agent--sessions (make-hash-table :test #'equal))
         (romacs-agent--children (make-hash-table :test #'equal))
         (romacs-agent-glyphs nil)
         (romacs-agent-event-functions nil)
         (romacs-agent-history-per-project 2)
         (now (float-time)))
     (cl-flet ((mk (id title state age &rest fields)
                 (let ((session (apply #'romacs-agent--make
                                       (append fields (list :id id :harness 'claude :provider "claude" :title title
                                                            :state state :cwd "/p/one/" :last-time (- now age))))))
                   (puthash id session romacs-agent--sessions)
                   (romacs-agent--index session)
                   session))
               (rows #'romacs-agent-board-tests--rows))
       ,@body)))

(defun romacs-agent-board-tests--ids (rows)
  (mapcar (lambda (row) (plist-get row :id)) rows))

(ert-deftest romacs-agent-board-ranks-then-newest ()
  (romacs-agent-board-tests--with
    (mk "old" "old" 'idle 900)
    (mk "new" "new" 'idle 10)
    (mk "busy" "busy" 'running 500)
    (mk "asks" "asks" 'waiting-approval 800 :driver-state '(:asks ("r")))
    (mk "done" "done" 'idle 700 :done-seq 3)
    (mk "far" "far" 'idle 5 :cwd "/p/two/")
    ;; Flat across all projects: urgent first, then newest first.
    (should (equal (romacs-agent-board-tests--ids (rows))
                   '("asks" "busy" "done" "far" "new" "old")))
    (should (equal (mapcar (lambda (row) (plist-get row :project)) (rows))
                   '("one" "one" "one" "two" "one" "one")))))

(ert-deftest romacs-agent-board-settled-has-its-own-section ()
  (romacs-agent-board-tests--with
    (mk "a" "a" 'idle 10 :done-seq 3 :settled-seq 3)
    (mk "b" "b" 'idle 20 :done-seq 3)
    (mk "child" "child" 'idle 30 :cwd "/p/worktree/" :options '(:parent "a")
        :settled-seq romacs-agent--inactive-settlement)
    (should (equal (romacs-agent-board-tests--ids (rows)) '("b")))
    (should (equal (romacs-agent-board-tests--ids (rows :settled t)) '("a")))
    (should (equal (romacs-agent-board-tests--ids (rows :settled t :words '("parent:a"))) '("child")))))

(ert-deftest romacs-agent-board-settled-parent-hides-children ()
  (romacs-agent-board-tests--with
    (mk "lead" "lead" 'idle 10 :done-seq 2 :settled-seq romacs-agent--inactive-settlement)
    (mk "done-w" "done worker" 'idle 5 :done-seq 2 :options '(:parent "lead"))
    (mk "live-w" "live worker" 'running 3 :options '(:parent "lead"))
    (should-not (rows))
    (should (equal (romacs-agent-board-tests--ids (rows :settled t)) '("lead")))
    (should (equal (romacs-agent-board-tests--ids (rows :words '("parent:lead"))) '("live-w" "done-w")))))

(ert-deftest romacs-agent-board-lists-only-roots-with-worker-rollup ()
  (romacs-agent-board-tests--with
    (mk "lead" "lead" 'idle 10)
    (mk "w1" "w1" 'idle 30 :done-seq 2 :options '(:parent "lead"))
    (mk "w2" "w2" 'idle 20 :done-seq 2 :options '(:parent "lead"))
    (let ((lead (car (rows))))
      (should (equal (romacs-agent-board-tests--ids (rows)) '("lead")))
      (should (equal (plist-get lead :children) '(completed completed)))
      (should (equal (substring-no-properties (romacs-agent-board-doing lead)) "2 completed"))
      (should (string-search "2 completed" (substring-no-properties (romacs-agent-board--line lead 80)))))
    (setf (romacs-agent-state (romacs-agent-get "w1")) 'running)
    (let ((lead (car (rows))))
      (should (equal (romacs-agent-board-tests--ids (rows)) '("lead")))
      (should (string-search "1 working" (substring-no-properties (romacs-agent-board-doing lead)))))))

(ert-deftest romacs-agent-board-filters-by-words ()
  (romacs-agent-board-tests--with
    (mk "a" "Fix the parser" 'idle 10)
    (mk "b" "Theme work" 'idle 20 :model "claude-opus-5-5")
    (mk "lead" "lead" 'idle 30)
    (mk "w" "write the docs" 'idle 40 :options '(:parent "lead"))
    (should (equal (romacs-agent-board-tests--ids (rows :words '("parser"))) '("a")))
    (should (equal (romacs-agent-board-tests--ids (rows :words '("opus" "theme"))) '("b")))
    (should-not (rows :words '("docs")))
    (should (equal (romacs-agent-board-tests--ids (rows :words '("parent:lead" "docs"))) '("w")))
    (should-not (rows :words '("nothing")))))

(ert-deftest romacs-agent-board-lists-transcripts-flat ()
  ;; Transcripts count as settled: the Settled view lists them flat with
  ;; project subtitles, capped until :all-history is set.
  (romacs-agent-board-tests--with
    (mk "a" "a" 'idle 10)
    (mk "s" "s" 'idle 20 :done-seq 3 :settled-seq 3)
    (let ((history (cons (list :path "/h/x" :title "x" :cwd "/p/three" :mtime now)
                         (cl-loop for i below 3
                                  collect (list :path (format "/h/%d" i) :title (format "t%d" i)
                                                :cwd "/p/one" :mtime (- now i))))))
      (should (equal (romacs-agent-board-tests--ids (rows :history history :settled t))
                     '("s" "/h/x" "/h/0" more)))
      (should (equal (romacs-agent-board-tests--ids (rows :history history :settled t :all-history t))
                     '("s" "/h/x" "/h/0" "/h/1" "/h/2")))
      (let ((active (rows :history history)))
        (should (equal (romacs-agent-board-tests--ids active) '("a")))))))

(ert-deftest romacs-agent-board-says-the-transcripts-are-being-read ()
  ;; Their first scan under way, none listed: one line in the Settled
  ;; section says so, never an empty section; once listed, or off it, none.
  (romacs-agent-board-tests--with
    (mk "a" "a" 'idle 10)
    (let ((last (car (last (rows :reading t :settled t)))))
      (should (eq (plist-get last :kind) 'reading))
      (should (string-match-p "Reading harness transcripts" (substring-no-properties (romacs-agent-board--line last 80)))))
    (should-not (cl-find 'reading (rows :reading t :settled t
                                        :history (list (list :path "/h/x" :title "x" :cwd "/p/one" :mtime now)))
                         :key (lambda (row) (plist-get row :kind))))
    (should-not (cl-find 'reading (rows :reading t) :key (lambda (row) (plist-get row :kind))))
    (should-not (cl-find 'reading (rows :settled t) :key (lambda (row) (plist-get row :kind))))))

(ert-deftest romacs-agent-board-a-line-says-project-provider-and-model ()
  (romacs-agent-board-tests--with
    (mk "a" "Port the theme" 'running 30 :model "claude-opus-5-5")
    (let* ((rendered (substring-no-properties (romacs-agent-board--line (car (rows)) 100)))
           (lines (split-string rendered "\n")))
      (should (= (length lines) 2))
      (should (= (string-width (car lines)) 100))
      (should (= (string-width (cadr lines)) 100))
      (should (string-match-p "\\` Working +Port the theme +now *\\'" (car lines)))
      (should (string-match-p "\\` +one · claude · opus-5-5 *\\'" (cadr lines))))))

(ert-deftest romacs-agent-board-project-subtitle-disambiguates-same-basenames ()
  (romacs-agent-board-tests--with
    (mk "a" "Alpha" 'idle 10 :cwd "/work/rust/romacs/")
    (mk "b" "Beta" 'idle 20 :cwd "/play/sandbox/romacs/")
    (mk "c" "Gamma" 'idle 30 :cwd "/home/u/dotfiles/")
    (let ((rendered (rows)))
      (should (equal (mapcar (lambda (row) (plist-get row :project)) rendered)
                     '("rust/romacs" "sandbox/romacs" "dotfiles")))
      (let* ((sub (cadr (split-string (romacs-agent-board--line (car rendered) 80) "\n")))
             (pos (string-search "rust/romacs" sub)))
        (should pos)
        (should (equal (get-text-property pos 'help-echo sub) "/work/rust/romacs"))))))

(ert-deftest romacs-agent-board-parent-drilldown-lists-children-flat ()
  (romacs-agent-board-tests--with
    (dotimes (i 5)
      (mk (format "c%02d" i) (format "link %d" i) 'idle (- 100 i)
          :options (and (> i 0) (list :parent (format "c%02d" (1- i))))))
    (should (equal (romacs-agent-board-tests--ids (rows)) '("c00")))
    (let* ((child-rows (rows :words '("parent:c03")))
           (lines (split-string (substring-no-properties (romacs-agent-board--line (car child-rows) 80)) "\n")))
      (should (equal (romacs-agent-board-tests--ids child-rows) '("c04")))
      (should (= (string-width (car lines)) 80))
      (should (string-search "link 4" (car lines))))))

(ert-deftest romacs-agent-board-a-thread-shows-in-its-own-section ()
  (romacs-agent-board-tests--with
    (mk "lead" "lead" 'idle 10)
    (mk "w" "w" 'idle 20 :done-seq 2 :settled-seq 2 :options '(:parent "lead"))
    (should-not (plist-get (car (rows)) :children))
    (should-not (rows :settled t))
    (setf (romacs-agent-settled-seq (romacs-agent-get "lead")) 0
          (romacs-agent-settled-seq (romacs-agent-get "w")) nil
          (romacs-agent-state (romacs-agent-get "w")) 'running)
    (should-not (rows))
    (should (equal (romacs-agent-board-tests--ids (rows :settled t)) '("lead")))))

(ert-deftest romacs-agent-board-a-filter-matches-history-and-threads ()
  (romacs-agent-board-tests--with
    (mk "a" "parser" 'idle 10)
    (let ((history (list (list :path "/h/x" :title "theme notes" :cwd "/p/three" :mtime now))))
      (should (equal (romacs-agent-board-tests--ids (rows :history history :words '("theme") :settled t))
                     '("/h/x")))
      (should-not (rows :history history :words '("theme")))
      (should-not (rows :history history :words '("nothing") :settled t)))))

(ert-deftest romacs-agent-board-a-narrow-board-names-project-and-model ()
  (romacs-agent-board-tests--with
    (mk "a" "Port the theme" 'running 30 :model "claude-opus-5-5")
    (let ((lines (split-string (substring-no-properties (romacs-agent-board--line (car (rows)) 48)) "\n")))
      (should (= (string-width (car lines)) 48))
      (should (= (string-width (cadr lines)) 48))
      (should (string-search "one · claude · opus" (cadr lines))))))

;;; Keys, on the board's buffer

(defmacro romacs-agent-board-tests--board (&rest body)
  "Run BODY on the 100-column flat board.
Record each chat shown in `shown' as (SESSION ACTION)."
  (declare (indent 0))
  `(let ((shown nil))
     (with-temp-buffer
       (romacs-agent-board-mode)
       (cl-letf (((symbol-function 'romacs-agent-show) (lambda (session &optional action _source) (push (list session action) shown)))
                 ((symbol-function 'romacs-list-columns) (lambda (_) 100)))
         (romacs-agent-board--redraw)
         ,@body))))

(defun romacs-agent-board-tests--at ()
  (plist-get (romacs-list-row) :id))

(ert-deftest romacs-agent-board-keys-move-and-settle ()
  (romacs-agent-board-tests--with
    (mk "a" "a" 'idle 10 :done-seq 3)
    (mk "b" "b" 'idle 20 :done-seq 4)
    (let ((dir (make-temp-file "romacs-board-" t)))
      (unwind-protect
          (progn
            (dolist (session (hash-table-values romacs-agent--sessions))
              (setf (romacs-agent-dir session) dir))
            (romacs-agent-board-tests--board
              ;; Shown anew, on the first thread; n and p skip subtitle, header, and banner.
              (should (equal (romacs-agent-board-tests--at) "a"))
              (romacs-list-previous 3)
              (should (equal (romacs-agent-board-tests--at) "a"))
              (romacs-list-next 1)
              (should (equal (romacs-agent-board-tests--at) "b"))
              (romacs-list-next 5)
              (should (equal (romacs-agent-board-tests--at) "b"))
              (romacs-list-previous 1)
              (should (equal (romacs-agent-board-tests--at) "a"))
              ;; s settles: it leaves the board.
              (romacs-agent-board-settle)
              (should (romacs-agent-settled-p (romacs-agent-get "a")))
              (should (equal (romacs-agent-board-tests--ids (romacs-list-shown-rows)) '("b")))
              ;; M-RET: the Settled section, where s brings it back.
              (romacs-agent-board-toggle-settled)
              (should (equal (romacs-agent-board-tests--ids (romacs-list-shown-rows)) '("a")))
              (should (equal (romacs-agent-board-tests--at) "a"))
              (romacs-agent-board-settle)
              (should-not (romacs-agent-settled-p (romacs-agent-get "a")))
              (romacs-agent-board-toggle-settled)
              ;; S: every finished thread at once.
              (let ((chat (romacs-agent-log-chat (romacs-agent-get "a") t)))
                (unwind-protect
                    (cl-letf (((symbol-function 'y-or-n-p) (lambda (_) t)))
                      (with-current-buffer chat
                        (romacs-agent-log--edit-draft (lambda () (goto-char (point-max)) (insert "batch draft"))))
                      (romacs-agent-board-settle-finished)
                      (should (buffer-live-p chat))
                      (should (equal "batch draft" (with-current-buffer chat (romacs-agent-log--draft-raw)))))
                  (when (buffer-live-p chat) (kill-buffer chat))))
              (should (romacs-agent-settled-p (romacs-agent-get "a")))
              (should (romacs-agent-settled-p (romacs-agent-get "b")))))
        (delete-directory dir t)))))

;; This editor's own sessions are one source whatever object holds it: a
;; reload of romacs-agent-log.el once made a second, and the board, still
;; on the first, never followed a change again.
(ert-deftest romacs-agent-board-follows-any-local-source ()
  (let ((romacs-agent-board-source (romacs-agent-log--local-source)) (refreshed 0))
    (cl-letf (((symbol-function 'romacs-agent-board--refresh) (lambda () (cl-incf refreshed))))
      (romacs-agent-board--local-refresh)
      (should (= refreshed 1)))
    (let ((before romacs-agent-log-local))
      (eval '(defvar romacs-agent-log-local (romacs-agent-log--local-source)) t)
      (should (eq romacs-agent-log-local before)))))

(ert-deftest romacs-agent-board-settle-holds-delegated-results ()
  (romacs-agent-board-tests--with
    (let* ((dir (make-temp-file "romacs-board-wake-" t))
           (lead (mk "lead" "Lead" 'idle 10 :dir dir))
           (worker (mk "worker" "Worker" 'running 5 :dir dir :options '(:parent "lead")))
           (romacs-agent-event-functions '(romacs-agent-tools--on-event))
           (romacs-agent-tools--pending (make-hash-table :test #'equal))
           (romacs-agent-tools--waking (make-hash-table :test #'equal))
           (schedule (symbol-function 'run-at-time))
           (timer nil) (delivered nil) (notices nil))
      (unwind-protect
          (progn
            (romacs-agent-ui--summarize-children lead)
            (romacs-agent-board-tests--board
              (cl-letf (((symbol-function 'run-at-time)
                         (lambda (delay repeat then &rest args)
                           (if (and (equal delay 0.5) (null repeat))
                               (setq timer then)
                             (apply schedule delay repeat then args))))
                        ((symbol-function 'message)
                         (lambda (template &rest args) (when template (push (apply #'format template args) notices))))
                        ((symbol-function 'romacs-agent-tools--deliver)
                         (lambda (_session text done &rest _) (push text delivered) (funcall done))))
                (should (equal (romacs-agent-board-tests--at) "lead"))
                (romacs-agent-tools--wake-soon lead)
                (romacs-agent-board-settle)
                (setf (romacs-agent-state worker) 'idle (romacs-agent-done-seq worker) 1
                      (romacs-agent-ends worker) '((1 "Work is ready." nil)))
                (romacs-agent-tools--wake worker)
                (should timer)
                (funcall (prog1 timer (setq timer nil)))
                (should-not delivered)
                (should (gethash "lead" romacs-agent-tools--pending))
                (should (cl-some (lambda (notice) (string-search "still at work" notice)) notices))
                (romacs-agent-board-toggle-settled)
                (should (equal (romacs-agent-board-tests--at) "lead"))
                (romacs-agent-board-settle)
                (should timer)
                (funcall timer)
                (should (string-search "Work is ready." (car delivered)))
                (should-not (gethash "lead" romacs-agent-tools--pending)))))
        (delete-directory dir t)))))

(ert-deftest romacs-agent-board-keys-open ()
  (romacs-agent-board-tests--with
    (let ((lead (mk "lead" "lead" 'idle 10)))
      (mk "w1" "worker 1" 'running 20 :options '(:parent "lead"))
      (mk "w2" "worker 2" 'idle 30 :done-seq 2 :options '(:parent "lead"))
      (romacs-agent-board-tests--board
        (should (equal (romacs-agent-board-tests--ids (romacs-list-shown-rows)) '("lead")))
        (romacs-agent-board-open)
        (should (equal shown (list (list lead '(display-buffer-same-window)))))))))

(ert-deftest romacs-agent-board-undo-settle-restores-single-and-batch ()
  (romacs-agent-board-tests--with
    (mk "a" "Alpha" 'idle 10 :done-seq 3 :seen-seq 3)
    (mk "b" "Beta" 'idle 20 :done-seq 4 :seen-seq 4)
    (mk "c" "Gamma" 'idle 30 :done-seq 5 :seen-seq 5)
    (let ((dir (make-temp-file "romacs-board-undo-" t))
          (notices nil))
      (unwind-protect
          (progn
            (dolist (session (hash-table-values romacs-agent--sessions))
              (setf (romacs-agent-dir session) dir))
            (romacs-agent-board-tests--board
              (cl-letf (((symbol-function 'message)
                         (lambda (fmt &rest args) (when fmt (push (substring-no-properties (apply #'format fmt args)) notices))))
                        ((symbol-function 'y-or-n-p) (lambda (_) t)))
                (should-error (romacs-agent-board-undo-settle) :type 'user-error)
                (romacs-agent-board-settle)
                (should (equal (car notices) "Settled (u to undo)"))
                (romacs-agent-board-settle)
                (should (equal (romacs-agent-board-tests--ids (romacs-list-shown-rows)) '("c")))
                (romacs-agent-board-undo-settle)
                (should-not (romacs-agent-settled-p (romacs-agent-get "b")))
                (should (equal (romacs-agent-board-tests--at) "b"))
                (romacs-agent-board-undo-settle)
                (should-not (romacs-agent-settled-p (romacs-agent-get "a")))
                (should (equal (romacs-agent-board-tests--ids (romacs-list-shown-rows)) '("a" "b" "c")))
                (romacs-agent-board-settle-finished)
                (should-not (romacs-list-shown-rows))
                (romacs-agent-board-undo-settle)
                (should (equal (romacs-agent-board-tests--ids (romacs-list-shown-rows)) '("a" "b" "c"))))))
        (delete-directory dir t)))))

(ert-deftest romacs-agent-board-keys-open-what-is-there ()
  (romacs-agent-board-tests--with
    (let ((a (mk "a" "a" 'idle 10)))
      (romacs-agent-board-tests--board
        ;; Opens the thread at point.
        (romacs-agent-board-open)
        (should (= (length shown) 1))
        ;; A thread no longer known: the board is drawn again.
        (remhash "a" romacs-agent--sessions)
        (should (equal (plist-get (romacs-list-row) :id) (romacs-agent-id a)))
        (should-error (romacs-agent-board-open) :type 'user-error)
        (should-not (romacs-list-shown-rows))
        (should (= (length shown) 1))))))

(ert-deftest romacs-agent-board-keys-approve ()
  (romacs-agent-board-tests--with
    (mk "tool" "tool" 'waiting-approval 10 :driver-state '(:asks ("r1")))
    (mk "ask" "ask" 'waiting-approval 20 :driver-state '(:asks ("q1") :questions ("q1")))
    (romacs-agent-board-tests--board
      (let ((answered nil))
        (cl-letf (((symbol-function 'romacs-agent-respond)
                   (lambda (session id allow &rest _) (push (list (romacs-agent-id session) id allow) answered))))
          (should (equal (romacs-agent-board-tests--at) "tool"))
          (romacs-agent-board-approve)
          (should (equal answered '(("tool" "r1" t))))
          ;; A question is answered in its chat.
          (romacs-list-next 1)
          (romacs-agent-board-approve)
          (should (= (length answered) 1))
          (should (= (length shown) 1)))))))

(ert-deftest romacs-agent-board-filter-matches-across-projects ()
  (romacs-agent-board-tests--with
    (mk "a" "Fix the parser" 'idle 10)
    (mk "b" "Theme work" 'idle 20)
    (mk "c" "Theme notes" 'idle 30 :cwd "/p/two/")
    (mk "d" "Parser notes" 'idle 40 :cwd "/p/three/")
    (romacs-agent-board-tests--board
      (cl-letf (((symbol-function 'read-from-minibuffer) (lambda (&rest _) "theme")))
        (romacs-agent-board-filter))
      (should (equal (romacs-agent-board-tests--ids (romacs-list-shown-rows))
                     '("b" "c")))
      ;; C-g puts the filter back as it was.
      (cl-letf (((symbol-function 'read-from-minibuffer) (lambda (&rest _) (signal 'quit nil))))
        (romacs-agent-board-filter))
      (should (equal romacs-agent-board--words '("theme"))))))

(ert-deftest romacs-agent-board-follows-sessions-only-while-shown ()
  (romacs-agent-board-tests--with
    (mk "a" "a" 'idle 10)
    (let ((drawn 0))
      (cl-letf (((symbol-function 'romacs-agent-board--render) (lambda (&rest _) (cl-incf drawn))))
        (cl-letf (((symbol-function 'romacs-agent-board--shown) #'ignore))
          (run-hooks 'romacs-agent-ui-changed-hook))
        (should (= drawn 0))
        (cl-letf (((symbol-function 'romacs-agent-board--shown) (lambda () (current-buffer))))
          (run-hooks 'romacs-agent-ui-changed-hook))
        (should (= drawn 1))))))

;;; Live cells, selection, header, and drawer

(ert-deftest romacs-agent-board-doing-and-time ()
  (romacs-agent-board-tests--with
    (mk "solo" "solo" 'running 5 :activity "mcp__romacs__romacs_eval" :turn-start (- now 75))
    (mk "lead" "lead" 'idle 10)
    (mk "w" "w" 'idle 20 :done-seq 2 :options '(:parent "lead"))
    (let ((solo (cl-find "solo" (rows) :key (lambda (r) (plist-get r :id)) :test #'equal))
          (lead (cl-find "lead" (rows) :key (lambda (r) (plist-get r :id)) :test #'equal)))
      (should (equal (substring-no-properties (romacs-agent-board-doing solo)) "romacs_eval"))
      (should (equal (substring-no-properties (romacs-agent-board-time solo)) "1m"))
      (should (equal (substring-no-properties (romacs-agent-board-doing lead)) "1 completed")))
    (mk "idle-lead" "idle lead" 'idle 30)
    (mk "iw1" "iw1" 'idle 40 :options '(:parent "idle-lead"))
    (mk "iw2" "iw2" 'idle 50 :options '(:parent "idle-lead"))
    (let ((romacs-agent-glyphs t))
      (let ((idle-lead (cl-find "idle-lead" (rows) :key (lambda (r) (plist-get r :id)) :test #'equal)))
        (should (equal (substring-no-properties (romacs-agent-board-doing idle-lead))
                       (concat (romacs-agent-glyph 'delegate) " 2")))))))

(ert-deftest romacs-agent-board-subtitle-context-threshold ()
  (romacs-agent-board-tests--with
    (mk "low" "Low ctx" 'idle 10 :context-used 59000 :context-window 100000)
    (mk "mid" "Mid ctx" 'idle 20 :context-used 60000 :context-window 100000)
    (mk "high" "High ctx" 'idle 30 :context-used 90000 :context-window 100000)
    (let ((by-id (lambda (id) (cl-find id (rows) :key (lambda (r) (plist-get r :id)) :test #'equal))))
      (should-not (romacs-agent-board-context (funcall by-id "low")))
      (should-not (string-search "59%" (substring-no-properties (romacs-agent-board--subtitle-text (funcall by-id "low")))))
      (let ((mid-ctx (romacs-agent-board-context (funcall by-id "mid")))
            (high-ctx (romacs-agent-board-context (funcall by-id "high"))))
        (should (equal (substring-no-properties mid-ctx) "60%"))
        (should (eq (get-text-property 0 'face mid-ctx) 'romacs-agent-board-meta))
        (should (string-search "60%" (substring-no-properties (romacs-agent-board--subtitle-text (funcall by-id "mid")))))
        (should (equal (substring-no-properties high-ctx) "90%"))
        (should (eq (get-text-property 0 'face high-ctx) 'warning))))))

(ert-deftest romacs-agent-board-glyph-card-layout-and-title-faces ()
  (romacs-agent-board-tests--with
    (let ((romacs-agent-glyphs t))
      (mk "ask" "Approve build" 'waiting-approval 10 :driver-state '(:asks ("r1")))
      (mk "done" "Unread finish" 'idle 20 :done-seq 2)
      (mk "seen" "Seen idle" 'idle 30 :done-seq 2 :seen-seq 2)
      (mk "archived" "Done todo" 'idle 40 :done-seq 2 :settled-seq 2)
      (let ((by-id (lambda (id &optional settled)
                     (cl-find id (rows :settled settled) :key (lambda (r) (plist-get r :id)) :test #'equal))))
        (should (eq (get-text-property 0 'face (romacs-agent-board-title (funcall by-id "ask"))) 'default))
        (should (eq (get-text-property 0 'face (romacs-agent-board-title (funcall by-id "done"))) 'romacs-agent-unread))
        (should (eq (get-text-property 0 'face (romacs-agent-board-title (funcall by-id "seen"))) 'romacs-agent-board-settled))
        (should (eq (get-text-property 0 'face (romacs-agent-board-title (funcall by-id "archived" t))) 'romacs-agent-board-settled))
        (let* ((ask-row (funcall by-id "ask"))
               (lines (split-string (substring-no-properties (romacs-agent-board--line ask-row 54)) "\n")))
          (should (string-prefix-p (concat (romacs-agent-glyph 'chip-you) " Approve build") (car lines)))
          (should (string-search "approval" (cadr lines))))
        (let ((archived-mark (romacs-agent-board-state (funcall by-id "archived" t))))
          (should (equal (substring-no-properties archived-mark) (romacs-agent-glyph 'board-settled)))
          (should (eq (get-text-property 0 'face archived-mark) 'romacs-agent-dim)))))))

(ert-deftest romacs-agent-board-footer-shows-settle-finished-count ()
  (romacs-agent-board-tests--with
    (mk "live" "Live" 'running 5)
    (mk "done1" "Done 1" 'idle 10 :done-seq 2)
    (mk "done2" "Done 2" 'idle 20 :done-seq 2)
    (romacs-agent-board-tests--board
      (let ((footer (substring-no-properties (romacs-agent-board--footer))))
        (should (string-search "S settle 2" footer)))
      (dolist (id '("done1" "done2"))
        (let ((s (romacs-agent-get id)))
          (setf (romacs-agent-state s) 'running)
          (romacs-agent--changed s)))
      (romacs-agent-board--redraw t)
      (let ((footer (substring-no-properties (romacs-agent-board--footer))))
        (should-not (string-search "S settle" footer))))))

(ert-deftest romacs-agent-board-activity-is-the-turn-s-last-tool ()
  (let ((session (romacs-agent--make :id "s" :harness 'claude :state 'idle))
        (romacs-agent-event-functions nil))
    (romacs-agent--raise session '(:type input :seq 1))
    (romacs-agent--raise session '(:type tool :state started :id "t1" :name "Read"))
    ;; A subagent's own tool is not the turn's.
    (romacs-agent--raise session '(:type tool :state started :id "t2" :name "Bash" :parent "t1"))
    (should (equal (romacs-agent-activity session) "Read"))
    (romacs-agent--raise session '(:type done :seq 2))
    (should-not (romacs-agent-activity session))))

(ert-deftest romacs-agent-board-cells-at-work-follow-the-clock ()
  (romacs-agent-board-tests--with
    (let ((session (mk "a" "a" 'running 5 :activity "Read" :turn-start (- now 5))))
      (mk "b" "b" 'idle 50)
      (romacs-agent-board-tests--board
        (let ((before (buffer-string)))
          (setq romacs-list--ticker (run-at-time 3600 nil #'ignore))
          (romacs-agent--raise session '(:type tool :state started :name "Bash"))
          (cl-letf (((symbol-function 'romacs-list-windows) (lambda (_) (list (selected-window)))))
            (romacs-list--tick (current-buffer)))
          (should (string-search "Bash" (buffer-string)))
          (should-not (string-search "Read" (buffer-string)))
          ;; Only the cells at work changed, each its own width.
          (should (= (length before) (length (buffer-string))))
          (should (equal (romacs-agent-board-tests--ids (romacs-list-shown-rows)) '("a" "b")))
          ;; Nothing at work: the clock stops.
          (setf (romacs-agent-state session) 'idle)
          (romacs-agent--changed session)
          (romacs-agent-board--redraw t)
          (cl-letf (((symbol-function 'romacs-list-windows) (lambda (_) (list (selected-window)))))
            (romacs-list--tick (current-buffer)))
          (should-not romacs-list--ticker))))))

(ert-deftest romacs-agent-board-highlights-both-lines-and-bar ()
  (romacs-agent-board-tests--with
    (mk "a" "Alpha" 'idle 10)
    (mk "b" "Beta" 'idle 20 :cwd "/p/two/")
    (romacs-agent-board-tests--board
      (romacs-list-highlight)
      (should (overlayp romacs-list--selection-ov))
      (should (eq (overlay-get romacs-list--selection-ov 'face) 'romacs-agent-board-row))
      (let ((span (buffer-substring-no-properties (overlay-start romacs-list--selection-ov)
                                                  (overlay-end romacs-list--selection-ov))))
        (should (string-search "Alpha" span))
        (should (string-search "one" span))
        (should-not (string-search "Beta" span)))
      (should (= (length romacs-list--bar-ovs) 2))
      ;; Moving next highlights both lines of Beta.
      (romacs-list-next 1)
      (romacs-list-highlight)
      (let ((span (buffer-substring-no-properties (overlay-start romacs-list--selection-ov)
                                                  (overlay-end romacs-list--selection-ov))))
        (should (string-search "Beta" span))
        (should (string-search "two" span))))))

(ert-deftest romacs-agent-board-empty-is-two-calm-lines-under-a-blank-one ()
  ;; Room under the rule, the state in the text's own colour, one quiet
  ;; line under it; the commands are the footer's alone.
  (romacs-agent-board-tests--with
    (ignore #'mk)
    (cl-letf (((symbol-function 'romacs-list-columns) (lambda (_) 36)))
      (romacs-agent-board-tests--board
        (let ((lines (split-string (buffer-substring-no-properties (point-min) (point-max)) "\n")))
          (should (equal (seq-take (cdr lines) 3) '("" " R⠀ All settled" "    No active sessions")))
          (goto-char (point-min))
          (search-forward "All settled")
          (should (eq (get-text-property (match-beginning 0) 'face) 'bold))
          (search-forward "No active")
          (should (eq (get-text-property (match-beginning 0) 'face) 'romacs-agent-dim))
          (should-not (cl-some (lambda (line) (string-search "new" line)) (cdr lines))))
        (let ((footer (substring-no-properties (romacs-agent-board--footer))))
          (should (string-search "q close" footer)))
        (romacs-animate-stop 'romacs-agent-board-mark)))))

(ert-deftest romacs-agent-board-starts-with-header-and-banner ()
  (romacs-agent-board-tests--with
    (let ((session (mk "a" "a" 'idle 10)))
      (romacs-agent-board-tests--board
        (dolist (state '(idle running))
          (setf (romacs-agent-state session) state)
          (romacs-agent--changed session)
          (romacs-agent-board--redraw t)
          (should (stringp header-line-format))
          (let ((header (substring-no-properties header-line-format)))
            (should (string-search "Agents" header))
            (should (string-search "1" header)))
          (goto-char (point-min))
          (should-not (romacs-list-row))
          (if (eq state 'idle)
              (should (equal (get-text-property (point) 'display) '(space :width 100 :rule hairline)))
            (should (equal-including-properties
                     (buffer-substring (point) (line-end-position))
                     (romacs-working-still 100 state)))))
        (setq romacs-agent-board--words '("a"))
        (romacs-agent-board--redraw)
        (should (string-search "/ a" (substring-no-properties header-line-format)))
        (let ((footer (substring-no-properties (romacs-agent-board--footer))))
          (should (string-search "s settle" footer))
          (should (string-search "M-RET settled" footer))
          (should (string-search "q close" footer)))
        ;; Settled view footer adapts to thread vs transcript and history toggle.
        (setq romacs-agent-board--words nil
              romacs-agent-board--settled t)
        (romacs-agent-settle-recorded (romacs-agent-id session))
        (cl-letf (((symbol-function 'romacs-agent-history-items)
                   (lambda (&rest _) (list (list :path "/tmp/t.jsonl" :id "t" :harness 'claude
                                                 :title "Old transcript" :cwd "/tmp/p/" :mtime 100)))))
          (romacs-agent-board--redraw t)
          (should (string-search "Settled" (substring-no-properties header-line-format)))
          (romacs-list-goto (romacs-agent-id session))
          (let ((footer (substring-no-properties (romacs-agent-board--footer))))
            (should (string-search "s restore" footer))
            (should (string-search "h all" footer)))
          (romacs-list-goto "/tmp/t.jsonl")
          (let ((footer (substring-no-properties (romacs-agent-board--footer))))
            (should-not (string-search "s restore" footer))
            (should (string-search "r resume" footer)))
          (setq romacs-agent-board--all-history t)
          (should (string-search "h recent" (substring-no-properties (romacs-agent-board--footer)))))))))

(ert-deftest romacs-agent-board-drawer-placement-and-toggle ()
  (require 'romacs-popup)
  (cl-letf (((symbol-function 'romacs-chrome-root-frame) (lambda (&rest _) (selected-frame)))
            ((symbol-function 'frame-internal-border-width) (lambda (_) 6))
            ((symbol-function 'frame-native-width) (lambda (_) 2000))
            ((symbol-function 'frame-char-width) (lambda (_) 10))
            ((symbol-function 'frame-char-height) (lambda (_) 24))
            ((symbol-function 'romacs-chrome-top) (lambda (&optional _) 0))
            ((symbol-function 'romacs-layer--bottom) (lambda (_) 1200)))
    (let ((left (romacs-layer--drawer 'left 500 12))
          (right (romacs-layer--drawer 'right 500 12)))
      ;; Flush left drawer: inset 6; top 6; height 1200 - 6 - 24 = 1170.
      (should (equal left '(6 6 500 1170)))
      ;; Flush right drawer: 2000 - 6 - 500 - 24 = 1470.
      (should (equal right '(1470 6 500 1170)))))
  ;; Calling `romacs-agents' while the drawer is visible dismisses it.
  (let ((dismissed nil) (shown nil))
    (cl-letf (((symbol-function 'romacs-popup-drawer-p) (lambda (_) t))
              ((symbol-function 'romacs-popup-dismiss) (lambda (buf) (setq dismissed buf)))
              ((symbol-function 'romacs-agent-board--show) (lambda () (setq shown t))))
      (romacs-agents)
      (should (equal dismissed romacs-agent-board--name))
      (should-not shown))))

;;; In a window

(ert-deftest romacs-agent-board-shows-in-the-selected-window ()
  ;; In batch / window display mode, opens in the selected window and preserves point & start.
  (romacs-agent-board-tests--with
    (dotimes (i 40) (mk (format "s%02d" i) (format "thread %d" i) 'idle (* 10 (1+ i))))
    (cl-letf (((symbol-function 'romacs-agent-know-sessions) #'ignore)
              ((symbol-function 'romacs-agent-history-list) #'ignore)
              ((symbol-function 'romacs-agent-history-items) #'ignore))
      (save-window-excursion
        (delete-other-windows)
        (unwind-protect
            (progn
              (romacs-agents)
              (should (eq (window-buffer) (get-buffer "*romacs-agents*")))
              (should (derived-mode-p 'romacs-agent-board-mode))
              (should (= romacs-list--width (1- (window-body-width))))
              (romacs-list-next 30)
              (set-window-start nil (save-excursion (romacs-list-previous 5) (point)))
              (let ((at (plist-get (romacs-list-row) :id))
                    (start (save-excursion (goto-char (window-start)) (plist-get (romacs-list-row) :id))))
                ;; A newer thread lands above both.
                (mk "new" "new" 'idle 1)
                (romacs-agent-board--refresh)
                (should (romacs-list--find "new"))
                (should (equal (plist-get (romacs-list-row) :id) at))
                (should (equal (save-excursion (goto-char (window-start)) (plist-get (romacs-list-row) :id))
                               start))))
          (kill-buffer "*romacs-agents*"))))))

(ert-deftest romacs-agent-board-window-hooks-leave-another-buffer-alone ()
  ;; A window that showed the board and now shows another buffer runs the
  ;; board's window hooks: that buffer is never drawn into.
  (romacs-agent-board-tests--with
    (mk "a" "a" 'idle 10)
    (save-window-excursion
      (with-temp-buffer
        (insert "the user's text")
        (let ((other (current-buffer)))
          (set-window-buffer (selected-window) other)
          (romacs-list--shown-in (selected-window))
          (romacs-list--resized (selected-window))
          (should (equal (with-current-buffer other (buffer-string)) "the user's text")))))))

(ert-deftest romacs-agent-board-filter-reuses-the-listing ()
  (romacs-agent-board-tests--with
    (mk "one" "alpha" 'idle 1)
    (mk "two" "beta" 'idle 2)
    (let ((summary (symbol-function 'romacs-agent-summary))
          (listings 0) (archives 0))
      (cl-letf (((symbol-function 'romacs-agent-summary)
                 (lambda (id &rest args)
                   (unless id (cl-incf listings))
                   (apply summary id args)))
                ((symbol-function 'romacs-agent-board-source-history)
                 (lambda (_) (cl-incf archives) nil)))
        (with-temp-buffer
          (romacs-agent-board-mode)
          (romacs-agent-board--redraw)
          (dolist (word '("a" "al" "alpha"))
            (setq romacs-agent-board--words (list word))
            (romacs-agent-board--redraw))
          (should (romacs-list--find "one"))
          (should-not (romacs-list--find "two"))
          (should (= listings archives 1)))))))

;;; A job watched by a delegated session

(defun romacs-agent-board-tests--flush-worker-rows ()
  "Run the pending UI batches, including propagation to ancestors."
  (while romacs-agent-ui--children-timer
    (cancel-timer romacs-agent-ui--children-timer)
    (romacs-agent-ui--children-flush)))

(defun romacs-agent-board-tests--activity (session)
  (romacs-agent-log-activity-lines (romacs-agent-children-rows session) 120))

(defun romacs-agent-board-tests--activity-rows (text)
  "Return the rendered thread IDs and their lines in TEXT."
  (cl-loop for line in (split-string text "\n" t)
           for at = (text-property-not-all 0 (length line) 'romacs-agent-log-delegated-thread nil line)
           when at collect (cons (get-text-property at 'romacs-agent-log-delegated-thread line) line)))

(defun romacs-agent-board-tests--thread-rows (session)
  "Return the all-threads menu rows for SESSION's chat."
  (with-temp-buffer
    (setq-local romacs-agent-log--session-id (romacs-agent-id session))
    (romacs-agent-menu--thread-rows)))

(defun romacs-agent-board-tests--thread-states (rows)
  "Return the thread IDs and states in menu ROWS."
  (mapcar (lambda (row) (list (plist-get row :id) (plist-get row :key))) rows))

(defmacro romacs-agent-board-tests--watch-tree (&rest body)
  "Run BODY with lead, lane and writer sessions and a private watch store."
  (declare (indent 0))
  `(romacs-agent-board-tests--with
     (let* ((root (make-temp-file "romacs-board-watch-" t))
            (lead (mk "lead" "Lead" 'idle 3))
            (lane (mk "lane" "Lane" 'idle 2 :options '(:parent "lead")))
            (writer (mk "writer" "Writer" 'idle 1 :dir root :options '(:parent "lane")))
            (romacs-agent-watch--watches (make-hash-table :test #'equal))
            (romacs-agent-watch--timer nil)
            (romacs-agent-ui--announced (make-hash-table :test #'eq))
            (romacs-agent-ui--children-changed (make-hash-table :test #'eq))
            (romacs-agent-ui--children-timer nil)
            (romacs-agent-event-functions '(romacs-agent-ui--on-event)))
       (cl-letf (((symbol-function 'romacs-agent--state-root) (lambda () root))
                 ((symbol-function 'romacs-agent-tools--caller) (lambda () "writer"))
                 ((symbol-function 'romacs-agent-watch--output)
                  (lambda (_program _args then)
                    (funcall then "Id=build-check.service\nActiveState=active\nInvocationID=invocation\n" 0))))
         (unwind-protect
             (progn
               (mapc #'romacs-agent-ui--children-changed (list writer lane lead))
               (romacs-agent-board-tests--flush-worker-rows)
               (let* ((deferred (romacs-agent-watch--watch (romacs-mcp--object "unit" "build-check.service")))
                      (reply (car (funcall (nth 1 deferred)))))
                 (should (equal (gethash "watching" reply) ["build-check.service"])))
               (romacs-agent-board-tests--flush-worker-rows)
               ,@body)
           (when romacs-agent-ui--children-timer (cancel-timer romacs-agent-ui--children-timer))
           (when romacs-agent-watch--timer (cancel-timer romacs-agent-watch--timer))
           (delete-directory root t))))))

(ert-deftest romacs-agent-board-watch-keeps-a-lane-visible-in-activity ()
  (romacs-agent-board-tests--watch-tree
    (should (string-match-p "Lane[^\n]*Workers"
                            (romacs-agent-board-tests--activity lead)))
    (let ((line (cdr (assoc "writer" (romacs-agent-board-tests--activity-rows
                                     (romacs-agent-board-tests--activity lane))))))
      (should (string-match-p "Writer.*waiting: a job" line))
      (should-not (string-search "build-check.service" line))
      (should (string-search "build-check.service" (get-text-property 0 'help-echo line))))
    (should (equal (romacs-agent-board-tests--ids (rows))
                   '("lead")))
    (should (equal (plist-get (car (rows)) :children) '(waiting)))))

(ert-deftest romacs-agent-board-watch-end-moves-idle-threads-out-of-activity ()
  (romacs-agent-board-tests--watch-tree
    (let ((before (mapcar #'romacs-agent-ui--state-key (list lead lane)))
          (watch (car (gethash "writer" romacs-agent-watch--watches))))
      (cl-letf (((symbol-function 'romacs-agent-watch--output)
                 (lambda (_program _args then)
                   (funcall then "Id=build-check.service\nActiveState=inactive\nInvocationID=invocation\n" 0)))
                ((symbol-function 'romacs-agent-tools--tell) #'ignore))
        (should watch)
        (romacs-agent-watch--tick))
      (romacs-agent-board-tests--flush-worker-rows)
      (should-not (gethash "writer" romacs-agent-watch--watches))
      (should (equal (list before (mapcar #'romacs-agent-ui--state-key (list lead lane writer)))
                     '((waiting waiting) (idle idle idle))))
      (dolist (parent (list (list lead "lane" "Lane") (list lane "writer" "Writer")))
        (pcase-let* ((`(,session ,id ,title) parent)
                     (menu (romacs-agent-board-tests--thread-rows session)))
          (should (equal (romacs-agent-board-tests--thread-states menu) (list (list id 'idle))))
          (should (string-search (concat title "  Idle") (romacs-agent-menu--thread-line (car menu))))
          (should (equal (romacs-agent-board-tests--activity session) "")))))))

(ert-deftest romacs-agent-board-watch-and-live-child-both-show ()
  (romacs-agent-board-tests--watch-tree
    (let ((worker (mk "worker" "Worker" 'starting 0 :options '(:parent "writer"))))
      (setf (romacs-agent-state worker) 'running)
      (romacs-agent-ui--on-event worker '(:type run))
      (romacs-agent-board-tests--flush-worker-rows)
      (should (string-match-p "Worker[^\n]*Working"
                              (romacs-agent-board-tests--activity writer)))
      (should (string-match-p "Writer[^\n]*waiting: a job"
                              (romacs-agent-board-tests--activity lane))))))

;;; Delegated threads in chat

(ert-deftest romacs-agent-board-activity-hides-a-thread-when-settled ()
  (romacs-agent-board-tests--with
    (let ((lead (mk "lead" "Lead" 'idle 0))
          (done (mk "done" "Review" 'running 1 :options '(:parent "lead"))))
      (mk "idle" "Standby" 'idle 2 :options '(:parent "lead"))
      (romacs-agent-ui--summarize-children lead)
      (should (equal (mapcar #'car (romacs-agent-board-tests--activity-rows
                                   (romacs-agent-board-tests--activity lead)))
                     '("done")))
      (setf (romacs-agent-state done) 'idle
            (romacs-agent-done-seq done) 2
            (romacs-agent-settled-seq done) 2)
      (romacs-agent-ui--summarize-children lead)
      (should (equal (romacs-agent-board-tests--activity lead) ""))
      (let ((menu (romacs-agent-board-tests--thread-rows lead)))
        (should (equal (romacs-agent-board-tests--thread-states menu)
                       '(("idle" idle) ("done" completed))))))))

(ert-deftest romacs-agent-board-activity-lists-live-work-and-menu-keeps-inactive-outcomes ()
  (romacs-agent-board-tests--with
    (let ((lead (mk "lead" "Lead" 'idle 0)))
      (mk "idle" "Standby" 'idle 1 :options '(:parent "lead"))
      (mk "done" "Review" 'idle 2 :done-seq 2 :settled-seq 2 :options '(:parent "lead"))
      (mk "failure" "Build" 'idle 3 :done-seq 2 :failed t :options '(:parent "lead"))
      (mk "busy" "Check" 'running 10 :options '(:parent "lead"))
      (romacs-agent-ui--summarize-children lead)
      (let* ((rows (romacs-agent-board-tests--activity-rows (romacs-agent-board-tests--activity lead)))
             (busy (cdar rows))
             (menu (romacs-agent-board-tests--thread-rows lead))
             (done (seq-find (lambda (row) (equal (plist-get row :id) "done")) menu))
             (failure (seq-find (lambda (row) (equal (plist-get row :id) "failure")) menu)))
        (should (equal (mapcar #'car rows) '("busy")))
        (should (string-match-p "\\_<Working\\_>" busy))
        (should (text-property-not-all 0 (length busy) 'romacs-agent-worker nil busy))
        (should (equal (romacs-agent-board-tests--thread-states menu)
                       '(("failure" failed) ("busy" working) ("idle" idle) ("done" completed))))
        (should (equal (romacs-agent-menu--thread-line done)
                       (concat (romacs-agent-glyph 'completed) " Review  Done  done")))
        (should (equal (romacs-agent-menu--thread-line failure)
                       (concat (romacs-agent-glyph 'failure) " Build  Failed  failure")))))))

(ert-deftest romacs-agent-board-activity-shows-live-threads-without-overflow ()
  (romacs-agent-board-tests--with
    (let ((lead (mk "lead" "Lead" 'idle 0)))
      (dotimes (i 4)
        (mk (format "idle-%d" i) (format "Standby %d" i) 'idle i :options '(:parent "lead")))
      (mk "done" "Review" 'idle 5 :done-seq 2 :settled-seq 2 :options '(:parent "lead"))
      (mk "failure" "Build" 'idle 6 :done-seq 2 :failed t :options '(:parent "lead"))
      (mk "busy" "Check" 'running 10 :options '(:parent "lead"))
      (romacs-agent-ui--summarize-children lead)
      (let ((text (romacs-agent-board-tests--activity lead)))
        (should (equal (car (split-string text "\n" t)) "Threads (1)"))
        (should (equal (mapcar #'car (romacs-agent-board-tests--activity-rows text)) '("busy")))
        (should (= (length (split-string text "\n" t)) 2))
        (should-not (string-match-p "\\+[0-9]+ more\\_>" text))))))

(ert-deftest romacs-agent-board-activity-leaves-header-worker-counts-alone ()
  (romacs-agent-board-tests--with
    (let ((lead (mk "lead" "Lead" 'idle 0)))
      (mk "busy" "Check" 'running 10 :options '(:parent "lead"))
      (mk "idle" "Standby" 'idle 1 :options '(:parent "lead"))
      (mk "done" "Review" 'idle 2 :done-seq 2 :options '(:parent "lead"))
      (mk "failure" "Build" 'idle 3 :done-seq 2 :failed t :options '(:parent "lead"))
      (romacs-agent-ui--summarize-children lead)
      (let* ((rows (romacs-agent-children-rows lead))
             (summary (romacs-agent-ui--workers-summary rows)))
        (should (equal (substring-no-properties summary) "1 failed · 1 threads live"))
        (should (equal (mapcar #'car (romacs-agent-board-tests--activity-rows
                                     (romacs-agent-board-tests--activity lead)))
                       '("busy")))
        (should (equal (romacs-agent-board-tests--thread-states (romacs-agent-board-tests--thread-rows lead))
                       '(("failure" failed) ("busy" working) ("idle" idle) ("done" idle))))))))

(ert-deftest romacs-agent-board-activity-and-menu-show-the-same-threads-in-order ()
  (romacs-agent-board-tests--with
    (let ((lead (mk "lead" "Lead" 'idle 0))
          (lane (mk "lane" "Lane" 'idle 2 :options '(:parent "lead"))))
      (mk "idle" "Standby" 'idle 1 :options '(:parent "lead"))
      (mk "busy" "Check" 'running 3 :options '(:parent "lead"))
      (mk "nested" "Builder" 'running 4 :options '(:parent "lane"))
      (romacs-agent-ui--summarize-children lane)
      (romacs-agent-ui--summarize-children lead)
      (with-temp-buffer
        (setq-local romacs-agent-log--session lead)
        (setq-local romacs-agent-log--session-id (romacs-agent-id lead))
        (let ((panel (mapcar #'car (romacs-agent-board-tests--activity-rows
                                   (romacs-agent-board-tests--activity lead))))
              (menu (cl-loop for i below 9
                             while (romacs-agent-menu--worker-label i)
                             collect (aref (romacs-agent-menu--slots) i))))
          (should (equal menu panel))
          (should (equal panel '("busy" "lane")))
          (should (equal (romacs-agent-board-tests--thread-states (romacs-agent-menu--thread-rows))
                         '(("busy" working) ("lane" waiting) ("idle" idle)))))))))

(defmacro romacs-agent-board-tests--with-store (&rest body)
  "Run BODY with a private SQLite store and worker refresh batch."
  (declare (indent 0))
  `(romacs-agent-board-tests--with
     (let* ((root (make-temp-file "romacs-thread-store-" t))
            (romacs-agent-store--db nil)
            (romacs-agent-ui--unloaded-waiting (make-hash-table :test #'equal))
            (romacs-agent-ui--announced (make-hash-table :test #'eq))
            (romacs-agent-ui--children-changed (make-hash-table :test #'eq))
            (romacs-agent-ui--children-timer nil)
            (romacs-agent-event-functions '(romacs-agent-ui--on-event)))
       (cl-letf (((symbol-function 'romacs-agent--state-root) (lambda () root)))
         (unwind-protect (progn ,@body)
           (when romacs-agent-ui--children-timer (cancel-timer romacs-agent-ui--children-timer))
           (when (cdr romacs-agent-store--db) (sqlite-close (cdr romacs-agent-store--db)))
           (delete-directory root t))))))

(ert-deftest romacs-agent-board-round-two-reopened-chat-includes-stored-children ()
  (romacs-agent-board-tests--with-store
    (let ((lead (mk "lead" "Lead" 'idle 0 :dir root)))
      (dotimes (i 4)
        (let* ((id (format "stored-%d" i))
               (child (mk id id 'idle i :dir (expand-file-name id root) :done-seq 2 :options '(:parent "lead"))))
          (romacs-agent-test-write-row child)
          (remhash id romacs-agent--sessions)))
      (let* ((romacs-agent-log--chats (make-hash-table :test #'equal))
             (chat (romacs-agent-log-chat lead)))
        (unwind-protect
            (with-current-buffer chat
              (should (equal (romacs-agent-board-tests--thread-states (romacs-agent-menu--thread-rows))
                             '(("stored-0" idle) ("stored-1" idle) ("stored-2" idle) ("stored-3" idle))))
              (should-not (romacs-agent-menu--workers))
              (should (equal (romacs-agent-board-tests--activity lead) "")))
          (kill-buffer chat))))))

(ert-deftest romacs-agent-board-round-two-watch-crosses-unloaded-ancestors ()
  (romacs-agent-board-tests--with-store
    (let* ((lead (mk "lead" "Lead" 'detached 0 :dir (expand-file-name "lead" root)))
           (middle (mk "middle" "Middle" 'detached 1 :dir (expand-file-name "middle" root) :options '(:parent "lead")))
           (lane (mk "lane" "Lane" 'detached 2 :dir (expand-file-name "lane" root) :options '(:parent "middle")))
           (writer (mk "writer" "Writer" 'idle 3 :dir (expand-file-name "writer" root) :options '(:parent "lane")))
           (romacs-agent-watch--watches (make-hash-table :test #'equal))
           (romacs-agent-watch--timer nil))
      (make-directory (romacs-agent-dir writer))
      (dolist (parent (list middle lane))
        (romacs-agent-test-write-row parent)
        (remhash (romacs-agent-id parent) romacs-agent--sessions))
      (romacs-agent--write-json (romacs-agent-watch--file writer)
                               (vector (romacs-mcp--object "unit" "check.service")))
      (unwind-protect
          (progn
            (romacs-agent-watch--restore)
            (romacs-agent-board-tests--flush-worker-rows)
            (should (eq (romacs-agent-ui--state-key lead) 'waiting))
            (should (equal (romacs-agent-board-tests--ids
                            (romacs-agent-board-rows (romacs-agent-summary nil) nil nil))
                           '("lead")))
            (should (equal (romacs-agent-board-tests--ids
                            (romacs-agent-board-rows (romacs-agent-summary nil) nil '(:words ("parent:lane"))))
                           '("writer")))
            (romacs-agent-watch--forget "writer" (gethash "writer" romacs-agent-watch--watches))
            (romacs-agent-board-tests--flush-worker-rows)
            (should (eq (romacs-agent-ui--state-key lead) 'detached)))
        (when romacs-agent-watch--timer (cancel-timer romacs-agent-watch--timer))))))

(ert-deftest romacs-agent-board-round-two-stop-retires-watches ()
  (romacs-agent-board-tests--watch-tree
    (let ((watch (car (gethash "writer" romacs-agent-watch--watches))) told)
      (romacs-agent-stop writer t)
      (should (equal (romacs-agent-watch-unit writer) "build-check.service"))
      (romacs-agent-stop writer)
      (romacs-agent-board-tests--flush-worker-rows)
      (cl-letf (((symbol-function 'romacs-agent-tools--tell) (lambda (&rest _) (setq told t))))
        (romacs-agent-watch--report "writer" watch))
      (should-not told)
      (should-not (gethash "writer" romacs-agent-watch--watches))
      (should-not (file-exists-p (romacs-agent-watch--file writer)))
      (should (equal (mapcar #'romacs-agent-ui--state-key (list lead lane writer)) '(idle idle ended))))))

(ert-deftest romacs-agent-board-failed-retirement-keeps-the-active-watch ()
  (romacs-agent-board-tests--watch-tree
    (let ((file (romacs-agent-watch--file writer))
          (delete (symbol-function 'delete-file)))
      (cl-letf (((symbol-function 'delete-file)
                 (lambda (name &rest args)
                   (if (equal name file) (signal 'file-error (list "Read-only" name))
                     (apply delete name args)))))
        (should-error (romacs-agent-watch--watch
                       (romacs-mcp--object "unit" "build-check.service" "stop" t))
                      :type 'file-error))
      (romacs-agent-board-tests--flush-worker-rows)
      (should (equal (mapcar #'romacs-agent-ui--state-key (list lead lane writer))
                     '(waiting waiting watching)))
      (should romacs-agent-watch--timer)
      (clrhash romacs-agent-watch--watches)
      (romacs-agent-watch--restore)
      (should (equal (romacs-agent-watch-unit writer) "build-check.service"))
      (romacs-agent-watch--watch (romacs-mcp--object "unit" "build-check.service" "stop" t))
      (should-not (file-exists-p file)))))

(ert-deftest romacs-agent-board-relaunch-without-unit-keeps-the-watch ()
  (romacs-agent-board-tests--watch-tree
    (let (continued)
      (should-not (romacs-agent-unit writer))
      (romacs-agent--stop-then writer (lambda () (setq continued t)))
      (should continued)
      (should (equal (romacs-agent-watch-unit writer) "build-check.service"))
      (should (file-exists-p (romacs-agent-watch--file writer))))))

(ert-deftest romacs-agent-board-settling-a-stored-child-refreshes-chat-rows ()
  (romacs-agent-board-tests--with-store
    (let* ((lead (mk "lead" "Lead" 'idle 0 :dir root))
           (dir (expand-file-name "stored" root))
           (child (mk "stored" "Stored" 'idle 1 :dir dir :done-seq 2 :options '(:parent "lead"))))
      (romacs-agent-test-write-row child)
      (remhash "stored" romacs-agent--sessions)
      (romacs-agent-ui--summarize-children lead)
      (should (equal (romacs-agent-board-tests--thread-states (romacs-agent-board-tests--thread-rows lead))
                     '(("stored" idle))))
      (should (equal (romacs-agent-board-tests--activity lead) ""))
      (should (romacs-agent-settle-recorded "stored"))
      (romacs-agent-board-tests--flush-worker-rows)
      (should (romacs-agent-settled-p (romacs-agent-index-session "stored")))
      (should (equal (romacs-agent-board-tests--thread-states (romacs-agent-board-tests--thread-rows lead))
                     '(("stored" completed))))
      (should (equal (romacs-agent-board-tests--activity lead) ""))
      (should-not (romacs-agent-loaded "stored")))))

(ert-deftest romacs-agent-board-chat-settle-settles-and-closes ()
  ;; Settling from the chat menu: the chat's thread settles, its chat goes, and a delegated
  ;; task still at work is said.
  (romacs-agent-board-tests--with-store
    (let* ((lead (mk "lead" "Lead" 'idle 0 :dir root))
           (romacs-agent-log--chats (make-hash-table :test #'equal))
           (said nil))
      (mk "busy" "Check" 'running 3 :options '(:parent "lead"))
      (romacs-agent-ui--summarize-children lead)
      (let ((chat (romacs-agent-log-chat lead)))
        (cl-letf (((symbol-function 'message) (lambda (&rest args) (setq said (apply #'format-message args)))))
          (with-current-buffer chat (romacs-agent-chat-settle)))
        (should-not (buffer-live-p chat))
        (should (romacs-agent-settled-p lead))
        (should (string-match-p "still at work" said))))))

(ert-deftest romacs-agent-board-stored-failure-keeps-its-outcome-in-chat ()
  (romacs-agent-board-tests--with-store
    (let ((lead (mk "lead" "Lead" 'idle 0 :dir root))
          (child (mk "failed" "Build" 'idle 1 :dir (expand-file-name "failed" root) :done-seq 2 :failed t :options '(:parent "lead"))))
      (romacs-agent-test-write-row child)
      (remhash "failed" romacs-agent--sessions)
      (romacs-agent-ui--summarize-children lead)
      (should (equal (romacs-agent-board-tests--activity lead) ""))
      (let* ((menu (romacs-agent-board-tests--thread-rows lead))
             (line (romacs-agent-menu--thread-line (car menu))))
        (should (equal (romacs-agent-board-tests--thread-states menu) '(("failed" failed))))
        (should (equal line "✗ Build  Failed  failed"))))))

(ert-deftest romacs-agent-board-settle-closes-open-chats ()
  (romacs-agent-board-tests--with-store
    (let ((romacs-agent-log--chats (make-hash-table :test #'equal))
          (a (mk "a" "First" 'idle 2 :dir (expand-file-name "a" root)))
          (b (mk "b" "Second" 'idle 1 :dir (expand-file-name "b" root)))
          (c (mk "c" "Working" 'running 3 :dir (expand-file-name "c" root))))
      (let ((chat-a (romacs-agent-log-chat a))
            (chat-b (romacs-agent-log-chat b))
            (chat-c (romacs-agent-log-chat c)))
        (unwind-protect
            (with-temp-buffer
              (romacs-agent-board-mode)
              (romacs-agent-board--render (current-buffer))
              (romacs-list-goto "a")
              (romacs-agent-board-settle)
              (should (romacs-agent-settled-p a))
              (should-not (buffer-live-p chat-a))
              (should-not (gethash "a" romacs-agent-log--chats))
              (should (buffer-live-p chat-b))
              (should (buffer-live-p chat-c))
              (cl-letf (((symbol-function 'y-or-n-p) #'always))
                (romacs-agent-board-settle-finished))
              (should (romacs-agent-settled-p b))
              (should-not (buffer-live-p chat-b))
              (should-not (gethash "b" romacs-agent-log--chats))
              (should (buffer-live-p chat-c)))
          (dolist (buf (list chat-a chat-b chat-c))
            (when (buffer-live-p buf) (kill-buffer buf))))))))

(provide 'romacs-agent-board-tests)
;;; romacs-agent-board-tests.el ends here

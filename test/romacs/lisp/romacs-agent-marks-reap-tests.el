;;; romacs-agent-marks-reap-tests.el --- Marks heal, old stores asked once, settled hosts reaped -*- lexical-binding: t; -*-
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
  (require 'romacs-agent-tools)
  (require 'romacs-agent-watch))
(require 'romacs-agent-test-stored)

(defconst romacs-agent-marks-reap-tests--a "aaaaaaaa-0000-4000-8000-000000000001")
(defconst romacs-agent-marks-reap-tests--b "bbbbbbbb-0000-4000-8000-000000000002")
(defconst romacs-agent-marks-reap-tests--c "cccccccc-0000-4000-8000-000000000003")

(defmacro romacs-agent-marks-reap-tests--with (&rest body)
  "BODY in private state and runtime roots, every agents table its own.
`systemctl' collects each systemctl call's arguments, `loaded' each
session loaded (none may be), `scheduled' each reaper started, `working'
says a shell runs among a host's processes, and `children' are processes
to end after."
  (declare (indent 0))
  `(let* ((root (make-temp-file "romacs-marks-reap-" t))
          (process-environment (append (list (concat "XDG_STATE_HOME=" root "/state")
                                             (concat "XDG_RUNTIME_DIR=" root "/run"))
                                       process-environment))
          (romacs-agent--sessions (make-hash-table :test #'equal))
          (romacs-agent--quiet (make-hash-table :test #'equal))
          (romacs-agent--settled-live (make-hash-table :test #'equal))
          (romacs-agent--quiet-timer nil)
          (romacs-agent-tools--reaper nil)
          (romacs-agent-tools--pending (make-hash-table :test #'equal))
          (romacs-agent-reap-after nil) (romacs-agent-sleep-after nil)
          (romacs-agent-store--db nil) (romacs-agent-store--id-sets nil)
          (romacs-agent-watch--watches (make-hash-table :test #'equal))
          (romacs-agent-watch--timer nil)
          (real-call-process (symbol-function 'call-process))
          (systemctl nil) (loaded nil) (scheduled nil) (working nil) (children nil))
     (make-directory (romacs-agent--state-root) t)
     (cl-letf (((symbol-function 'romacs-agent-load-session) (lambda (id) (push id loaded) nil))
               ((symbol-function 'call-process)
                (lambda (program &rest args)
                  (if (equal program "systemctl") (progn (push (nthcdr 3 args) systemctl) 0)
                    (apply real-call-process program args))))
               ((symbol-function 'run-at-time)
                (lambda (_delay repeat function &rest _)
                  (when (eq function #'romacs-agent-tools--reap-sweep) (push repeat scheduled))
                  (timer-create)))
               ((symbol-function 'romacs-agent-tools--working-p) (lambda (_s) working)))
       (unwind-protect (progn ,@body)
         (dolist (child children) (when (process-live-p child) (delete-process child)))
         (when (cdr romacs-agent-store--db) (ignore-errors (sqlite-close (cdr romacs-agent-store--db))))
         (delete-directory root t)))))

(defun romacs-agent-marks-reap-tests--dir (id &rest fields)
  "Record session ID on disk as its host and Romacs write it, by FIELDS:
:parent, :settled (its settledSeq), :unit, :state and :attention (its
status), :updated, :pid, its supervisor's, whose socket is made too and
whose start it records (or :start-time), and :harness, its harness's pid."
  (let ((dir (expand-file-name id (romacs-agent--state-root))))
    (make-directory dir t)
    (romacs-agent--write-json
     (expand-file-name "manifest.json" dir)
     (romacs-mcp--object "id" id "harness" "claude" "provider" "claude" "title" id "cwd" dir
                         "settledSeq" (or (plist-get fields :settled) :null)
                         "unit" (or (plist-get fields :unit) :null)
                         "options" (if (plist-get fields :parent)
                                       (romacs-mcp--object "parent" (plist-get fields :parent))
                                     (romacs-mcp--object))))
    (romacs-agent--write-json
     (expand-file-name "status.json" dir)
     (romacs-mcp--object "state" (or (plist-get fields :state) "idle") "harness" "claude" "hostRun" "test-run"
                         "seq" 3 "turnSeq" 2 "doneSeq" 3 "attention" (or (plist-get fields :attention) 0)
                         "updated" (or (plist-get fields :updated) 1.0) "failed" :null))
    (romacs-agent--write-json (expand-file-name "host.json" dir)
                              (romacs-mcp--object "ring" t "hostRun" "test-run"
                                                  "pid" (or (plist-get fields :pid) :null)
                                                  "harness" (or (plist-get fields :harness) :null)
                                                  "startTime" (or (plist-get fields :start-time)
                                                                  (and (plist-get fields :pid)
                                                                       (romacs-agent--process-start (plist-get fields :pid)))
                                                                  :null)))
    (when (plist-get fields :pid)
      (let ((socket (romacs-agent--host-socket id)))
        (make-directory (file-name-directory socket) t)
        (write-region "" nil socket nil 'silent)))
    dir))

(defun romacs-agent-marks-reap-tests--host (id)
  "A process standing for session ID's supervisor: its command names its
socket, as a supervisor's does."
  (let* ((socket (romacs-agent--host-socket id))
         (process (make-process :name "romacs-reap-host" :noquery t :command (list "sh" "-c" "sleep 30; :" socket)))
         (end (+ (float-time) 5)))
    ;; Once it runs its own command, not the editor's it forked from.
    (while (and (not (string-search socket (or (alist-get 'args (process-attributes (process-id process))) "")))
                (< (float-time) end))
      (accept-process-output nil 0.02))
    process))

(defun romacs-agent-marks-reap-tests--status (dir &rest fields)
  "Rewrite DIR's status.json, its FIELDS (:state, :attention) changed."
  (let ((status (romacs-agent--read-json (expand-file-name "status.json" dir))))
    (when (plist-member fields :state) (puthash "state" (plist-get fields :state) status))
    (when (plist-member fields :attention) (puthash "attention" (plist-get fields :attention) status))
    (romacs-agent--write-json (expand-file-name "status.json" dir) status)))

(defun romacs-agent-marks-reap-tests--marked-p (id kind)
  (file-exists-p (expand-file-name (format "%s.%s" id kind) (romacs-agent--marks-dir))))

(defun romacs-agent-marks-reap-tests--reaped-p (dir)
  (equal (ignore-errors (with-temp-buffer (insert-file-contents (expand-file-name "stopped" dir)) (buffer-string)))
         "reaped"))

;;; Self-healing marks

(ert-deftest romacs-agent-marks-reap-orphan-marks-pruned-at-start ()
  ;; A mark whose session is no longer recorded (its directory or its
  ;; manifest gone) is taken off as a start lists the marks: it never
  ;; loads anything, and no later start pays for it again.
  (romacs-agent-marks-reap-tests--with
    (let ((a romacs-agent-marks-reap-tests--a) (b romacs-agent-marks-reap-tests--b)
          (c romacs-agent-marks-reap-tests--c))
      (make-directory (expand-file-name b (romacs-agent--state-root)))
      (romacs-agent-marks-reap-tests--dir c)
      (dolist (mark (list (cons a 'watches) (cons a 'owed) (cons b 'queued) (cons c 'wake)))
        (romacs-agent-mark (car mark) (cdr mark) t))
      (should (equal (sort (mapcar #'symbol-name (gethash a (romacs-agent--marked))) #'string<) '("owed" "watches")))
      (let ((dirs (romacs-agent--start-dirs (cons nil 0))))
        (should (equal dirs (list (expand-file-name c (romacs-agent--state-root))))))
      (should-not (romacs-agent-marks-reap-tests--marked-p a 'watches))
      (should-not (romacs-agent-marks-reap-tests--marked-p a 'owed))
      (should-not (romacs-agent-marks-reap-tests--marked-p b 'queued))
      (should (romacs-agent-marks-reap-tests--marked-p c 'wake)))))

(ert-deftest romacs-agent-marks-reap-stale-kinds-heal-and-load-nothing ()
  ;; Each mark is asked of its session's own files: what waits on nothing
  ;; any more is taken off, and a session left with no mark stays unloaded.
  (romacs-agent-marks-reap-tests--with
    (let* ((a romacs-agent-marks-reap-tests--a) (c romacs-agent-marks-reap-tests--c)
           (dir (romacs-agent-marks-reap-tests--dir a :parent "dddddddd-0000-4000-8000-00000000000d"))
           (kept (romacs-agent-marks-reap-tests--dir c)))
      (romacs-agent--manifest-put (romacs-agent--make :id a :dir dir) "resumeAt" 99.0)
      (with-temp-file (expand-file-name "cancelled" dir))
      (romacs-agent--write-json (expand-file-name "queued.json" dir) [])
      (with-temp-file (expand-file-name "restart-wake" kept))
      (dolist (kind '(watches owed resume queued)) (romacs-agent-mark a kind t))
      (romacs-agent-mark c 'wake t)
      (should (equal (romacs-agent--to-load (list dir kept)) (list kept)))
      (dolist (kind '(watches owed resume queued))
        (should-not (romacs-agent-marks-reap-tests--marked-p a kind)))
      (should (romacs-agent-marks-reap-tests--marked-p c 'wake)))))

(ert-deftest romacs-agent-marks-reap-orphan-marks-pruned-on-a-full-start-too ()
  (romacs-agent-marks-reap-tests--with
    (let ((a romacs-agent-marks-reap-tests--a) (c romacs-agent-marks-reap-tests--c))
      (romacs-agent-marks-reap-tests--dir c)
      (romacs-agent-mark a 'watches t)
      (romacs-agent-mark c 'wake t)
      (romacs-agent--start-dirs nil)
      (should-not (romacs-agent-marks-reap-tests--marked-p a 'watches))
      (should (romacs-agent-marks-reap-tests--marked-p c 'wake)))))

(ert-deftest romacs-agent-marks-reap-resume-off-loads-nothing-for-it ()
  ;; With resuming at a reset off none is set at a load: its mark goes,
  ;; its session unloaded, its manifest keeping the time.
  (romacs-agent-marks-reap-tests--with
    (let* ((a romacs-agent-marks-reap-tests--a)
           (dir (romacs-agent-marks-reap-tests--dir a)))
      (romacs-agent--manifest-put (romacs-agent--make :id a :dir dir) "resumeAt" 99.0)
      (romacs-agent-mark a 'resume t)
      (let ((romacs-agent-resume-at-reset nil))
        (should-not (romacs-agent--to-load (list dir))))
      (should-not (romacs-agent-marks-reap-tests--marked-p a 'resume))
      (should (eql (gethash "resumeAt" (romacs-agent--read-json (expand-file-name "manifest.json" dir))) 99.0))
      (romacs-agent-mark a 'resume t)
      (let ((romacs-agent-resume-at-reset t))
        (should (equal (romacs-agent--to-load (list dir)) (list dir)))))))

(ert-deftest romacs-agent-marks-reap-legacy-settled-seq-against-later-activity ()
  ;; A settledSeq an earlier build kept is through what it saw: a later
  ;; record, or a later one seen, its journal's or status's, is not settled
  ;; and keeps its watches; with nothing to tell, it is not settled.
  (romacs-agent-marks-reap-tests--with
    (let* ((a romacs-agent-marks-reap-tests--a)
           (dir (romacs-agent-marks-reap-tests--dir a :settled 5))
           (journal (expand-file-name "journal.jsonl" dir)))
      (cl-flet ((settled (&rest fields)
                  (let ((manifest (romacs-agent--read-json (expand-file-name "manifest.json" dir))))
                    (while fields (puthash (pop fields) (pop fields) manifest))
                    (romacs-agent--write-json (expand-file-name "manifest.json" dir) manifest)
                    (romacs-agent--dir-settled-p dir manifest))))
        ;; Its status through seq 3: settled at 5, unless seen past it.
        (should (settled))
        (should-not (settled "seenSeq" 7))
        (delete-file (expand-file-name "status.json" dir))
        (should-not (settled "seenSeq" :null))
        (write-region "{\"seq\":9,\"t\":1.0,\"note\":{}}\n" nil journal nil 'silent)
        (should-not (settled))
        (romacs-agent--write-json (expand-file-name "watches.json" dir) [])
        (romacs-agent-mark a 'watches t)
        (should (equal (romacs-agent--to-load (list dir)) (list dir)))
        (should (romacs-agent-marks-reap-tests--marked-p a 'watches))
        (write-region "{\"seq\":4,\"t\":1.0,\"note\":{}}\n" nil journal nil 'silent)
        (should (settled))
        (should-not (settled "seenSeq" 6))
        (should (settled "settledSeq" romacs-agent--inactive-settlement))))))

(ert-deftest romacs-agent-marks-reap-watch-mark-says-what-waits ()
  (romacs-agent-marks-reap-tests--with
    (let ((dir (romacs-agent-marks-reap-tests--dir romacs-agent-marks-reap-tests--a)))
      (romacs-agent--write-json (expand-file-name "watches.json" dir) [])
      (cl-flet ((kept () (romacs-agent-watch--kept-p dir (romacs-agent--read-json (expand-file-name "manifest.json" dir)))))
        (should (kept))
        (with-temp-file (expand-file-name "stopped" dir) (insert "reaped"))
        (should (kept))
        (with-temp-file (expand-file-name "stopped" dir))
        (should-not (kept))
        (delete-file (expand-file-name "stopped" dir))
        (romacs-agent--manifest-put (romacs-agent--make :id "x" :dir dir) "settledSeq" romacs-agent--inactive-settlement)
        (should-not (kept))
        (romacs-agent--manifest-put (romacs-agent--make :id "x" :dir dir) "settledSeq" :null)
        (with-temp-file (expand-file-name "cancelled" dir))
        (should-not (kept))))))

(ert-deftest romacs-agent-marks-reap-settle-ends-watches-loaded-or-not ()
  (romacs-agent-marks-reap-tests--with
    (let* ((a romacs-agent-marks-reap-tests--a) (b romacs-agent-marks-reap-tests--b)
           (live-dir (romacs-agent-marks-reap-tests--dir a))
           (cold-dir (romacs-agent-marks-reap-tests--dir b))
           (session (romacs-agent--make :id a :harness 'claude :state 'idle :dir live-dir)))
      (puthash a session romacs-agent--sessions)
      (romacs-agent-watch--set session (list (list :unit "check-x" :output nil :invocation nil)) t)
      (should (romacs-agent-marks-reap-tests--marked-p a 'watches))
      (romacs-agent-settle session)
      (should-not (gethash a romacs-agent-watch--watches))
      (should-not (file-exists-p (expand-file-name "watches.json" live-dir)))
      (should-not (romacs-agent-marks-reap-tests--marked-p a 'watches))
      ;; Settled, it watches nothing more; its parent settled orphans none.
      (should (romacs-agent-watch--stopped-p session))
      (let ((task (romacs-agent--make :id "t" :options (list :parent a))))
        (should-not (romacs-agent-watch--orphan-p task)))
      ;; One not loaded: its kept watches go from its directory alone.
      (romacs-agent--write-json (expand-file-name "watches.json" cold-dir) [])
      (romacs-agent-mark b 'watches t)
      (should (romacs-agent-settle-recorded b))
      (should-not (file-exists-p (expand-file-name "watches.json" cold-dir)))
      (should-not (romacs-agent-marks-reap-tests--marked-p b 'watches))
      (should-not loaded))))

(ert-deftest romacs-agent-marks-reap-settle-recorded-lets-a-resume-go ()
  (romacs-agent-marks-reap-tests--with
    (let* ((b romacs-agent-marks-reap-tests--b)
           (dir (romacs-agent-marks-reap-tests--dir b)))
      (romacs-agent--manifest-put (romacs-agent--make :id b :dir dir) "resumeAt" 99.0)
      (romacs-agent-mark b 'resume t)
      (should (romacs-agent-settle-recorded b))
      (should-not (romacs-agent-marks-reap-tests--marked-p b 'resume))
      (should-not (numberp (gethash "resumeAt" (romacs-agent--read-json (expand-file-name "manifest.json" dir)))))
      (should-not loaded))))

(ert-deftest romacs-agent-marks-reap-owed-heals-when-no-one-takes-the-ends ()
  (romacs-agent-marks-reap-tests--with
    (let* ((a romacs-agent-marks-reap-tests--a) (c romacs-agent-marks-reap-tests--c)
           (missing "eeeeeeee-0000-4000-8000-00000000000e")
           (child (romacs-agent--make :id a :harness 'claude :state 'idle
                                      :dir (romacs-agent-marks-reap-tests--dir a :parent missing)
                                      :options (list :parent missing))))
      ;; Its parent no longer recorded: handed on to no one, unmarked.
      (romacs-agent-mark a 'owed t)
      (romacs-agent-tools--hand-on child)
      (should-not (romacs-agent-marks-reap-tests--marked-p a 'owed))
      ;; Its parent cancelled: the same; as its mark's kind says.
      (let ((parent-dir (romacs-agent-marks-reap-tests--dir c)))
        (setf (romacs-agent-options child) (list :parent c))
        (romacs-agent--manifest-put child "options" (romacs-mcp--object "parent" c))
        (romacs-agent-mark a 'owed t)
        (should (romacs-agent-tools--owed-kept-p (romacs-agent-dir child) (romacs-agent--manifest-of child)))
        (with-temp-file (expand-file-name "cancelled" parent-dir))
        (should-not (romacs-agent-tools--owed-kept-p (romacs-agent-dir child) (romacs-agent--manifest-of child)))
        (romacs-agent-tools--hand-on child)
        (should-not (romacs-agent-marks-reap-tests--marked-p a 'owed))
        (delete-file (expand-file-name "cancelled" parent-dir))
        ;; A settled parent's tasks keep theirs: their results wait for it.
        (let ((parent (romacs-agent--make :id c :harness 'claude :state 'idle :dir parent-dir
                                          :settled-seq romacs-agent--inactive-settlement)))
          (puthash c parent romacs-agent--sessions)
          (setf (romacs-agent-ends child) (list (list 5 "done" nil nil)))
          (romacs-agent-mark a 'owed t)
          (cl-letf (((symbol-function 'romacs-agent-tools--wanted-p) (lambda (&rest _) t)))
            (romacs-agent-tools--owed-paid child))
          (should (romacs-agent-marks-reap-tests--marked-p a 'owed))
          (should (romacs-agent-tools--owed-kept-p (romacs-agent-dir child) (romacs-agent--manifest-of child)))
          ;; Nothing left to give it: unmarked.
          (setf (romacs-agent-ends child) nil)
          (romacs-agent-tools--hand-on child)
          (should-not (romacs-agent-marks-reap-tests--marked-p a 'owed)))))))

(ert-deftest romacs-agent-marks-reap-cancel-lets-go-of-owed-and-resume ()
  (romacs-agent-marks-reap-tests--with
    (let* ((a romacs-agent-marks-reap-tests--a) (c romacs-agent-marks-reap-tests--c)
           (parent (romacs-agent--make :id c :harness 'claude :state 'running
                                       :dir (romacs-agent-marks-reap-tests--dir c)))
           (child (romacs-agent--make :id a :harness 'claude :state 'idle
                                      :dir (romacs-agent-marks-reap-tests--dir a :parent c)
                                      :options (list :parent c))))
      (puthash c parent romacs-agent--sessions)
      (puthash a child romacs-agent--sessions)
      (romacs-agent-mark a 'owed t)
      (romacs-agent-mark a 'resume t)
      (push (cons child (list 5 "done" nil nil)) (gethash c romacs-agent-tools--pending))
      (setf (romacs-agent-cancelled child) t)
      (romacs-agent-tools--let-go child (list :type 'status :text "cancelled"))
      (should-not (romacs-agent-marks-reap-tests--marked-p a 'owed))
      (should-not (romacs-agent-marks-reap-tests--marked-p a 'resume))
      (should-not (gethash c romacs-agent-tools--pending)))))

;;; The old store, asked once

(ert-deftest romacs-agent-marks-reap-old-store-asked-once-per-version ()
  ;; Neither imported nor queued there: asked again, no query is run and
  ;; no lock taken; the store changed on disk is asked anew.
  (skip-unless (and (fboundp 'sqlite-available-p) (sqlite-available-p)))
  (romacs-agent-test-with-store
    (let ((romacs-agent-store--id-sets nil) (file (romacs-agent-store--file)) (selects 0) (locks 0))
      (make-directory (file-name-directory file) t)
      (let ((db (sqlite-open file)))
        (sqlite-execute db "create table imported (session text primary key, at real) without rowid")
        (sqlite-execute db "create table queued (session text not null, id text not null, position real not null, item text not null, primary key (session, id))")
        (sqlite-execute db "insert into imported values ('i', 1.0)")
        (sqlite-close db))
      (cl-letf* ((select (symbol-function 'sqlite-select))
                 ((symbol-function 'sqlite-select) (lambda (&rest args) (cl-incf selects) (apply select args)))
                 (lock (symbol-function 'romacs--agent-owner-lock))
                 ((symbol-function 'romacs--agent-owner-lock) (lambda (&rest args) (cl-incf locks) (apply lock args))))
        (should (romacs-agent-events-p (romacs-agent--make :id "i")))
        (should-not (romacs-agent-events-p (romacs-agent--make :id "x")))
        (should-not (romacs-agent-store-queued "x"))
        (setq selects 0 locks 0)
        (dotimes (_ 3)
          (should-not (romacs-agent-events-p (romacs-agent--make :id "x")))
          (should-not (romacs-agent-store-queued "x"))
          (should (romacs-agent-events--db)))
        (should (= selects 0))
        (should (= locks 0))
        (let ((db (sqlite-open file)))
          (sqlite-execute db "insert into imported values ('x', 2.0)")
          (sqlite-execute db "insert into queued values (?, ?, ?, ?)"
                          (list "x" "q-1" 1.0 (json-serialize (romacs-mcp--object "text" "kept" "images" [] "messages" []
                                                                                  "own" :null "user" t))))
          (sqlite-close db))
        (should (romacs-agent-events-p (romacs-agent--make :id "x")))
        (should (equal (mapcar #'romacs-agent-item-text (romacs-agent-store-queued "x")) '("kept")))))))

(ert-deftest romacs-agent-marks-reap-old-store-unread-still-says-so ()
  (skip-unless (and (fboundp 'sqlite-available-p) (sqlite-available-p)))
  (romacs-agent-test-with-store
    (let ((romacs-agent-store--id-sets nil) (file (romacs-agent-store--file)))
      (make-directory (file-name-directory file) t)
      (write-region "not a database, not at all" nil file nil 'silent)
      (dotimes (_ 2)
        (should-error (romacs-agent-store-queued "x") :type 'romacs-agent-store-unread)
        (should-error (romacs-agent-events-p (romacs-agent--make :id "x")) :type 'romacs-agent-store-unread)))))

;; Whose records an old store holds is read anew once it is another
;; file: replaced under its name, gone, or another state root's.
(defun romacs-agent-marks-reap-tests--old-store (file imported queued)
  "Write an old store at FILE: IMPORTED the sessions imported, QUEUED
those with a message kept waiting, \"kept\"."
  (make-directory (file-name-directory file) t)
  (let ((db (sqlite-open file)))
    (sqlite-execute db "create table imported (session text primary key, at real) without rowid")
    (sqlite-execute db "create table queued (session text not null, id text not null, position real not null, item text not null, primary key (session, id))")
    (dolist (id imported) (sqlite-execute db "insert into imported values (?, 1.0)" (list id)))
    (dolist (id queued)
      (sqlite-execute db "insert into queued values (?, ?, ?, ?)"
                      (list id "q-1" 1.0 (json-serialize (romacs-mcp--object "text" "kept" "images" [] "messages" []
                                                                              "own" :null "user" t)))))
    (sqlite-close db)))

(ert-deftest romacs-agent-marks-reap-old-store-replaced-or-gone-is-read-anew ()
  (skip-unless (and (fboundp 'sqlite-available-p) (sqlite-available-p)))
  (romacs-agent-test-with-store
    (let* ((file (romacs-agent-store--file)) (new (concat file ".new"))
           (x (romacs-agent--make :id "x")) (version nil) (db nil))
      (romacs-agent-marks-reap-tests--old-store file '("i") '("i"))
      (should-not (romacs-agent-events-p x))
      (should-not (romacs-agent-store-queued "x"))
      (setq db (romacs-agent-store--open) version (romacs-agent-store--version))
      ;; Another file put in its place, of its size and time: its inode tells.
      (romacs-agent-marks-reap-tests--old-store new '("x") '("x"))
      (set-file-times new (file-attribute-modification-time (file-attributes file)))
      (rename-file new file t)
      (should (equal (nthcdr 3 (romacs-agent-store--version)) (nthcdr 3 version)))
      (should (romacs-agent-events-p x))
      (should (equal (mapcar #'romacs-agent-item-text (romacs-agent-store-queued "x")) '("kept")))
      (should-not (eq (romacs-agent-store--open) db))
      ;; Gone: none read, none kept open (its queue, read, is its own now).
      (delete-file file)
      (should-not (romacs-agent-events-p x))
      (should-not (romacs-agent-store--open))
      (should-not romacs-agent-store--db)
      ;; Another state root's store: not this one's.
      (romacs-agent-marks-reap-tests--old-store file '("x") nil)
      (should (romacs-agent-events-p x))
      (let ((process-environment (cons (concat "XDG_STATE_HOME=" store-root "other") process-environment)))
        (should-not (romacs-agent-events-p x))))))

(ert-deftest romacs-agent-marks-reap-old-store-behind-a-link-replaced-is-read-anew ()
  ;; The store a link to another file: that file replaced is another store.
  (skip-unless (and (fboundp 'sqlite-available-p) (sqlite-available-p)))
  (romacs-agent-test-with-store
    (let* ((file (romacs-agent-store--file)) (target (expand-file-name "kept/sessions.sqlite" store-root))
           (new (concat target ".new")) (x (romacs-agent--make :id "x")))
      (romacs-agent-marks-reap-tests--old-store target '("i") nil)
      (make-directory (file-name-directory file) t)
      (make-symbolic-link target file)
      (should-not (romacs-agent-events-p x))
      (should (romacs-agent-store--open))
      (romacs-agent-marks-reap-tests--old-store new '("x") '("x"))
      (set-file-times new (file-attribute-modification-time (file-attributes target)))
      (rename-file new target t)
      (should (romacs-agent-events-p x))
      (should (equal (mapcar #'romacs-agent-item-text (romacs-agent-store-queued "x")) '("kept"))))))

;;; Reaping

(ert-deftest romacs-agent-marks-reap-never-keeps-unsettled-hosts ()
  ;; Both times nil ("Never", as this file's tests bind them): no harness
  ;; is stopped for its idle time alone.
  (romacs-agent-marks-reap-tests--with
    (let* ((a romacs-agent-marks-reap-tests--a) (b romacs-agent-marks-reap-tests--b)
           (pid (process-id (car (push (romacs-agent-marks-reap-tests--host b) children))))
           (connection (car (push (make-process :name "romacs-reap-conn" :command '("cat") :noquery t) children)))
           (session (romacs-agent--make :id a :harness 'claude :state 'idle :caught-up t :connection connection
                                        :dir (romacs-agent-marks-reap-tests--dir a :parent "p")
                                        :last-time 0 :options '(:parent "p"))))
      (puthash a session romacs-agent--sessions)
      (romacs-agent-marks-reap-tests--dir b :unit "romacs-agent-test-b" :pid pid :updated 1.0)
      (puthash b 1 romacs-agent--quiet)
      (should-not (romacs-agent-tools--reap-watched-p session))
      (romacs-agent-tools--reap-on-event session '(:type done))
      (should-not scheduled)
      (romacs-agent-tools--reap-sweep)
      (should-not systemctl)
      (should (gethash b romacs-agent--quiet))
      (should-not loaded))))

(ert-deftest romacs-agent-marks-reap-a-settled-loaded-host-once-idle ()
  (romacs-agent-marks-reap-tests--with
    (let* ((a romacs-agent-marks-reap-tests--a) (stopped nil)
           (connection (car (push (make-process :name "romacs-reap-conn" :command '("cat") :noquery t) children)))
           (session (romacs-agent--make :id a :harness 'claude :state 'running :caught-up t :connection connection
                                        :dir (romacs-agent-marks-reap-tests--dir a) :last-time (float-time)
                                        :settled-seq romacs-agent--inactive-settlement)))
      (puthash a session romacs-agent--sessions)
      (cl-letf (((symbol-function 'romacs-agent-stop) (lambda (s &optional reaped) (push (cons s reaped) stopped))))
        ;; At work as it is settled: the reaper looks until it is idle.
        (romacs-agent-tools--reap-on-event session '(:type settled))
        (should-not stopped)
        (should (equal scheduled (list romacs-agent-tools--reap-every)))
        (setf (romacs-agent-state session) 'idle)
        (setq working t)
        (romacs-agent-tools--reap-sweep)
        (should-not stopped)
        (setq working nil)
        (romacs-agent-tools--reap-sweep)
        (should (equal stopped (list (cons session t))))
        ;; Idle as it is settled: at once.
        (setq stopped nil)
        (romacs-agent-tools--reap-on-event session '(:type settled))
        (should (equal stopped (list (cons session t))))))))

(ert-deftest romacs-agent-marks-reap-a-settled-unloaded-host-never-loaded ()
  (romacs-agent-marks-reap-tests--with
    (let* ((b romacs-agent-marks-reap-tests--b)
           (pid (process-id (car (push (romacs-agent-marks-reap-tests--host b) children))))
           (dir (romacs-agent-marks-reap-tests--dir b :unit "romacs-agent-test-b" :pid pid :state "running")))
      (puthash b 1 romacs-agent--quiet)
      ;; Busy as it is settled: kept, looked at until it is idle.
      (should (romacs-agent-settle-recorded b))
      (should-not systemctl)
      (should (gethash b romacs-agent--settled-live))
      (should-not (gethash b romacs-agent--quiet))
      (should scheduled)
      (pcase-dolist (`(,field ,value) '((:attention 1) (:state "ask")))
        (romacs-agent-marks-reap-tests--status dir :state "idle" :attention 0)
        (romacs-agent-marks-reap-tests--status dir field value)
        (romacs-agent-tools--reap-sweep)
        (should-not systemctl))
      (romacs-agent-marks-reap-tests--status dir :state "idle" :attention 0)
      ;; Messages kept waiting for it: kept.
      (romacs-agent--write-json (expand-file-name "queued.json" dir)
                                (vector (romacs-mcp--object "id" "q" "position" 1.0 "text" "more" "images" []
                                                            "messages" [] "own" :null "user" t)))
      (romacs-agent-tools--reap-sweep)
      (should-not systemctl)
      (romacs-agent--write-json (expand-file-name "queued.json" dir) [])
      ;; A status an earlier run left: not its supervisor's word now.
      (let ((host (romacs-agent--read-json (expand-file-name "host.json" dir))))
        (puthash "hostRun" "later-run" host)
        (romacs-agent--write-json (expand-file-name "host.json" dir) host)
        (romacs-agent-tools--reap-sweep)
        (should-not systemctl)
        (puthash "hostRun" "test-run" host)
        (romacs-agent--write-json (expand-file-name "host.json" dir) host))
      (setq working t)
      (romacs-agent-tools--reap-sweep)
      (should-not systemctl)
      (setq working nil)
      (romacs-agent-tools--reap-sweep)
      (should (equal systemctl '(("--user" "--no-block" "stop" "romacs-agent-test-b"))))
      (should (romacs-agent-marks-reap-tests--reaped-p dir))
      (should-not (gethash b romacs-agent--settled-live))
      (should-not loaded)
      ;; Asleep, not ended: its next load reads it idle.
      (should (eq (romacs-agent--stopped-state dir) 'idle)))))

(ert-deftest romacs-agent-marks-reap-a-settled-host-left-at-start ()
  ;; A start leaves a settled session's live supervisor unloaded: the
  ;; reaper's first look stops it, never loading it.
  (romacs-agent-marks-reap-tests--with
    (let* ((b romacs-agent-marks-reap-tests--b)
           (pid (process-id (car (push (romacs-agent-marks-reap-tests--host b) children))))
           (dir (romacs-agent-marks-reap-tests--dir b :unit "romacs-agent-test-b" :pid pid
                                                    :settled romacs-agent--inactive-settlement))
           (live (make-hash-table :test #'equal)))
      (puthash b t live)
      (should (romacs-agent--unloaded-p dir nil (make-hash-table :test #'equal) live))
      (should (gethash b romacs-agent--settled-live))
      (run-hooks 'romacs-agent-restored-hook)
      (should scheduled)
      (romacs-agent-tools--reap-sweep)
      (should (equal systemctl '(("--user" "--no-block" "stop" "romacs-agent-test-b"))))
      (should (romacs-agent-marks-reap-tests--reaped-p dir))
      (should-not loaded))))

(ert-deftest romacs-agent-marks-reap-a-detached-host-only-when-it-is-its-own ()
  ;; With no unit, only a pid whose command names the session's socket is
  ;; signalled; another process under a pid reused is never.
  (romacs-agent-marks-reap-tests--with
    (let* ((b romacs-agent-marks-reap-tests--b) (c romacs-agent-marks-reap-tests--c)
           (stranger (car (push (make-process :name "romacs-reap-other" :command '("sleep" "30") :noquery t)
                                children)))
           (host (car (push (romacs-agent-marks-reap-tests--host b) children)))
           (own (romacs-agent-marks-reap-tests--dir b :pid (process-id host)
                                                    :settled romacs-agent--inactive-settlement))
           (other (romacs-agent-marks-reap-tests--dir c :pid (process-id stranger)
                                                      :settled romacs-agent--inactive-settlement)))
      (puthash b t romacs-agent--settled-live)
      (puthash c t romacs-agent--settled-live)
      (romacs-agent-tools--reap-sweep)
      (should (romacs-agent-marks-reap-tests--reaped-p own))
      (should-not (romacs-agent-marks-reap-tests--reaped-p other))
      (should-not (gethash c romacs-agent--settled-live))
      (let ((end (+ (float-time) 5)))
        (while (and (process-live-p host) (< (float-time) end)) (accept-process-output nil 0.05)))
      (should-not (process-live-p host))
      (should (process-live-p stranger))
      (should-not systemctl)
      (should-not loaded))))

(ert-deftest romacs-agent-marks-reap-a-quiet-task-due-is-reaped-unloaded ()
  ;; Under a reap-after, a quiet task idle its time is stopped from its
  ;; own files; one whose supervisor ended is let go; neither loaded.
  (romacs-agent-marks-reap-tests--with
    (let* ((romacs-agent-reap-after 300)
           (a romacs-agent-marks-reap-tests--a) (b romacs-agent-marks-reap-tests--b)
           (pid (process-id (car (push (romacs-agent-marks-reap-tests--host b) children))))
           (dir (romacs-agent-marks-reap-tests--dir b :parent "p" :unit "romacs-agent-test-b" :pid pid
                                                    :updated (- (float-time) 1000))))
      (romacs-agent-marks-reap-tests--dir a :parent "p" :updated (- (float-time) 1000))
      (puthash a 1 romacs-agent--quiet)
      (puthash b 1 romacs-agent--quiet)
      (romacs-agent-tools--reap-sweep)
      (should (equal systemctl '(("--user" "--no-block" "stop" "romacs-agent-test-b"))))
      (should (romacs-agent-marks-reap-tests--reaped-p dir))
      (should (zerop (hash-table-count romacs-agent--quiet)))
      (should-not loaded))))

(ert-deftest romacs-agent-marks-reap-a-pid-used-again-is-never-stopped ()
  ;; Its pid now another process's: one started later, or running another
  ;; command; its supervisor is taken as gone, nothing is stopped.
  (romacs-agent-marks-reap-tests--with
    (let* ((b romacs-agent-marks-reap-tests--b)
           (host (car (push (romacs-agent-marks-reap-tests--host b) children)))
           (stranger (car (push (make-process :name "romacs-reap-other" :command '("sleep" "30") :noquery t)
                                children))))
      (romacs-agent-marks-reap-tests--dir b :unit "romacs-agent-test-b" :pid (process-id host)
                                          :start-time (1+ (romacs-agent--process-start (process-id host)))
                                          :settled romacs-agent--inactive-settlement)
      (should (eq (romacs-agent-tools--reap-host b) 'dead))
      (romacs-agent-marks-reap-tests--dir b :unit "romacs-agent-test-b" :pid (process-id stranger)
                                          :settled romacs-agent--inactive-settlement)
      (should (eq (romacs-agent-tools--reap-host b) 'dead))
      (should-not systemctl)
      (should (process-live-p host))
      (should (process-live-p stranger)))))

(defun romacs-agent-marks-reap-tests--child (process)
  "The pid of PROCESS's child, waited for, or nil."
  (let ((end (+ (float-time) 5)) (child nil))
    (while (and (not (setq child (cl-find-if (lambda (pid) (eql (alist-get 'ppid (process-attributes pid))
                                                                (process-id process)))
                                             (list-system-processes))))
                (< (float-time) end))
      (accept-process-output nil 0.02))
    child))

(defun romacs-agent-marks-reap-tests--ended-p (pid)
  "Whether PID ends within a few seconds."
  (let ((end (+ (float-time) 5)))
    (while (and (eql (signal-process pid 0) 0) (< (float-time) end)) (accept-process-output nil 0.05))
    (not (eql (signal-process pid 0) 0))))

(ert-deftest romacs-agent-marks-reap-a-detached-host-ends-only-its-own-harness ()
  ;; Its harness ended with it when it is its child; a pid recorded that
  ;; is another's is never signalled.
  (romacs-agent-marks-reap-tests--with
    (let* ((b romacs-agent-marks-reap-tests--b) (c romacs-agent-marks-reap-tests--c)
           (own (car (push (romacs-agent-marks-reap-tests--host b) children)))
           (other (car (push (romacs-agent-marks-reap-tests--host c) children)))
           (stranger (car (push (make-process :name "romacs-reap-other" :command '("sleep" "30") :noquery t)
                                children)))
           (harness (romacs-agent-marks-reap-tests--child own))
           (left (romacs-agent-marks-reap-tests--child other)))
      (should (and harness left))
      (romacs-agent-marks-reap-tests--dir b :pid (process-id own) :harness harness
                                          :settled romacs-agent--inactive-settlement)
      (romacs-agent-marks-reap-tests--dir c :pid (process-id other) :harness (process-id stranger)
                                          :settled romacs-agent--inactive-settlement)
      (should (eq (romacs-agent-tools--reap-host b) 'reaped))
      (should (eq (romacs-agent-tools--reap-host c) 'reaped))
      (should (romacs-agent-marks-reap-tests--ended-p (process-id own)))
      (should (romacs-agent-marks-reap-tests--ended-p harness))
      (should (romacs-agent-marks-reap-tests--ended-p (process-id other)))
      (should (process-live-p stranger))
      (signal-process left 'KILL)
      (should-not systemctl))))

(ert-deftest romacs-agent-marks-reap-a-stop-refused-is-looked-at-again ()
  ;; systemd refusing the stop: its mark as it was, still looked at.
  (romacs-agent-marks-reap-tests--with
    (let* ((b romacs-agent-marks-reap-tests--b)
           (pid (process-id (car (push (romacs-agent-marks-reap-tests--host b) children))))
           (dir (romacs-agent-marks-reap-tests--dir b :unit "romacs-agent-test-b" :pid pid
                                                    :settled romacs-agent--inactive-settlement))
           (romacs-agent-tools--reaper (timer-create)))
      (puthash b t romacs-agent--settled-live)
      (puthash b 1 romacs-agent--quiet)
      (cl-letf (((symbol-function 'call-process)
                 (lambda (program &rest args)
                   (if (equal program "systemctl") (progn (push (nthcdr 3 args) systemctl) 1)
                     (apply real-call-process program args)))))
        (romacs-agent-tools--reap-sweep))
      (should (equal systemctl '(("--user" "--no-block" "stop" "romacs-agent-test-b"))))
      (should-not (file-exists-p (expand-file-name "stopped" dir)))
      (should (gethash b romacs-agent--settled-live))
      (should (gethash b romacs-agent--quiet))
      (should (timerp romacs-agent-tools--reaper))
      (should-not loaded))))

(ert-deftest romacs-agent-marks-reap-an-undo-before-the-stop-keeps-it ()
  ;; Brought back after the reaper chose it, before its stop: kept.
  (romacs-agent-marks-reap-tests--with
    (let* ((a romacs-agent-marks-reap-tests--a) (b romacs-agent-marks-reap-tests--b) (stopped nil)
           (pid (process-id (car (push (romacs-agent-marks-reap-tests--host b) children))))
           (dir (romacs-agent-marks-reap-tests--dir b :unit "romacs-agent-test-b" :pid pid
                                                    :settled romacs-agent--inactive-settlement))
           (connection (car (push (make-process :name "romacs-reap-conn" :command '("cat") :noquery t) children)))
           (session (romacs-agent--make :id a :harness 'claude :state 'idle :caught-up t :connection connection
                                        :dir (romacs-agent-marks-reap-tests--dir a) :last-time 0
                                        :settled-seq romacs-agent--inactive-settlement)))
      (puthash a session romacs-agent--sessions)
      (puthash b t romacs-agent--settled-live)
      (cl-letf (((symbol-function 'romacs-agent-stop) (lambda (s &optional reaped) (push (cons s reaped) stopped)))
                ;; Its row read as settled; then each brought back.
                ((symbol-function 'romacs-agent-tools--quiet-due)
                 (lambda (_id)
                   (romacs-agent--manifest-put (romacs-agent--make :id b :dir dir) "settledSeq" :null)
                   (setf (romacs-agent-settled-seq session) nil)
                   t)))
        (romacs-agent-tools--reap-sweep))
      (should-not stopped)
      (should-not systemctl)
      (should-not (romacs-agent-marks-reap-tests--reaped-p dir))
      (should-not (gethash b romacs-agent--settled-live))
      (should-not loaded))))

(ert-deftest romacs-agent-marks-reap-a-stop-not-asked-is-looked-at-again ()
  ;; No systemctl to ask: as a stop refused.
  (romacs-agent-marks-reap-tests--with
    (let* ((b romacs-agent-marks-reap-tests--b)
           (pid (process-id (car (push (romacs-agent-marks-reap-tests--host b) children))))
           (dir (romacs-agent-marks-reap-tests--dir b :unit "romacs-agent-test-b" :pid pid
                                                    :settled romacs-agent--inactive-settlement)))
      (puthash b t romacs-agent--settled-live)
      (puthash b 1 romacs-agent--quiet)
      (cl-letf (((symbol-function 'call-process)
                 (lambda (program &rest args)
                   (if (equal program "systemctl")
                       (signal 'file-missing (list "Searching for program" "No such file or directory" program))
                     (apply real-call-process program args)))))
        (should-not (romacs-agent-tools--reap-host b)))
      (should-not (file-exists-p (expand-file-name "stopped" dir)))
      (should (gethash b romacs-agent--settled-live))
      (should (gethash b romacs-agent--quiet)))))

(ert-deftest romacs-agent-marks-reap-a-change-while-its-processes-are-looked-at-keeps-it ()
  ;; Its turn begun, or its supervisor run again, while its processes
  ;; were looked at: not stopped, looked at again.
  (romacs-agent-marks-reap-tests--with
    (let* ((b romacs-agent-marks-reap-tests--b)
           (pid (process-id (car (push (romacs-agent-marks-reap-tests--host b) children))))
           (again (process-id (car (push (romacs-agent-marks-reap-tests--host b) children))))
           (host-file (expand-file-name "host.json" (expand-file-name b (romacs-agent--state-root))))
           (change nil))
      (dolist (meanwhile (list (lambda (dir) (romacs-agent-marks-reap-tests--status dir :state "running"))
                               ;; Run again, idle under its new run.
                               (lambda (dir) (puthash "hostRun" "later-run" change)
                                 (romacs-agent--write-json host-file change)
                                 (let ((status (romacs-agent--read-json (expand-file-name "status.json" dir))))
                                   (puthash "hostRun" "later-run" status)
                                   (romacs-agent--write-json (expand-file-name "status.json" dir) status)))
                               (lambda (_) (puthash "pid" again change)
                                 (puthash "startTime" (romacs-agent--process-start again) change)
                                 (romacs-agent--write-json host-file change))))
        (let ((dir (romacs-agent-marks-reap-tests--dir b :unit "romacs-agent-test-b" :pid pid
                                                       :settled romacs-agent--inactive-settlement)))
          (setq change (romacs-agent--read-json host-file))
          (cl-letf (((symbol-function 'romacs-agent-tools--working-p)
                     (lambda (_s) (funcall meanwhile dir) nil)))
            (should-not (romacs-agent-tools--reap-host b)))
          (should-not (file-exists-p (expand-file-name "stopped" dir)))))
      (should-not systemctl)
      (should-not loaded))))

;;; Default times and watches

(ert-deftest romacs-agent-marks-reap-defaults-sleep-a-restored-quiet-task ()
  ;; After a restart, by the default times: a quiet task idle eleven
  ;; minutes sleeps, never loaded; a user's own session idle as long is
  ;; kept, the reaper still looking at it.
  (romacs-agent-marks-reap-tests--with
    (let* ((romacs-agent-reap-after (eval (car (get 'romacs-agent-reap-after 'standard-value)) t))
           (romacs-agent-sleep-after (eval (car (get 'romacs-agent-sleep-after 'standard-value)) t))
           (b romacs-agent-marks-reap-tests--b) (c romacs-agent-marks-reap-tests--c)
           (pid-b (process-id (car (push (romacs-agent-marks-reap-tests--host b) children))))
           (pid-c (process-id (car (push (romacs-agent-marks-reap-tests--host c) children))))
           (dir-b (romacs-agent-marks-reap-tests--dir b :parent "p" :unit "romacs-agent-test-b" :pid pid-b
                                                      :updated (- (float-time) 660)))
           (dir-c (romacs-agent-marks-reap-tests--dir c :unit "romacs-agent-test-c" :pid pid-c
                                                      :updated (- (float-time) 660))))
      (puthash b 1 romacs-agent--quiet)
      (puthash c 1 romacs-agent--quiet)
      (should (memq #'romacs-agent-tools--reap-watch romacs-agent-restored-hook))
      (romacs-agent-tools--reap-watch)
      (should (equal scheduled (list romacs-agent-tools--reap-every)))
      (romacs-agent-tools--reap-sweep)
      (should (equal systemctl '(("--user" "--no-block" "stop" "romacs-agent-test-b"))))
      (should (romacs-agent-marks-reap-tests--reaped-p dir-b))
      (should-not (file-exists-p (expand-file-name "stopped" dir-c)))
      (should-not (gethash b romacs-agent--quiet))
      (should (gethash c romacs-agent--quiet))
      (should (timerp romacs-agent-tools--reaper))
      (should-not loaded))))

(defun romacs-agent-marks-reap-tests--tick-asleep (gone)
  "Put a task with an interval watch to sleep, its supervisor GONE or its
stop asked with its connection still up, tick its watch, then let its
supervisor end: return what it was launched with, its queue's texts and
its watch's ticks.  It runs in `romacs-agent-marks-reap-tests--with'."
  (let* ((a romacs-agent-marks-reap-tests--a) (launched nil)
         (dir (romacs-agent-marks-reap-tests--dir a :parent "p"))
         (connection (make-process :name "romacs-reap-conn" :command '("cat") :noquery t))
         (session (romacs-agent--make :id a :harness 'claude :state 'idle :caught-up t :connection connection
                                      :unit "romacs-agent-test-a" :dir dir :cwd dir :turns 1 :last-time 0
                                      :host-socket (romacs-agent--host-socket a) :options '(:parent "p"))))
    (unwind-protect
        ;; Launched, as a launch does: no longer stopped (`romacs-agent--before-launch').
        (cl-letf (((symbol-function 'romacs-agent--launch)
                   (lambda (s argv &rest _) (romacs-agent--set-stopped s nil) (push argv launched)))
                  ((symbol-function 'romacs-agent--check-config-dir) #'ignore)
                  ((symbol-function 'romacs-agent--check-companions) #'ignore)
                  ((symbol-function 'romacs-agent--attach)
                   (lambda (s &rest _) (and (process-live-p (romacs-agent-connection s)) (romacs-agent-connection s)))))
          (make-directory (file-name-directory (romacs-agent-host-socket session)) t)
          (write-region "" nil (romacs-agent-host-socket session))
          (puthash a session romacs-agent--sessions)
          (process-put connection 'romacs-agent session)
          (romacs-agent-watch--set session (list (romacs-agent-watch--interval "check" 900 "look again"
                                                                              (float-time) 1 nil))
                                   t)
          (romacs-agent-tools--reap-sweep)
          (should (romacs-agent-reaped-p session))
          (cl-flet ((end () (delete-process connection) (romacs-agent--sentinel connection "killed")))
            (when gone (end))
            (should (eq (romacs-agent-state session) 'idle))
            (romacs-agent-watch--check-intervals (romacs-agent-watch--all) (float-time))
            (unless gone (end)))
          (list launched (mapcar #'romacs-agent-item-text (romacs-agent-queue session))
                (plist-get (car (gethash a romacs-agent-watch--watches)) :ticks)))
      (when (process-live-p connection) (delete-process connection)))))

(ert-deftest romacs-agent-marks-reap-a-watched-task-asleep-takes-every-tick ()
  ;; A task with an interval watch sleeps once idle its time: its watch
  ;; outlives the sleep, and its next tick resumes it on its conversation
  ;; with the tick waiting for it, its count going on: whether the tick
  ;; comes once its supervisor is gone or while its stop is under way.
  (dolist (gone '(t nil))
    (romacs-agent-marks-reap-tests--with
      (let ((romacs-agent-reap-after 600))
        (pcase-let ((`(,launched ,queue ,ticks) (romacs-agent-marks-reap-tests--tick-asleep gone)))
          (should (= (length launched) 1))
          (should (member "--resume" (car launched)))
          (should (cl-some (lambda (text) (string-match-p "check #2" text)) queue))
          (should (eql ticks 2)))))))

;;; Whole process trees

(defun romacs-agent-marks-reap-tests--setsid (command)
  "COMMAND run as `setsid --fork' runs it, forked, in a session of its own
that it leads: by Python, as macOS has no `setsid'."
  (append (list "python3" "-c"
                "import os, sys; os.fork() and os._exit(0); os.setsid(); os.execvp(sys.argv[1], sys.argv[1:])")
          command))

(defun romacs-agent-marks-reap-tests--pid-of (text)
  "The pid of the process group leader whose command names TEXT, waited
for, or nil: not one this process started, the starter that forks it
and exits (`romacs-agent-marks-reap-tests--setsid'), which leads a
group of its own too and names TEXT as well."
  (let ((end (+ (float-time) 5)) (found nil))
    (while (and (not (setq found (cl-find-if (lambda (pid)
                                               (let ((attributes (process-attributes pid)))
                                                 (and (eql (alist-get 'pgrp attributes) pid)
                                                      (not (eql (alist-get 'ppid attributes) (emacs-pid)))
                                                      (string-search text (or (alist-get 'args attributes) "")))))
                                             (list-system-processes))))
                (< (float-time) end))
      (accept-process-output nil 0.02))
    found))

(defun romacs-agent-marks-reap-tests--child-of (pid)
  "The pid of a child of PID, waited for, or nil."
  (let ((end (+ (float-time) 5)) (child nil))
    (while (and (not (setq child (cl-find-if (lambda (p) (eql (alist-get 'ppid (process-attributes p)) pid))
                                             (list-system-processes))))
                (< (float-time) end))
      (accept-process-output nil 0.02))
    child))

(defun romacs-agent-marks-reap-tests--gone-p (pid)
  "Whether PID ends within a few seconds: gone, or a zombie."
  (let ((end (+ (float-time) 5)) (state nil))
    (while (and (setq state (alist-get 'state (process-attributes pid))) (not (equal state "Z"))
                (< (float-time) end))
      (accept-process-output nil 0.05))
    (or (null state) (equal state "Z"))))

(ert-deftest romacs-agent-marks-reap-a-detached-host-ends-with-its-whole-tree ()
  ;; A supervisor run detached leads its own process group, as `setsid'
  ;; starts it: what its harness started (an MCP server, its grandchild)
  ;; ends with it, and nothing outside its group is touched.
  (romacs-agent-marks-reap-tests--with
    (let* ((b romacs-agent-marks-reap-tests--b)
           (socket (romacs-agent--host-socket b))
           (stranger (car (push (make-process :name "romacs-reap-other" :command '("sleep" "30") :noquery t)
                                children)))
           ;; Through pipes, as its launch runs it: no terminal to hang up.
           (host (progn (push (make-process :name "romacs-reap-setsid" :noquery t :connection-type 'pipe
                                            :command (romacs-agent-marks-reap-tests--setsid
                                                      (list "sh" "-c" "sh -c 'sleep 30 & wait' & wait" socket)))
                              children)
                        (romacs-agent-marks-reap-tests--pid-of socket)))
           (harness (and host (romacs-agent-marks-reap-tests--child-of host)))
           (server (and harness (romacs-agent-marks-reap-tests--child-of harness))))
      (unwind-protect
          (progn
            (should (and host harness server))
            (romacs-agent-marks-reap-tests--dir b :pid host :harness harness
                                                :settled romacs-agent--inactive-settlement)
            (should (eq (romacs-agent-tools--reap-host b) 'reaped))
            (should (romacs-agent-marks-reap-tests--gone-p host))
            (should (romacs-agent-marks-reap-tests--gone-p harness))
            (should (romacs-agent-marks-reap-tests--gone-p server))
            (should (process-live-p stranger))
            (should-not systemctl))
        ;; Left running by a failure: its group, while it is still this one.
        (when (and host (string-search socket (or (alist-get 'args (process-attributes host)) "")))
          (signal-process (- host) 'KILL))))))

(ert-deftest romacs-agent-marks-reap-a-detached-host-s-reparented-shell-keeps-it ()
  ;; A shell its harness started through a subshell that exited is no
  ;; descendant of its supervisor any more, but still in the process
  ;; group a stop would end: work goes on, and it is not stopped.
  (let ((working-p (symbol-function 'romacs-agent-tools--working-p)))
    (romacs-agent-marks-reap-tests--with
      (let* ((b romacs-agent-marks-reap-tests--b)
             (socket (romacs-agent--host-socket b))
             (host (progn (push (make-process
                                 :name "romacs-reap-setsid" :noquery t :connection-type 'pipe
                                 :command (romacs-agent-marks-reap-tests--setsid
                                           (list "python3" "-c"
                                                 (concat "import subprocess, time; "
                                                         "subprocess.run(['sh', '-c', '(sh -c \"sleep 30; :\" &)']); "
                                                         "time.sleep(30)")
                                                 socket)))
                                children)
                          (romacs-agent-marks-reap-tests--pid-of socket)))
             (shell (and host (romacs-agent-marks-reap-tests--in-group host romacs-agent-tools--shells))))
        (unwind-protect
            (cl-letf (((symbol-function 'romacs-agent-tools--working-p) working-p))
              (should (and host shell))
              (should-not (eql (alist-get 'ppid (process-attributes shell)) host))
              (romacs-agent-marks-reap-tests--dir b :pid host :settled romacs-agent--inactive-settlement)
              (should (romacs-agent-tools--working-p (romacs-agent--make :id b :dir (expand-file-name b (romacs-agent--state-root)))))
              (should-not (romacs-agent-tools--reap-host b))
              (should (eql (signal-process host 0) 0))
              (should (eql (signal-process shell 0) 0)))
          (when (and host (string-search socket (or (alist-get 'args (process-attributes host)) "")))
            (signal-process (- host) 'KILL)))))))

(defun romacs-agent-marks-reap-tests--in-group (leader names)
  "The pid of a process named one of NAMES in LEADER's process group, not
LEADER, waited for, or nil.  A list of names, as macOS's `sh' runs as
the shell it selects (`bash')."
  (let ((end (+ (float-time) 5)) (found nil))
    (while (and (not (setq found (cl-find-if (lambda (pid)
                                               (let ((attributes (process-attributes pid)))
                                                 (and (/= pid leader) (eql (alist-get 'pgrp attributes) leader)
                                                      (member (alist-get 'comm attributes) names)
                                                      (not (equal (alist-get 'state attributes) "Z")))))
                                             (list-system-processes))))
                (< (float-time) end))
      (accept-process-output nil 0.02))
    found))

(provide 'romacs-agent-marks-reap-tests)
;;; romacs-agent-marks-reap-tests.el ends here

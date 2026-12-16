;;; romacs-agent-task-read-tests.el --- What a lead reads of the tasks it manages -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; romacs_task_read pages a task's latest history as T3 Code's
;; thread_read does; romacs_task_status says what a task does now and
;; what works under it; romacs_task_list filters tasks and counts their
;; workers.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'json)
(let ((load-path (cons (file-name-directory load-file-name) load-path)))
  (require 'romacs-agent-test-stored))
(let ((romacs-mcp-call-function romacs-mcp-call-function)
      (romacs-mcp-tools (copy-alist romacs-mcp-tools)))
  (require 'romacs-agent-tools)
  (require 'romacs-agent-summary)
  (require 'romacs-agent-task-read)
  (require 'romacs-agent-remote)
  (require 'romacs-agent-claude)
  (require 'romacs-agent-codex))

(defconst romacs-agent-task-read-tests--lead "1ead0000-0000-4000-8000-0000000000aa")

(defun romacs-agent-task-read-tests--session (id &rest fields)
  "Register and index session ID, with FIELDS, idle in its own directory."
  (let ((session (apply #'romacs-agent--make
                        (append fields (list :id id :harness 'codex :provider "codex" :title id :state 'idle
                                             :cwd "/var/tmp/" :dir (expand-file-name id (romacs-agent--state-root)))))))
    (make-directory (romacs-agent-dir session) t)
    (puthash id session romacs-agent--sessions)
    (romacs-agent--index session)
    session))

(defmacro romacs-agent-task-read-tests--with (&rest body)
  "BODY with a private store and sessions, the lead calling."
  (declare (indent 0))
  `(romacs-agent-test-with-store
     (let ((romacs-agent--sessions (make-hash-table :test #'equal))
           (romacs-agent--children (make-hash-table :test #'equal))
           (romacs-agent--summaries (make-hash-table :test #'equal))
           (romacs-agent-tools--pending (make-hash-table :test #'equal))
           (romacs-agent-tools--answered (make-hash-table :test #'equal))
           (romacs-agent-watch--watches (make-hash-table :test #'equal))
           (romacs-agent-event-functions nil)
           (romacs-mcp--active nil)
           (romacs-mcp-failure-functions nil)
           (romacs-mcp-full-access t))
       (romacs-agent-task-read-tests--session romacs-agent-task-read-tests--lead :title "Lead")
       (cl-letf (((symbol-function 'romacs-agent-tools--caller) (lambda () romacs-agent-task-read-tests--lead))
                 ((symbol-function 'romacs-agent--keep-models) #'ignore)
                 ((symbol-function 'romacs-agent--note) #'ignore))
         ,@body))))

(defun romacs-agent-task-read-tests--envelope (name arguments)
  "MCP tool NAME's envelope for ARGUMENTS, a plist of keys and values."
  (romacs-mcp--call (romacs-mcp--object "name" name "arguments" (apply #'romacs-mcp--object arguments)) nil))

(defun romacs-agent-task-read-tests--call (name &rest arguments)
  "MCP tool NAME's answer to ARGUMENTS, decoded."
  (let* ((envelope (romacs-agent-task-read-tests--envelope name arguments))
         (text (gethash "text" (aref (gethash "content" envelope) 0))))
    ;; A refusal's text in the failure, should it be one.
    (should (equal (cons (gethash "isError" envelope) text) (cons :false text)))
    (json-parse-string text :null-object :null :false-object :false)))

(defun romacs-agent-task-read-tests--refused (name &rest arguments)
  "MCP tool NAME's refusal of ARGUMENTS, its text."
  (let ((envelope (romacs-agent-task-read-tests--envelope name arguments)))
    (should (eq (gethash "isError" envelope) t))
    (gethash "text" (aref (gethash "content" envelope) 0))))

(defun romacs-agent-task-read-tests--args (&rest pairs)
  "PAIRS as romacs_task_read's arguments."
  (apply #'romacs-mcp--object pairs))

(defun romacs-agent-task-read-tests--field (objects key)
  "KEY of each of OBJECTS, a vector of objects, as a list."
  (mapcar (lambda (object) (gethash key object)) objects))

;;; Items: messages and activity

(defconst romacs-agent-task-read-tests--events
  `((:type input :text "Do it" :seq 1 :time 10.0)
    (:type delta :text "Look" :seq 2) (:type delta :text "ing." :seq 3) (:type message-end :seq 4)
    (:type tool :state started :id "t1" :name "Bash" :input ,(romacs-mcp--object "command" "ls") :seq 5)
    (:type tool :state started :id "t2" :name "Read" :parent "t1" :seq 5)
    (:type status :text "requesting" :seq 6)
    (:type tool :state completed :id "t1" :output "a\nb" :seq 7)
    (:type compacted :text "the summary" :seq 8)
    (:type done :text "All done." :seq 9)
    (:type input :text "hi" :seq 10 :messages ((:from (:name "lead") :kind "parent" :text "hi")))
    (:type delta :text "Work" :seq 11))
  "A history: a turn with a message, a tool call (and one under it) and a
compaction, its end; then another session's message, and a reply still
streaming.")

(ert-deftest romacs-agent-task-read-views ()
  (let ((messages (romacs-agent-task-read-items romacs-agent-task-read-tests--events "messages"))
        (activity (romacs-agent-task-read-items romacs-agent-task-read-tests--events "activity")))
    (should (equal (mapcar (lambda (item) (list (plist-get item :type) (plist-get item :status) (plist-get item :text)))
                           messages)
                   '(("user" "completed" "Do it") ("assistant" "completed" "Looking.")
                     ("assistant" "completed" "All done.") ("message" "completed" "hi")
                     ("assistant" "streaming" "Work"))))
    (should (equal (plist-get (nth 3 messages) :title) "From lead (parent)"))
    ;; Activity adds the top tool call, ended, the compaction and the
    ;; turn's end; neither the call under it nor a bare state.
    (should (equal (mapcar (lambda (item) (plist-get item :type)) activity)
                   '("user" "assistant" "tool" "notice" "assistant" "turn" "message" "assistant")))
    (let ((tool (nth 2 activity)))
      (should (equal (plist-get tool :id) "tool:t1"))
      (should (equal (plist-get tool :title) "Bash ls"))
      (should (equal (plist-get tool :status) "completed"))
      (should (equal (plist-get tool :text) "a\nb")))
    (should (equal (plist-get (nth 3 activity) :title) "compacted"))
    ;; An item's id is its record's place: the same in either view.
    (should (equal (mapcar (lambda (item) (plist-get item :id)) messages)
                   '("user:s1" "assistant:s2" "assistant:s9" "message:s10" "assistant:s11")))
    (should (cl-subsetp (mapcar (lambda (item) (plist-get item :id)) messages)
                        (mapcar (lambda (item) (plist-get item :id)) activity) :test #'equal))))

(ert-deftest romacs-agent-task-read-a-failed-turn ()
  ;; Its failure is no reply: activity says the turn failed, and why.
  (let ((events '((:type input :text "Go" :seq 1) (:type done :error t :text "Usage limit" :seq 2))))
    (should (equal (mapcar (lambda (item) (plist-get item :type)) (romacs-agent-task-read-items events "messages"))
                   '("user")))
    (let ((turn (car (last (romacs-agent-task-read-items events "activity")))))
      (should (equal (plist-get turn :type) "turn"))
      (should (equal (plist-get turn :status) "failed"))
      (should (equal (plist-get turn :text) "Usage limit")))))

(ert-deftest romacs-agent-task-read-ids-hold-as-history-grows ()
  (let* ((events romacs-agent-task-read-tests--events)
         (before (romacs-agent-task-read-items (seq-take events 8) "activity"))
         (after (romacs-agent-task-read-items events "activity")))
    (should (equal (mapcar (lambda (item) (plist-get item :id)) before)
                   (mapcar (lambda (item) (plist-get item :id)) (seq-take after (length before)))))
    ;; Two items from one record are told apart.
    (let ((items (romacs-agent-task-read-items
                  '((:type input :text "a" :at (0 . 7)) (:type input :text "b" :at (0 . 7))) "messages")))
      (should (equal (mapcar (lambda (item) (plist-get item :id)) items) '("user:a0.7" "user:a0.7#1"))))))

;;; A page of items

(defun romacs-agent-task-read-tests--items (n)
  "N user items, the Kth saying mK."
  (romacs-agent-task-read-items
   (cl-loop for k from 1 to n collect (list :type 'input :text (format "m%d" k) :seq k)) "messages"))

(defun romacs-agent-task-read-tests--page (items &rest pairs)
  "The page of ITEMS PAIRS ask for."
  (romacs-agent-task-read-page items nil (apply #'romacs-agent-task-read-tests--args pairs)))

(ert-deftest romacs-agent-task-read-pages ()
  (let ((items (romacs-agent-task-read-tests--items 30)))
    ;; Newest first by default: the latest 20, chronological.
    (let ((page (romacs-agent-task-read-tests--page items)))
      (should (equal (romacs-agent-task-read-tests--field (gethash "items" page) "position") (number-sequence 10 29)))
      (should (= (gethash "totalItems" page) 30))
      (should (= (gethash "earlierPosition" page) 10))
      (should (= (gethash "nextPosition" page) 29))
      (should (eq (gethash "hasMore" page) :false))
      (should (eq (gethash "historyCut" page) :false))
      (should (eq (gethash "note" page) :null)))
    ;; Older, before the earliest seen.
    (let ((page (romacs-agent-task-read-tests--page items "before" 10)))
      (should (equal (romacs-agent-task-read-tests--field (gethash "items" page) "text")
                     (mapcar (lambda (k) (format "m%d" k)) (number-sequence 1 10))))
      (should (eq (gethash "earlierPosition" page) :null))
      (should (eq (gethash "hasMore" page) t)))
    ;; Forward from the start, and on from where that left off.
    (let ((page (romacs-agent-task-read-tests--page items "after" -1 "limit" 5)))
      (should (equal (romacs-agent-task-read-tests--field (gethash "items" page) "position") '(0 1 2 3 4)))
      (should (eq (gethash "hasMore" page) t))
      (let ((next (romacs-agent-task-read-tests--page items "after" (gethash "nextPosition" page) "limit" 5)))
        (should (equal (romacs-agent-task-read-tests--field (gethash "items" next) "position") '(5 6 7 8 9)))
        (should (= (gethash "earlierPosition" next) 5))))
    ;; A limit past the maximum is clamped, not refused.
    (should (= (length (gethash "items" (romacs-agent-task-read-tests--page (romacs-agent-task-read-tests--items 150)
                                                                            "limit" 500)))
               100))
    ;; Past the end: nothing, nowhere to go on from.
    (let ((page (romacs-agent-task-read-tests--page items "after" 29)))
      (should (equal (gethash "items" page) []))
      (should (eq (gethash "nextPosition" page) :null)))))

(ert-deftest romacs-agent-task-read-cut-items-read-on ()
  (let* ((long (mapconcat (lambda (k) (format "%04d" k)) (number-sequence 1 60) ""))
         (items (romacs-agent-task-read-items `((:type input :text "short" :seq 1) (:type input :text ,long :seq 2))
                                              "messages"))
         (page (romacs-agent-task-read-tests--page items "maxCharsPerItem" 100))
         (cut (aref (gethash "items" page) 1)))
    (should (= (length long) 240))
    (should (eq (gethash "textTruncated" (aref (gethash "items" page) 0)) :false))
    (should (eq (gethash "textTruncated" cut) t))
    (should (equal (gethash "text" cut) (substring long 0 100)))
    (should (= (gethash "nextTextOffset" cut) 100))
    (should (stringp (gethash "note" page)))
    ;; Its id and the offset read the rest, a page at a time.
    (let* ((second (romacs-agent-task-read-tests--page items "itemId" (gethash "itemId" cut) "textOffset" 100
                                                       "maxCharsPerItem" 100))
           (part (aref (gethash "items" second) 0)))
      (should (= (length (gethash "items" second)) 1))
      (should (equal (gethash "text" part) (substring long 100 200)))
      (let ((last (aref (gethash "items" (romacs-agent-task-read-tests--page
                                         items "itemId" (gethash "itemId" cut)
                                         "textOffset" (gethash "nextTextOffset" part) "maxCharsPerItem" 100))
                        0)))
        (should (equal (gethash "text" last) (substring long 200)))
        (should (eq (gethash "textTruncated" last) :false))
        (should (eq (gethash "nextTextOffset" last) :null))))
    ;; A maximum below the least is raised to it.
    (should (= (length (gethash "text" (aref (gethash "items" (romacs-agent-task-read-tests--page
                                                               items "maxCharsPerItem" 5))
                                             1)))
               100))
    (should-error (romacs-agent-task-read-tests--page items "itemId" "user:s99") :type 'user-error)))

;;; Read from a harness's own log

(defun romacs-agent-task-read-tests--claude-line (&rest fields)
  "A Claude Code transcript line of FIELDS."
  (concat (json-serialize (apply #'romacs-mcp--object fields)) "\n"))

(defun romacs-agent-task-read-tests--claude-call (prompt uuid tool)
  "A Claude Code turn begun: PROMPT (line UUID), then a Bash call TOOL (an
id) still running."
  (let ((o #'romacs-mcp--object))
    (concat
     (romacs-agent-task-read-tests--claude-line
      "type" "user" "uuid" uuid "timestamp" "2026-12-06T10:00:00Z"
      "message" (funcall o "role" "user" "content" prompt))
     (romacs-agent-task-read-tests--claude-line
      "type" "assistant" "timestamp" "2026-12-06T10:00:01Z"
      "message" (funcall o "id" (concat "m-" tool) "model" "claude-opus-5-5"
                         "content" (vector (funcall o "type" "tool_use" "id" tool "name" "Bash"
                                                    "input" (funcall o "command" "make check"))))))))

(defun romacs-agent-task-read-tests--claude-reply (tool reply)
  "A Claude Code turn going on: call TOOL's result, then REPLY."
  (let ((o #'romacs-mcp--object))
    (concat
     (romacs-agent-task-read-tests--claude-line
      "type" "user" "timestamp" "2026-12-06T10:00:02Z"
      "message" (funcall o "role" "user"
                         "content" (vector (funcall o "type" "tool_result" "tool_use_id" tool "content" "passed"))))
     (romacs-agent-task-read-tests--claude-line
      "type" "assistant" "timestamp" "2026-12-06T10:00:03Z"
      "message" (funcall o "id" (concat "r-" tool) "model" "claude-opus-5-5"
                         "content" (vector (funcall o "type" "text" "text" reply)))))))

(defun romacs-agent-task-read-tests--claude-turn (prompt uuid tool reply)
  "A Claude Code turn: PROMPT (line UUID), a Bash call TOOL (an id) and its
result, then REPLY."
  (concat (romacs-agent-task-read-tests--claude-call prompt uuid tool)
          (romacs-agent-task-read-tests--claude-reply tool reply)))

(defmacro romacs-agent-task-read-tests--claude-session (session segments &rest body)
  "BODY with SESSION a Claude session over SEGMENTS (a list of ids under a
private config dir CFG, bound), its log LOG the first's file, and ROOT."
  (declare (indent 2))
  `(let* ((root (make-temp-file "romacs-task-read-" t))
          (cfg (expand-file-name "claude-home" root))
          (log (expand-file-name (format "projects/-tmp/%s.jsonl" (car ,segments)) cfg))
          (,session (romacs-agent--make :id "task-read-claude" :harness 'claude :provider "claude"
                                        :config-dir cfg :harness-session (car (last ,segments))
                                        :cwd root :state 'ended)))
     (ignore root cfg log)
     (unwind-protect
         (progn
           (romacs-agent--set-segments
            ,session (mapcar (lambda (id) (list :harness 'claude :config-dir cfg :id id)) ,segments))
           (make-directory (file-name-directory log) t)
           ,@body)
       (delete-directory root t))))

(defun romacs-agent-task-read-tests--read (session &rest pairs)
  "The page of SESSION's history PAIRS ask for."
  (romacs-agent-task-read session (apply #'romacs-agent-task-read-tests--args pairs)))

(ert-deftest romacs-agent-task-read-a-harness-log ()
  (romacs-agent-task-read-tests--claude-session session '("c1a0de00-0000-4000-8000-000000000001")
    (write-region (romacs-agent-task-read-tests--claude-turn "Check it" "u1" "tool-1" "It passes.")
                  nil log nil 'silent)
    (let* ((page (romacs-agent-task-read-tests--read session "view" "activity"))
           (items (gethash "items" page)))
      ;; The log's end is no turn end: the turn shows ended once a record
      ;; says so.
      (should (equal (romacs-agent-task-read-tests--field items "type") '("user" "tool" "assistant")))
      (should (equal (gethash "text" (aref items 0)) "Check it"))
      (should (equal (gethash "title" (aref items 1)) "Bash make check"))
      (should (equal (gethash "status" (aref items 1)) "completed"))
      (should (equal (gethash "text" (aref items 1)) "passed"))
      (should (equal (gethash "text" (aref items 2)) "It passes."))
      (should (equal (gethash "status" (aref items 2)) "completed"))
      (should (eq (gethash "historyCut" page) :false))
      ;; It goes on: the items read stay where they were, and reading on
      ;; from the last gives the new ones alone.
      (write-region (romacs-agent-task-read-tests--claude-turn "Again" "u2" "tool-2" "Still passes.")
                    nil log t 'silent)
      (let ((next (romacs-agent-task-read-tests--read session "view" "activity"
                                                      "after" (gethash "nextPosition" page)))
            (all (romacs-agent-task-read-tests--read session "view" "activity")))
        (should (equal (romacs-agent-task-read-tests--field (gethash "items" next) "type")
                       '("turn" "user" "tool" "assistant")))
        (should (equal (romacs-agent-task-read-tests--field (gethash "items" next) "text")
                       '(:null "Again" "passed" "Still passes.")))
        (should (equal (seq-take (romacs-agent-task-read-tests--field (gethash "items" all) "itemId") 3)
                       (romacs-agent-task-read-tests--field items "itemId")))))))

;; A turn read mid-call: the log's end is no turn end, so reading on
;; from where that read stopped gives its reply, and no id moves.
(ert-deftest romacs-agent-task-read-mid-turn-reads-on ()
  (romacs-agent-task-read-tests--claude-session session '("c1a0de00-0000-4000-8000-000000000011")
    (write-region (romacs-agent-task-read-tests--claude-call "Check it" "u1" "tool-1") nil log nil 'silent)
    (let* ((page (romacs-agent-task-read-tests--read session "view" "activity"))
           (items (gethash "items" page)))
      (should (equal (romacs-agent-task-read-tests--field items "type") '("user" "tool")))
      (should (equal (gethash "status" (aref items 1)) "running"))
      (write-region (romacs-agent-task-read-tests--claude-reply "tool-1" "It passes.") nil log t 'silent)
      (let ((next (romacs-agent-task-read-tests--read session "view" "activity"
                                                      "after" (gethash "nextPosition" page))))
        (should (equal (romacs-agent-task-read-tests--field (gethash "items" next) "text") '("It passes."))))
      ;; The next prompt ends the turn: its end comes after what was read.
      (write-region (romacs-agent-task-read-tests--claude-call "Again" "u2" "tool-2") nil log t 'silent)
      (let ((all (gethash "items" (romacs-agent-task-read-tests--read session "view" "activity"))))
        (should (equal (romacs-agent-task-read-tests--field all "type")
                       '("user" "tool" "assistant" "turn" "user" "tool")))
        (should (equal (seq-take (romacs-agent-task-read-tests--field all "itemId") 2)
                       (romacs-agent-task-read-tests--field items "itemId")))
        (should (equal (gethash "status" (aref all 1)) "completed"))))))

;; The same of a Codex rollout: its reader too ends a turn at its end.
(ert-deftest romacs-agent-task-read-a-codex-turn-mid-call ()
  (let* ((root (make-temp-file "romacs-task-read-" t))
         (cfg (expand-file-name "codex-home" root))
         (id "01999999-1111-4111-8111-000000000051")
         (log (expand-file-name (format "sessions/2026/12/06/rollout-2026-%s.jsonl" id) cfg))
         (session (romacs-agent--make :id "task-read-codex" :harness 'codex :provider "codex" :config-dir cfg
                                      :harness-session id :cwd root :state 'ended)))
    (cl-flet ((add (&rest lines)
                (dolist (line lines) (puthash "timestamp" "2026-12-06T10:00:00Z" line))
                (write-region (mapconcat (lambda (line) (concat (json-serialize line) "\n")) lines "")
                              nil log t 'silent))
              (o (&rest fields) (apply #'romacs-mcp--object fields)))
      (unwind-protect
          (progn
            (romacs-agent--set-segments session (list (list :harness 'codex :config-dir cfg :id id)))
            (make-directory (file-name-directory log) t)
            (add (o "type" "session_meta" "payload" (o "id" id))
                 (o "type" "event_msg" "payload" (o "type" "task_started" "turn_id" "t1"))
                 (o "type" "event_msg" "payload" (o "type" "user_message" "message" "Check it"))
                 (o "type" "response_item" "payload" (o "type" "function_call" "name" "exec_command" "call_id" "c1"
                                                         "arguments" "{\"cmd\":\"make check\"}")))
            (let* ((page (romacs-agent-task-read-tests--read session "view" "activity"))
                   (items (gethash "items" page)))
              (should (equal (romacs-agent-task-read-tests--field items "type") '("user" "tool")))
              (add (o "type" "response_item" "payload" (o "type" "function_call_output" "call_id" "c1" "output" "passed"))
                   (o "type" "response_item" "payload" (o "type" "message" "role" "assistant"
                                                           "content" (vector (o "type" "output_text" "text" "It passes.")))))
              (let ((next (gethash "items" (romacs-agent-task-read-tests--read
                                            session "view" "activity" "after" (gethash "nextPosition" page)))))
                (should (equal (romacs-agent-task-read-tests--field next "text") '("It passes.")))
                (should (equal (gethash "status" (aref next 0)) "completed")))
              ;; Its task_complete is the harness's own: the turn ends,
              ;; nothing after it.
              (add (o "type" "event_msg" "payload" (o "type" "task_complete" "turn_id" "t1")))
              (let ((ended (gethash "items" (romacs-agent-task-read-tests--read session "view" "activity"))))
                (should (equal (romacs-agent-task-read-tests--field ended "type") '("user" "tool" "assistant" "turn")))
                (should (equal (gethash "status" (aref ended 3)) "completed")))
              (add (o "type" "event_msg" "payload" (o "type" "task_started" "turn_id" "t2"))
                   (o "type" "event_msg" "payload" (o "type" "user_message" "message" "Again")))
              (let ((all (gethash "items" (romacs-agent-task-read-tests--read session "view" "activity"))))
                (should (equal (romacs-agent-task-read-tests--field all "type") '("user" "tool" "assistant" "turn" "user")))
                (should (equal (seq-take (romacs-agent-task-read-tests--field all "itemId") 2)
                               (romacs-agent-task-read-tests--field items "itemId"))))))
        (delete-directory root t)))))

;; The newest segment is the current conversation: an older log is never
;; read as it, and the page says history was left out.
(ert-deftest romacs-agent-task-read-a-missing-renewed-log ()
  (romacs-agent-task-read-tests--claude-session session
      '("c1a0de00-0000-4000-8000-000000000021" "c1a0de00-0000-4000-8000-000000000022")
    (write-region (romacs-agent-task-read-tests--claude-turn "Old" "u1" "tool-1" "Old reply.") nil log nil 'silent)
    (let ((page (romacs-agent-task-read-tests--read session)))
      (should (equal (gethash "items" page) []))
      (should (eq (gethash "historyCut" page) t)))))

(ert-deftest romacs-agent-task-read-a-renewed-log-not-yet-written ()
  ;; Missing, or still empty (of the same harness, read as one run with
  ;; the old, or of another), the newest log gives way to the journal, the
  ;; rest said to be left out.
  (dolist (newest '(missing same-empty empty))
    (romacs-agent-task-read-tests--claude-session session
        '("c1a0de00-0000-4000-8000-000000000041" "c1a0de00-0000-4000-8000-000000000042")
      (write-region (romacs-agent-task-read-tests--claude-turn "Old" "u1" "tool-1" "Old reply.") nil log nil 'silent)
      (when (eq newest 'same-empty)
        (write-region "" nil (expand-file-name "projects/-tmp/c1a0de00-0000-4000-8000-000000000042.jsonl" cfg)))
      (when (eq newest 'empty)
        (let ((id "01999999-1111-4111-8111-000000000042"))
          (romacs-agent--set-segments
           session (list (car (romacs-agent-segments session)) (list :harness 'codex :config-dir cfg :id id)))
          (make-directory (expand-file-name "sessions/2026/12/06" cfg) t)
          (write-region "" nil (expand-file-name (format "sessions/2026/12/06/rollout-2026-%s.jsonl" id) cfg))))
      (setf (romacs-agent-dir session) (expand-file-name "state" root))
      (make-directory (romacs-agent-dir session))
      (romacs-agent-task-read-tests--journal (romacs-agent-dir session))
      (let ((page (romacs-agent-task-read-tests--read session)))
        (should (equal (romacs-agent-task-read-tests--field (gethash "items" page) "text") '("Review it" "Done.")))
        (should (eq (gethash "historyCut" page) t))))))

(ert-deftest romacs-agent-task-read-a-switch-to-agy ()
  (romacs-agent-task-read-tests--claude-session claude '("c1a0de00-0000-4000-8000-000000000031")
    (write-region (romacs-agent-task-read-tests--claude-turn "Old" "u1" "tool-1" "Old reply.") nil log nil 'silent)
    (let ((session (romacs-agent--make :id "task-read-agy" :harness 'agy :provider "agy" :cwd root
                                       :dir (expand-file-name "agy" root) :state 'ended
                                       :tools (make-hash-table :test #'equal)
                                       :streamed (make-hash-table :test #'equal))))
      (romacs-agent--set-segments session (append (romacs-agent-segments claude)
                                                  (list (list :harness 'agy :id "agy-conversation"))))
      (make-directory (romacs-agent-dir session) t)
      (romacs-agent-task-read-tests--agy-journal (expand-file-name "journal.jsonl" (romacs-agent-dir session)))
      (let ((page (romacs-agent-task-read-tests--read session)))
        (should (equal (romacs-agent-task-read-tests--field (gethash "items" page) "text")
                       '("agy prompt" "agy reply")))
        (should (eq (gethash "historyCut" page) t))))))

(defun romacs-agent-task-read-tests--agy-journal (path)
  "Write at PATH an agy journal of one turn: a prompt and its reply."
  (let ((o #'romacs-mcp--object) (seq 0))
    (with-temp-file path
      (dolist (record (list (list "in" (funcall o "id" "p1" "method" "session/prompt" "romacsRequest" 1
                                                "params" (funcall o "prompt" (vector (funcall o "type" "text" "text" "agy prompt")))))
                            (list "out" (funcall o "method" "session/update"
                                                 "params" (funcall o "update" (funcall o "sessionUpdate" "agent_message_chunk"
                                                                                        "content" (funcall o "type" "text" "text" "agy reply")))))
                            (list "out" (funcall o "id" "p1" "result" (funcall o "stopReason" "end_turn")))))
        (insert (json-serialize (funcall o (car record) (cadr record) "seq" (cl-incf seq) "t" 1.0)) "\n")))))

;; A live ring host: its harness's own log, as far as written, never the
;; ring over it, so what was read stays as it was; the ring alone when
;; there is no log (agy, or a harness yet to write one).
(defun romacs-agent-task-read-tests--ring ()
  "A ring host's snapshot: a prompt and a reply in its ring."
  (let ((o #'romacs-mcp--object))
    (list :meta (funcall o "ring" t)
          :records
          (list (funcall o "seq" 41 "t" 1794600000.5
                         "in" (funcall o "type" "user" "romacsRequest" 2
                                       "message" (funcall o "role" "user" "content" "Next")))
                (funcall o "seq" 42 "t" 1794600001.5
                         "out" (funcall o "type" "assistant" "parent_tool_use_id" :null
                                        "message" (funcall o "id" "m9" "content"
                                                           (vector (funcall o "type" "text" "text" "Working on it.")))))))))

(defun romacs-agent-task-read-tests--live (session)
  "Texts of SESSION's history as read while it is a live ring host, and
whether its ring was asked."
  (let ((asked nil))
    (cl-letf (((symbol-function 'romacs-agent--live-host-p) (lambda (_) t))
              ((symbol-function 'romacs-agent--fetch-ring)
               (lambda (_) (setq asked t) (romacs-agent-task-read-tests--ring))))
      (list (romacs-agent-task-read-tests--field
             (gethash "items" (romacs-agent-task-read session (romacs-agent-task-read-tests--args))) "text")
            asked))))

(ert-deftest romacs-agent-task-read-a-live-ring-host ()
  (let* ((root (make-temp-file "romacs-task-read-" t))
         (cfg (expand-file-name "claude-home" root))
         (id "c1a0de00-0000-4000-8000-000000000002")
         (log (expand-file-name (format "projects/-tmp/%s.jsonl" id) cfg)))
    (unwind-protect
        (let ((logged (romacs-agent--make :id "task-read-ring" :harness 'claude :provider "claude"
                                          :config-dir cfg :harness-session id :cwd root :state 'running))
              ;; Its harness has written no log yet.
              (ring-only (romacs-agent--make :id "task-read-ring-only" :harness 'claude :provider "claude"
                                             :cwd root :state 'running :tools (make-hash-table :test #'equal)
                                             :streamed (make-hash-table :test #'equal))))
          (romacs-agent--set-segments logged (list (list :harness 'claude :config-dir cfg :id id)))
          (make-directory (file-name-directory log) t)
          (write-region (concat (romacs-agent-task-read-tests--claude-turn "Check it" "u1" "tool-1" "It passes.")
                                (romacs-agent-task-read-tests--claude-turn "Later" "u2" "tool-2" "Later."))
                        nil log nil 'silent)
          (should (equal (romacs-agent-task-read-tests--live logged)
                         '(("Check it" "It passes." "Later" "Later.") nil)))
          (should (equal (romacs-agent-task-read-tests--live ring-only)
                         '(("Next" "Working on it.") t))))
      (delete-directory root t))))

;;; Through MCP: a journal's task, the caller's own session

(defun romacs-agent-task-read-tests--journal (dir)
  "Record in DIR a Claude Code run whose one turn ended saying \"Done.\"."
  (let ((seq 0) (coding-system-for-write 'utf-8-unix))
    (cl-flet ((record (key value) (romacs-mcp--object key value "seq" (cl-incf seq) "t" (+ 1794600000.25 seq)))
              (o (&rest fields) (apply #'romacs-mcp--object fields)))
      (write-region
       (mapconcat
        (lambda (record) (concat (romacs-agent--json record) "\n"))
        (list (record "note" (o "type" "run"))
              (record "out" (o "type" "system" "subtype" "init" "session_id" "native-1"
                               "model" "claude-opus-5-5" "permissionMode" "default"))
              (record "in" (o "type" "user" "romacsRequest" 1 "message" (o "role" "user" "content" "Review it")))
              (record "out" (o "type" "assistant" "parent_tool_use_id" :null
                                "message" (o "id" "m1" "content" (vector (o "type" "text" "text" "Done.")))))
              (record "out" (o "type" "result" "result" "Done." "total_cost_usd" 0.5)))
        "")
       nil (expand-file-name "journal.jsonl" dir) nil 'silent))))

(ert-deftest romacs-agent-task-read-a-journal-through-mcp ()
  (romacs-agent-task-read-tests--with
    (let* ((id "7a5c0000-0000-4000-8000-0000000000bb")
           (dir (expand-file-name id (romacs-agent--state-root))))
      (make-directory dir t)
      (romacs-agent--write-json
       (expand-file-name "manifest.json" dir)
       (romacs-mcp--object "id" id "harness" "claude" "provider" "claude" "cwd" "/var/tmp/" "title" "Reviewer"
                           "titleAuto" :false "argv" [] "options" (romacs-mcp--object "parent" romacs-agent-task-read-tests--lead)
                           "seenSeq" 0))
      (romacs-agent-task-read-tests--journal dir)
      ;; Named by a prefix: loaded, read from its journal.
      (let* ((answer (romacs-agent-task-read-tests--call "romacs_task_read" "taskId" (substring id 0 8)))
             (task (gethash "task" answer)))
        (should (equal (gethash "taskId" task) id))
        (should-not (gethash "result" task))
        (should (= (gethash "resultChars" task) 5))
        (should (equal (gethash "stateKey" task) "detached"))
        (should (equal (romacs-agent-task-read-tests--field (gethash "items" answer) "text") '("Review it" "Done.")))
        (should (equal (romacs-agent-task-read-tests--field (gethash "items" answer) "type") '("user" "assistant"))))
      (should (string-match-p "view must be"
                              (romacs-agent-task-read-tests--refused "romacs_task_read" "taskId" id "view" "everything"))))))

(defun romacs-agent-task-read-tests--more (dir from prompt reply)
  "Add to DIR's journal a Claude Code turn, PROMPT answered by REPLY, its
records from seq FROM on."
  (let ((seq (1- from)) (coding-system-for-write 'utf-8-unix))
    (cl-flet ((record (key value) (romacs-mcp--object key value "seq" (cl-incf seq) "t" (+ 1794600000.25 seq)))
              (o (&rest fields) (apply #'romacs-mcp--object fields)))
      (write-region
       (mapconcat
        (lambda (record) (concat (romacs-agent--json record) "\n"))
        (list (record "in" (o "type" "user" "romacsRequest" from "message" (o "role" "user" "content" prompt)))
              (record "out" (o "type" "assistant" "parent_tool_use_id" :null
                                "message" (o "id" (format "m%d" from) "content" (vector (o "type" "text" "text" reply)))))
              (record "out" (o "type" "result" "result" reply "total_cost_usd" 0.5)))
        "")
       nil (expand-file-name "journal.jsonl" dir) t 'silent))))

;; An old chat's records in SQLite and its journal past them read as one
;; history, whether its import kept the journal or it began anew.
(ert-deftest romacs-agent-task-read-across-the-sqlite-seam ()
  (dolist (keep '(t nil))
    (romacs-agent-task-read-tests--with
      (let* ((session (romacs-agent-task-read-tests--session
                       "01dc0000-0000-4000-8000-0000000000cc" :harness 'claude :provider "claude"))
             (dir (romacs-agent-dir session)))
        (romacs-agent-task-read-tests--journal dir)
        (romacs-agent-test-import session keep)
        (romacs-agent-task-read-tests--more dir 6 "Next" "Done again.")
        (let ((page (romacs-agent-task-read-tests--read session)))
          (should (equal (romacs-agent-task-read-tests--field (gethash "items" page) "text")
                         '("Review it" "Done." "Next" "Done again.")))
          (should (eq (gethash "historyCut" page) :false)))))))

(defun romacs-agent-task-read-tests--long-turn (dir from n)
  "Add to DIR's journal one Claude Code turn from seq FROM on: a prompt
and N messages after it, still going on."
  (let ((seq (1- from)) (coding-system-for-write 'utf-8-unix))
    (cl-flet ((record (key value) (romacs-mcp--object key value "seq" (cl-incf seq) "t" (+ 1794600000.25 seq)))
              (o (&rest fields) (apply #'romacs-mcp--object fields)))
      (write-region
       (mapconcat
        (lambda (record) (concat (romacs-agent--json record) "\n"))
        (cons (record "in" (o "type" "user" "romacsRequest" from "message" (o "role" "user" "content" "Long")))
              (mapcar (lambda (k)
                        (record "out" (o "type" "assistant" "parent_tool_use_id" :null
                                         "message" (o "id" (format "m%d" k)
                                                      "content" (vector (o "type" "text" "text" (format "Step %d" k)))))))
                      (number-sequence 1 n)))
        "")
       nil (expand-file-name "journal.jsonl" dir) t 'silent))))

(ert-deftest romacs-agent-task-read-a-long-journal-past-the-seam ()
  ;; An old chat resumed into one long turn: its journal's end is read, a
  ;; page of it, and neither it nor SQLite is scanned for turns.
  (dolist (keep '(t nil))
    (romacs-agent-task-read-tests--with
      (let* ((session (romacs-agent-task-read-tests--session
                       "01dc0000-0000-4000-8000-0000000000dd" :harness 'claude :provider "claude"))
             (dir (romacs-agent-dir session))
             (romacs-agent-history-view-bytes 8192))
        (romacs-agent-task-read-tests--journal dir)
        (romacs-agent-test-import session keep)
        (romacs-agent-task-read-tests--long-turn dir 6 2000)
        (cl-letf (((symbol-function 'romacs-agent-tail-start) (lambda (&rest _) (error "Scanned for turns")))
                  ((symbol-function 'romacs-agent-events-seam) (lambda (&rest _) (error "Looked for the seam")))
                  ((symbol-function 'romacs-agent--read-journal-file) (lambda (&rest _) (error "Read whole"))))
          (let* ((page (romacs-agent-task-read-tests--read session "limit" 100))
                 (texts (romacs-agent-task-read-tests--field (gethash "items" page) "text")))
            (should (eq (gethash "historyCut" page) t))
            (should (equal (car (last texts)) "Step 2000"))
            (should-not (member "Review it" texts))))))))

(ert-deftest romacs-agent-task-read-a-cold-seam-past-a-huge-record ()
  ;; A record far past a page's bytes where SQLite and the journal meet:
  ;; the seam is never looked for in the journal, the page alone read.
  (dolist (keep '(t nil))
    (romacs-agent-task-read-tests--with
      (let* ((session (romacs-agent-task-read-tests--session
                       "01dc0000-0000-4000-8000-0000000000ee" :harness 'claude :provider "claude"))
             (dir (romacs-agent-dir session))
             (romacs-agent-history-view-bytes 65536))
        (romacs-agent-task-read-tests--journal dir)
        (romacs-agent-test-import session keep)
        (romacs-agent-task-read-tests--more dir 6 "Big" (make-string 300000 ?x))
        (romacs-agent-task-read-tests--more dir 9 "Next" "Done again.")
        (cl-letf (((symbol-function 'romacs-agent-events-seam) (lambda (&rest _) (error "Looked for the seam")))
                  ((symbol-function 'romacs-agent-events--line-at) (lambda (&rest _) (error "Probed the journal")))
                  ((symbol-function 'romacs-agent--read-journal-file) (lambda (&rest _) (error "Read whole"))))
          (let* ((page (romacs-agent-task-read-tests--read session))
                 (texts (romacs-agent-task-read-tests--field (gethash "items" page) "text")))
            ;; The page past a line over its bytes is short: its end.
            (should (equal (car (last texts)) "Done again."))
            (should-not (member "Review it" texts))
            (should (eq (gethash "historyCut" page) t))))))))

(defun romacs-agent-task-read-tests--switched (session)
  "Make old chat SESSION one begun under Codex, switched to Claude Code
at seq 6 (a run note in SQLite), a turn after it in SQLite (seqs 7-9)."
  (let ((dir (romacs-agent-dir session)) (o #'romacs-mcp--object))
    (romacs-agent--write-json (expand-file-name "manifest.json" dir)
                              (funcall o "id" (romacs-agent-id session) "harness" "claude" "startHarness" "codex"))
    (romacs-agent-task-read-tests--journal dir)
    (romacs-agent-test-import session)
    (cl-loop for (seq key value) in
             (list (list 6 "note" (funcall o "type" "run" "harness" "claude"))
                   (list 7 "in" (funcall o "type" "user" "romacsRequest" 7 "message" (funcall o "role" "user" "content" "Mid")))
                   (list 8 "out" (funcall o "type" "assistant" "parent_tool_use_id" :null
                                          "message" (funcall o "id" "m7" "content" (vector (funcall o "type" "text" "text" "Mid reply")))))
                   (list 9 "out" (funcall o "type" "result" "result" "Mid reply")))
             do (romacs-agent-test-append session (funcall o key value "seq" seq "t" (+ 1794600000.25 seq))))))

;; A session that switched harness: the harness its read's first record
;; ran under is found without searching its records.
(ert-deftest romacs-agent-task-read-a-switched-harness ()
  (dolist (gap '(nil t))
    (romacs-agent-task-read-tests--with
      (let* ((session (romacs-agent-task-read-tests--session
                       "01dc0000-0000-4000-8000-0000000000ff" :harness 'claude :provider "claude"))
             (dir (romacs-agent-dir session))
             (romacs-agent-history-view-bytes 8192)
             (romacs-agent-task-read--records 3))
        (romacs-agent-task-read-tests--switched session)
        (if gap (romacs-agent-task-read-tests--long-turn dir 10 2000)
          (romacs-agent-task-read-tests--more dir 10 "Next" "Done again."))
        (cl-letf (((symbol-function 'romacs-agent--harness-at) (lambda (&rest _) (error "Searched for a run note")))
                  ((symbol-function 'romacs-agent-events-seam) (lambda (&rest _) (error "Looked for the seam"))))
          (let* ((page (romacs-agent-task-read-tests--read session))
                 (texts (romacs-agent-task-read-tests--field (gethash "items" page) "text")))
            (if gap
                (should (equal (car (last texts)) "Step 2000"))
              ;; From SQLite's run note before them: Claude Code's.
              (should (equal texts '("Mid" "Mid reply" "Next" "Done again."))))
            (should (eq (gethash "historyCut" page) t))))))))

;; Cut inside SQLite: its first records ran under the harness SQLite's
;; run notes say, not the session's now.
(ert-deftest romacs-agent-task-read-a-cut-run-before-a-switch ()
  (romacs-agent-task-read-tests--with
    (let* ((session (romacs-agent-task-read-tests--session
                     "01dc0000-0000-4000-8000-0000000000fa" :harness 'claude :provider "claude"))
           (seq 0) (o #'romacs-mcp--object)
           (romacs-agent-task-read--records 20))
      (cl-flet ((line (key value) (romacs-agent--json (funcall o key value "seq" (cl-incf seq) "t" (+ 1794600000.25 seq)))))
        (romacs-agent--write-json (expand-file-name "manifest.json" (romacs-agent-dir session))
                                  (funcall o "id" (romacs-agent-id session) "harness" "claude" "startHarness" "codex"))
        (romacs-agent-test-old-records
         session
         (append
          (list (line "note" (funcall o "type" "run" "harness" "codex")))
          (mapcan (lambda (k)
                    (let ((id (format "i%d" k)) (text (format "Codex %d" k)))
                      (list (line "out" (funcall o "method" "item/agentMessage/delta"
                                                 "params" (funcall o "delta" text "itemId" id)))
                            (line "out" (funcall o "method" "item/completed"
                                                 "params" (funcall o "item" (funcall o "type" "agentMessage" "id" id "text" text)))))))
                  (number-sequence 1 10))
          (list (line "note" (funcall o "type" "run" "harness" "claude"))
                (line "in" (funcall o "type" "user" "romacsRequest" 23 "message" (funcall o "role" "user" "content" "Claude prompt")))
                (line "out" (funcall o "type" "assistant" "parent_tool_use_id" :null
                                     "message" (funcall o "id" "m23" "content" (vector (funcall o "type" "text" "text" "Claude reply")))))
                (line "out" (funcall o "type" "result" "result" "Claude reply")))))
        (cl-letf (((symbol-function 'romacs-agent--harness-at) (lambda (&rest _) (error "Searched for a run note")))
                  ((symbol-function 'romacs-agent-events-notes) (lambda (&rest _) (error "Read every run note"))))
          (let* ((page (romacs-agent-task-read-tests--read session))
                 (texts (romacs-agent-task-read-tests--field (gethash "items" page) "text")))
            (should (eq (gethash "historyCut" page) t))
            (should-not (member "Codex 1" texts))
            (should (member "Codex 10" texts))
            (should (equal (last texts 3) '("Codex 10" "Claude prompt" "Claude reply")))))))))

;; However many run notes come before, the one before a read is one row.
(ert-deftest romacs-agent-task-read-the-last-run-note-is-one-row ()
  (romacs-agent-task-read-tests--with
    (let ((session (romacs-agent-task-read-tests--session
                    "01dc0000-0000-4000-8000-0000000000fc" :harness 'claude :provider "claude"))
          (o #'romacs-mcp--object))
      (romacs-agent-test-old-records
       session (mapcar (lambda (seq)
                         (romacs-agent--json (funcall o "note" (funcall o "type" "run" "harness" (if (= seq 200) "codex" "claude"))
                                                      "seq" seq "t" (+ 1794600000.25 seq))))
                       (number-sequence 1 201)))
      (let* ((parse (symbol-function 'romacs-agent--parse-line)) (parsed 0))
        (cl-letf (((symbol-function 'romacs-agent--parse-line)
                   (lambda (text) (cl-incf parsed) (funcall parse text))))
          (should (equal (gethash "harness" (romacs-agent-events-last-note session "run" 201)) "codex"))
          (should (= parsed 1))
          (should (equal (gethash "harness" (romacs-agent-events-last-note session "run" 2)) "claude"))
          (should-not (romacs-agent-events-last-note session "run" 1))
          (should (= parsed 2)))))))

;; A cut journal page across a switch: what came before the run note in it
;; ran under a harness unknown, left out; from the note on, as it names.
(ert-deftest romacs-agent-task-read-a-cut-page-across-a-switch ()
  (romacs-agent-task-read-tests--with
    (let* ((session (romacs-agent-task-read-tests--session
                     "01dc0000-0000-4000-8000-0000000000fb" :harness 'claude :provider "claude"))
           (seq 99) (o #'romacs-mcp--object))
      (cl-flet ((line (key value)
                  (let ((at (cl-incf seq)))
                    (list 'line 0 (* 100 at) (romacs-agent--json (funcall o key value "seq" at "t" (+ 1794600000.25 at)))))))
        (romacs-agent--write-json (expand-file-name "manifest.json" (romacs-agent-dir session))
                                  (funcall o "id" (romacs-agent-id session) "harness" "claude" "startHarness" "codex"))
        (let ((items
               (append
                (list (line "in" (funcall o "type" "user" "romacsRequest" 100 "message"
                                          (funcall o "role" "user" "content" "Codex prompt")))
                      (line "out" (funcall o "method" "item/agentMessage/delta" "params" (funcall o "delta" "Codex" "itemId" "i1")))
                      (line "out" (funcall o "method" "item/completed"
                                           "params" (funcall o "item" (funcall o "type" "agentMessage" "id" "i1" "text" "Codex")))))
                (list (line "note" (funcall o "type" "run" "harness" "claude"))
                      (line "in" (funcall o "type" "user" "romacsRequest" 105 "message"
                                          (funcall o "role" "user" "content" "Claude prompt")))
                      (line "out" (funcall o "type" "assistant" "parent_tool_use_id" :null
                                           "message" (funcall o "id" "mc" "content" (vector (funcall o "type" "text" "text" "Claude reply")))))
                      (line "out" (funcall o "type" "result" "result" "Claude reply"))))))
          (cl-letf (((symbol-function 'romacs-agent-task-read--journal-page) (lambda (_) (cons items t)))
                    ((symbol-function 'romacs-agent--harness-at) (lambda (&rest _) (error "Searched for a run note"))))
            (let ((page (romacs-agent-task-read-tests--read session)))
              (should (eq (gethash "historyCut" page) t))
              (should (equal (romacs-agent-task-read-tests--field (gethash "items" page) "text")
                             '("Claude prompt" "Claude reply"))))
            ;; With no run note in it, the page is all its harness's now.
            (setq items (nthcdr 3 items))
            (pop items)
            (should (equal (romacs-agent-task-read-tests--field
                            (gethash "items" (romacs-agent-task-read-tests--read session)) "text")
                           '("Claude prompt" "Claude reply")))))))))

;; A page beginning with a record too long to read, past SQLite's end:
;; no overlap with SQLite, so the records between are unread.
(ert-deftest romacs-agent-task-read-a-page-from-a-large-record ()
  (romacs-agent-task-read-tests--with
    (let ((session (romacs-agent-task-read-tests--session
                    "01dc0000-0000-4000-8000-0000000000ab" :harness 'claude :provider "claude"))
          (line (romacs-agent--json
                 (romacs-mcp--object "in" (romacs-mcp--object "type" "user" "romacsRequest" 20
                                                              "message" (romacs-mcp--object "role" "user" "content" "Later"))
                                     "seq" 20 "t" 1794600020.25))))
      (romacs-agent-task-read-tests--journal (romacs-agent-dir session))
      (romacs-agent-test-import session)
      (cl-letf (((symbol-function 'romacs-agent-task-read--journal-page)
                 (lambda (_) (cons (list (list 'large 0 100 500000) (list 'line 0 500100 line)) t))))
        (let* ((page (romacs-agent-task-read-tests--read session "view" "activity"))
               (items (gethash "items" page)))
          (should (equal (romacs-agent-task-read-tests--field items "type") '("notice" "user")))
          (should (equal (gethash "text" (aref items 1)) "Later"))
          (should (eq (gethash "historyCut" page) t)))))))

(ert-deftest romacs-agent-task-read-defaults-to-the-caller ()
  (romacs-agent-task-read-tests--with
    (let ((answer (romacs-agent-task-read-tests--call "romacs_task_read")))
      (should (equal (gethash "taskId" (gethash "task" answer)) romacs-agent-task-read-tests--lead))
      (should (equal (gethash "items" answer) []))
      (should (= (gethash "totalItems" answer) 0)))
    (cl-letf (((symbol-function 'romacs-agent-tools--caller) #'ignore))
      (should (string-match-p "Name a taskId" (romacs-agent-task-read-tests--refused "romacs_task_read"))))))

(ert-deftest romacs-agent-task-read-a-long-turn-reads-its-end ()
  ;; One turn longer than a read takes: its end alone is read, and the
  ;; page says earlier history was left out.
  (romacs-agent-task-read-tests--with
    (let* ((id "7a5c0000-0000-4000-8000-0000000000ee")
           (dir (expand-file-name id (romacs-agent--state-root)))
           (seq 0)
           (o #'romacs-mcp--object))
      (make-directory dir t)
      (romacs-agent--write-json
       (expand-file-name "manifest.json" dir)
       (funcall o "id" id "harness" "claude" "provider" "claude" "cwd" "/var/tmp/" "title" "Long"
                "titleAuto" :false "argv" [] "options" (funcall o "parent" romacs-agent-task-read-tests--lead)
                "seenSeq" 0))
      (cl-flet ((record (key value) (funcall o key value "seq" (cl-incf seq) "t" (+ 1794600000.25 seq))))
        (let ((coding-system-for-write 'utf-8-unix))
          (write-region
           (mapconcat (lambda (record) (concat (romacs-agent--json record) "\n"))
                      (append (list (record "note" (funcall o "type" "run"))
                                    (record "in" (funcall o "type" "user" "romacsRequest" 1
                                                          "message" (funcall o "role" "user" "content" "Go long"))))
                              (cl-loop for k from 1 to 400
                                       collect (record "out" (funcall o "type" "assistant" "parent_tool_use_id" :null
                                                                       "message" (funcall o "id" (format "m%d" k) "content"
                                                                                          (vector (funcall o "type" "text" "text" (format "Step %d." k))))))))
                      "")
           nil (expand-file-name "journal.jsonl" dir) nil 'silent)))
      (let* ((romacs-agent-history-view-bytes 8192)
             (answer (romacs-agent-task-read-tests--call "romacs_task_read" "taskId" id "limit" 100))
             (texts (romacs-agent-task-read-tests--field (gethash "items" answer) "text")))
        (should (eq (gethash "historyCut" answer) t))
        (should (< (gethash "totalItems" answer) 100))
        (should (equal (car (last texts)) "Step 400."))
        (should-not (member "Go long" texts))))))

(ert-deftest romacs-agent-task-read-a-remote-mirror ()
  ;; Another machine's session: its history is there, not here.
  (romacs-agent-task-read-tests--with
    (let ((id "0000000a-0000-4000-8000-0000000000ff"))
      (puthash id (romacs-agent-remote--mirror
                   (romacs-agent-remote--make)
                   (romacs-mcp--object "id" id "title" "Remote task" "harness" "codex" "provider" "remote-codex"
                                       "cwd" "/var/tmp/remote" "state" "running"
                                       "parent" romacs-agent-task-read-tests--lead "last_time" 510.0))
               romacs-agent--sessions)
      (let ((answer (romacs-agent-task-read-tests--call "romacs_task_read" "taskId" id)))
        (should (equal (gethash "taskId" (gethash "task" answer)) id))
        (should (equal (gethash "items" answer) []))))))

;;; What a task does now, and what works under it

(ert-deftest romacs-agent-task-read-status-says-progress-and-workers ()
  (romacs-agent-task-read-tests--with
    (let* ((lead (romacs-agent-get romacs-agent-task-read-tests--lead))
           (child (romacs-agent-task-read-tests--session
                   "c4110000-0000-4000-8000-0000000000cc" :title "Builder" :state 'running :turn-start 1794600000.0
                   :context-used 1000 :context-window 200000
                   :options (list :parent romacs-agent-task-read-tests--lead))))
      (setf (romacs-agent-activity child) "Bash")
      ;; Its harness runs a subagent of its own, in the background.
      (romacs-agent-ui--track-task lead (list :id "tool-9" :state 'started :subagent t :background t
                                              :title "Explore the tree" :time 1794600001.0))
      (romacs-agent-ui--summarize-children lead)
      (let ((answer (romacs-agent-task-read-tests--call "romacs_task_status" "taskId" (romacs-agent-id child))))
        (should (equal (gethash "stateKey" answer) "working"))
        (should (equal (gethash "activity" answer) "working"))
        (should (equal (gethash "activeTool" answer) "Bash"))
        (should (= (gethash "turnStartedAt" answer) 1794600000.0))
        (should (= (gethash "contextUsed" answer) 1000))
        (should (= (gethash "contextWindow" answer) 200000))
        (should (eq (gethash "watchUnit" answer) :null))
        (should (equal (gethash "workers" answer) [])))
      (let* ((workers (gethash "workers" (romacs-agent-task-read-tests--call "romacs_task_status" "taskId"
                                                                             romacs-agent-task-read-tests--lead)))
             (by-kind (lambda (kind) (cl-find kind workers :key (lambda (w) (gethash "kind" w)) :test #'equal))))
        (should (= (length workers) 2))
        (let ((thread (funcall by-kind "thread")))
          (should (equal (gethash "taskId" thread) (romacs-agent-id child)))
          (should (equal (gethash "title" thread) "Builder"))
          (should (equal (gethash "stateKey" thread) "working")))
        (let ((subagent (funcall by-kind "subagent")))
          (should (equal (gethash "id" subagent) "tool-9"))
          (should-not (gethash "taskId" subagent))
          (should (equal (gethash "state" subagent) "running"))
          (should (equal (gethash "title" subagent) "Explore the tree"))))
      ;; An action's answer stays short.
      (let ((ack (romacs-agent-tools--ack child)))
        (should-not (gethash "workers" ack))
        (should-not (gethash "stateKey" ack))))))

(ert-deftest romacs-agent-task-read-status-names-a-watched-unit ()
  (romacs-agent-task-read-tests--with
    (let ((child (romacs-agent-task-read-tests--session
                  "a7c40000-0000-4000-8000-0000000000dd" :options (list :parent romacs-agent-task-read-tests--lead))))
      (puthash (romacs-agent-id child) (list (list :unit "romacs-dev-check-1.service")) romacs-agent-watch--watches)
      (romacs-agent--summary-stale (romacs-agent-id child))
      (let ((answer (romacs-agent-task-read-tests--call "romacs_task_status" "taskId" (romacs-agent-id child))))
        (should (equal (gethash "watchUnit" answer) "romacs-dev-check-1.service"))
        (should (equal (gethash "stateKey" answer) "watching"))))))

;;; The list, filtered

(ert-deftest romacs-agent-task-read-list-filters-and-counts ()
  (romacs-agent-task-read-tests--with
    (let* ((lead romacs-agent-task-read-tests--lead)
           (alpha (romacs-agent-task-read-tests--session
                   "a1fa0000-0000-4000-8000-000000000001" :title "Alpha build" :state 'running :last-time 30.0
                   :options (list :parent lead)))
           (beta (romacs-agent-task-read-tests--session
                  "be7a0000-0000-4000-8000-000000000002" :title "Beta review" :turns 1 :done-seq 3 :last-time 20.0
                  :options (list :parent lead)))
           (gamma (romacs-agent-task-read-tests--session
                   "9a3a0000-0000-4000-8000-000000000003" :title "Gamma probe" :state 'running :last-time 10.0
                   :options (list :parent (romacs-agent-id alpha)))))
      (romacs-agent-ui--summarize-children alpha)
      (cl-flet ((ids (&rest arguments)
                  (romacs-agent-task-read-tests--field
                   (gethash "tasks" (apply #'romacs-agent-task-read-tests--call "romacs_task_list" arguments)) "taskId")))
        (should (equal (ids) (list (romacs-agent-id alpha) (romacs-agent-id beta))))
        (should (equal (ids "status" "active") (list (romacs-agent-id alpha))))
        (should (equal (ids "status" ["completed" "failed"]) (list (romacs-agent-id beta))))
        (should (equal (ids "titleContains" "BETA") (list (romacs-agent-id beta))))
        ;; A coordinator's own tasks.
        (should (equal (ids "parent" (romacs-agent-id alpha)) (list (romacs-agent-id gamma))))
        (should (equal (ids "parent" (romacs-agent-id alpha) "status" "completed") nil))
        ;; No statuses asked for: every task.
        (should (equal (ids "status" []) (ids)))
        (dolist (status '(17 :false ["running" 3]))
          (should (string-match-p "status must be a string or an array of strings"
                                  (romacs-agent-task-read-tests--refused "romacs_task_list" "status" status)))))
      (let* ((answer (romacs-agent-task-read-tests--call "romacs_task_list" "status" "active"))
             (row (aref (gethash "tasks" answer) 0)))
        (should (= (gethash "total" answer) 1))
        (should (equal (gethash "stateKey" row) "working"))
        (should (= (gethash "workerCount" row) 1))
        (should (= (gethash "activeWorkers" row) 1))
        (should (gethash "lastActivityAt" row))
        (should-not (gethash "workers" row))
        (should-not (gethash "next" row))))))

(provide 'romacs-agent-task-read-tests)
;;; romacs-agent-task-read-tests.el ends here

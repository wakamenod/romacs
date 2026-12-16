;;; romacs-agent-history-tests.el --- The harnesses' transcripts, listed from rows -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>
(require 'ert)
(require 'cl-lib)
(require 'romacs-mcp)
(let ((romacs-mcp-call-function romacs-mcp-call-function)
      (romacs-mcp-tools (copy-alist romacs-mcp-tools)))
  (require 'romacs-agent)
  (require 'romacs-agent-claude)
  (require 'romacs-agent-codex)
  (require 'romacs-agent-kept)
  (require 'romacs-agent-events)
  (require 'romacs-agent-renew)
  (require 'romacs-agent-board)
  (require 'romacs-agent-menu)
  (require 'romacs-agent-history))
(require 'romacs-agent-test-stored)

(defvar romacs-agent-t3-settings)

(defconst romacs-agent-history-tests--id "c1c1c1c1-2222-4333-8444-555566667777")

(defun romacs-agent-history-tests--transcript (dir id prompt)
  "Write a Claude Code transcript of session ID under DIR, its first PROMPT."
  (let ((project (expand-file-name "projects/-p-one" dir)))
    (make-directory project t)
    (with-temp-file (expand-file-name (concat id ".jsonl") project)
      (insert (json-serialize (romacs-mcp--object "type" "user" "cwd" "/p/one" "sessionId" id
                                                  "message" (romacs-mcp--object "role" "user" "content" prompt)))
              "\n"))
    (expand-file-name (concat id ".jsonl") project)))

(ert-deftest romacs-agent-history-claude-assistant-contains-only-chat-events ()
  (let ((message (romacs-mcp--object "id" "m" "content"
                                     (vector (romacs-mcp--object "type" "text" "text" "Hello")))))
    (should (equal (romacs-agent-claude-history--events
                    (list (romacs-mcp--object "type" "assistant" "uuid" "cursor" "message" message)))
                   '((:type delta :text "Hello" :parent nil :message "m")
                     (:type message-end :message "m" :parent nil))))))

(ert-deftest romacs-agent-history-codex-replays-only-public-summaries-once ()
  (let* ((line (concat "{\"type\":\"response_item\",\"payload\":{\"type\":\"reasoning\","
                       "\"content\":[{\"text\":\"private\"}],\"encrypted_content\":\"opaque\","
                       "\"summary\":[{\"type\":\"summary_text\",\"text\":\"First\"},"
                       "{\"type\":\"unknown\",\"text\":\"ignored\"},"
                       "{\"type\":\"summary_text\",\"text\":\"Second\"}]}}"))
         (empty "{\"type\":\"response_item\",\"payload\":{\"type\":\"reasoning\",\"summary\":[],\"text\":\"hidden\"}}")
         (mirror "{\"type\":\"event_msg\",\"payload\":{\"type\":\"agent_reasoning\",\"text\":\"First\"}}")
         (objects (mapcar #'romacs-agent-transcript-parse (list mirror line empty)))
         (kept (cl-remove-if-not #'romacs-agent-codex-history--keep objects)))
    (should (equal kept (list (cadr objects))))
    (should (equal (romacs-agent-codex-history--events kept)
                   '((:type thinking :text "First\n\nSecond") (:type message-end))))
    (should (equal (romacs-agent-codex-history--page-events
                    (list (list 'line 1 32 line) (list 'line 1 500 empty)) t t)
                   '((:type thinking :text "First\n\nSecond" :at (1 . 32))
                     (:type message-end :at (1 . 32)))))))

(ert-deftest romacs-agent-history-lists-directly-without-sqlite ()
  ;; Direct Rust scan lists Claude transcripts without touching SQLite,
  ;; caches unchanged heads, filters unloaded manifests via known-native,
  ;; and drops deleted transcripts on the next scan.
  (let* ((root (make-temp-file "romacs-history-" t))
         (config (expand-file-name "claude" root))
         (process-environment (append (list (concat "XDG_STATE_HOME=" root "/state")) process-environment))
         (romacs-agent-history--listing nil)
         (romacs-agent-history--descriptions (make-hash-table :test #'equal)))
    (unwind-protect
        (cl-letf (((symbol-function 'romacs-agent-history--places)
                   (lambda () (list (list config 'claude "claude" config))))
                  ((symbol-function 'sqlite-open) (lambda (&rest _) (error "SQLite must not be opened")))
                  ((symbol-function 'sqlite-select) (lambda (&rest _) (error "SQLite must not be queried"))))
          (make-directory (romacs-agent--state-root) t)
          (let ((path (romacs-agent-history-tests--transcript config romacs-agent-history-tests--id "hello there")))
            (romacs-agent-history-list)
            (let ((item (car romacs-agent-history--listing)))
              (should (= (length romacs-agent-history--listing) 1))
              (should (equal (plist-get item :id) romacs-agent-history-tests--id))
              (should (equal (plist-get item :title) "hello there"))
              (should (equal (plist-get item :cwd) "/p/one"))
              (should (eq (plist-get item :harness) 'claude))
              (should (equal (plist-get item :path) path)))
            ;; Warm relist reuses cached description without re-parsing.
            (romacs-agent-history-list)
            (should (= (length romacs-agent-history--listing) 1))
            ;; An unloaded session continuing it (by imported.path or harnessSession) hides it.
            (let* ((romacs-agent--sessions (make-hash-table :test #'equal))
                   (rdir (expand-file-name "00000001-1111-4111-8111-000000000001" (romacs-agent--state-root))))
              (should (= (length (romacs-agent-history-items)) 1))
              (make-directory rdir t)
              (romacs-agent--write-json (expand-file-name "manifest.json" rdir)
                                        (romacs-mcp--object "id" "00000001-1111-4111-8111-000000000001"
                                                            "harness" "claude" "imported" (romacs-mcp--object "path" path)))
              (should-not (romacs-agent-history-items))
              (romacs-agent--write-json (expand-file-name "manifest.json" rdir)
                                        (romacs-mcp--object "id" "00000001-1111-4111-8111-000000000001"
                                                            "harness" "claude" "configDir" config
                                                            "harnessSession" romacs-agent-history-tests--id))
              (should-not (romacs-agent-history-items))
              (delete-directory rdir t))
            ;; Deleted transcript disappears on the next listing.
            (delete-file path)
            (romacs-agent-history-list)
            (should-not romacs-agent-history--listing)
            ;; Newly created transcript appears immediately.
            (romacs-agent-history-tests--transcript config romacs-agent-history-tests--id "again")
            (romacs-agent-history-list)
            (should (equal (plist-get (car romacs-agent-history--listing) :title) "again"))))
      (delete-directory root t))))

(ert-deftest romacs-agent-history-scans-each-harness-at-a-shared-root ()
  (let* ((root (make-temp-file "romacs-history-" t))
         (romacs-agent-providers
          (list (list "claude" :harness 'claude :config-dir root)
                (list "also-claude" :harness 'claude :config-dir root)
                (list "codex" :harness 'codex :config-dir root)))
         (romacs-agent-history--descriptions (make-hash-table :test #'equal))
         (day (expand-file-name "sessions/2026/01/01" root))
         (path (expand-file-name "rollout-codex.jsonl" day)))
    (unwind-protect
        (progn
          (romacs-agent-history-tests--transcript root romacs-agent-history-tests--id "Claude prompt")
          (make-directory day t)
          (with-temp-file path
            (insert "{\"type\":\"session_meta\",\"payload\":{\"id\":\"01234567-89ab-4cde-8012-3456789abcde\",\"cwd\":\"/p/one\"}}\n"
                    "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"Codex prompt\"}}\n"))
          (should (equal (mapcar (lambda (item)
                                   (list (plist-get item :harness)
                                         (plist-get item :provider)
                                         (plist-get item :title)))
                                 (romacs-agent-history--scan))
                         '((claude "claude" "Claude prompt") (codex "codex" "Codex prompt")))))
      (delete-directory root t))))

(ert-deftest romacs-agent-history-view-is-a-read-only-chat ()
  ;; A transcript is drawn as a chat's; its text's keys read it, and r
  ;; goes on with it: nothing typed goes to a composer it has not.
  (let ((file (make-temp-file "romacs-history" nil ".jsonl")) (buffer nil))
    (unwind-protect
        (progn
          (with-temp-file file
            (insert "{\"type\":\"user\",\"message\":{\"content\":\"hello there\"}}\n"))
          (save-window-excursion
            (setq buffer (romacs-agent-history-open (list :path file :title "h" :harness 'claude :id "h1" :cwd "/"))))
          (with-current-buffer buffer
            (should buffer-read-only)
            (should-not romacs-agent-log--input)
            ;; Not a chat's mode: none of its composing commands applies.
            (should-not (derived-mode-p 'romacs-agent-log-mode))
            (should (string-match-p "hello there" (buffer-string)))
            (let ((map (get-text-property (point-min) 'keymap)))
              (should (eq map romacs-agent-history-text-map))
              (should (eq (lookup-key map "r") #'romacs-agent-history-resume-this))
              (should (eq (lookup-key map [remap self-insert-command]) #'undefined))
              ;; A turn of a transcript has no checkpoint to roll back or diff.
              (should (eq (lookup-key map "u") #'undefined))
              (should (eq (lookup-key map "D") #'undefined))
              (should (eq (lookup-key map "n") #'romacs-agent-log-next)))
            ;; As opened, point past the text: its keys still read it.
            (goto-char (point-max))
            (should (eq (key-binding "p") #'romacs-agent-log-previous))
            (should (eq (key-binding "r") #'romacs-agent-history-resume-this))))
      (when (buffer-live-p buffer) (kill-buffer buffer))
      (delete-file file))))

;; A delegated session's log: one prompt, then more than the old
;; window's 2 MiB of the agent's answer.
(defconst romacs-agent-history-tests--fillers 140)

(defun romacs-agent-history-tests--delegated (file)
  "Write FILE, a Claude Code log of one prompt and over 2 MiB after it, each
line going on from the one before."
  (with-temp-file file
    (insert (json-serialize (romacs-mcp--object "type" "user" "uuid" "u0" "parentUuid" :null
                                                "message" (romacs-mcp--object "role" "user" "content" "the delegated brief")))
            "\n")
    (dotimes (k romacs-agent-history-tests--fillers)
      (let ((text (concat (format "filler %04d " (1+ k)) (string-join (make-list 3000 "words") " "))))
        (insert (json-serialize
                 (romacs-mcp--object "type" "assistant" "uuid" (format "u%d" (1+ k)) "parentUuid" (format "u%d" k)
                                     "message" (romacs-mcp--object "id" (format "m%d" (1+ k)) "content"
                                                                   (vector (romacs-mcp--object "type" "text" "text" text)))))
                "\n")))
    (insert (json-serialize
             (romacs-mcp--object "type" "assistant" "uuid" "tail" "parentUuid" (format "u%d" romacs-agent-history-tests--fillers)
                                 "message" (romacs-mcp--object "id" "mt" "content"
                                                               (vector (romacs-mcp--object "type" "text" "text" "the delegated tail")))))
            "\n")))

(ert-deftest romacs-agent-history-a-delegated-session-shows-its-end-and-pages-to-its-prompt ()
  ;; The delegated session that showed nothing: its one prompt more than
  ;; 2 MiB above its end, so the old window held no prompt to cut from.
  ;; Its view shows its end, and paging up reaches the prompt, every line
  ;; drawn once, no seam where pages meet.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((file (make-temp-file "romacs-history-delegated" nil ".jsonl")) (buffer nil))
    (unwind-protect
        (let ((item (list :path file :title "d" :harness 'claude :id "d1" :cwd "/")))
          (romacs-agent-history-tests--delegated file)
          (should (> (file-attribute-size (file-attributes file)) (* 2 1024 1024)))
          (should-not (car (romacs-agent-history--window 'claude item)))
          (save-window-excursion (setq buffer (romacs-agent-history-open item)))
          (with-current-buffer buffer
            (should (string-search "the delegated tail" (buffer-string)))
            (should-not (string-search "the delegated brief" (buffer-string)))
            (should (eq romacs-agent-log--from 'transcript))
            (let ((pages 0))
              (while (and romacs-agent-log--from (< (cl-incf pages) 100))
                (romacs-agent-log-earlier))
              (should (> pages 2)))
            (should-not romacs-agent-log--transcript)
            (should-error (romacs-agent-log-earlier) :type 'user-error)
            (let ((text (buffer-substring-no-properties (point-min) (point-max))))
              (should (< (string-search "the delegated brief" text) (string-search "filler 0001 " text)
                         (string-search (format "filler %04d " romacs-agent-history-tests--fillers) text)
                         (string-search "the delegated tail" text)))
              (dotimes (k romacs-agent-history-tests--fillers)
                (should (= 1 (how-many (regexp-quote (format "filler %04d " (1+ k))) (point-min) (point-max)))))
              (should-not (string-search "earlier point" text)))))
      (when (buffer-live-p buffer) (kill-buffer buffer))
      (delete-file file))))

(ert-deftest romacs-agent-history-a-delegated-session-hands-off-its-end ()
  ;; A handoff reads its end too: the tail, its earlier turns left out.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((file (make-temp-file "romacs-history-delegated" nil ".jsonl")))
    (unwind-protect
        (progn
          (romacs-agent-history-tests--delegated file)
          (let ((read (romacs-agent-history-events 'claude (list :path file))))
            (should (cdr read))
            (should (cl-find-if (lambda (event) (equal (plist-get event :text) "the delegated tail")) (car read)))))
      (delete-file file))))

;; A delegated session as it runs: one prompt, then calls, each with a
;; long result and a line of text after it.
(defun romacs-agent-history-tests--delegated-calls (file calls)
  "Write FILE, a Claude Code log of one prompt and CALLS calls after it."
  (cl-flet ((line (&rest fields) (insert (json-serialize (apply #'romacs-mcp--object fields)) "\n"))
            (content (role &rest blocks) (romacs-mcp--object "role" role "content" (vconcat blocks))))
    (with-temp-file file
      (line "type" "user" "uuid" "x0" "parentUuid" :null
            "message" (romacs-mcp--object "role" "user" "content" "the delegated brief"))
      (dotimes (k calls)
        (let ((n (1+ k)))
          (line "type" "assistant" "uuid" (format "a%d" n) "parentUuid" (format "x%d" k)
                "message" (content "assistant" (romacs-mcp--object "type" "tool_use" "id" (format "t%d" n) "name" "Bash"
                                                                   "input" (romacs-mcp--object "command" (format "echo %d" n)))))
          (line "type" "user" "uuid" (format "r%d" n) "parentUuid" (format "a%d" n)
                "message" (content "user" (romacs-mcp--object "type" "tool_result" "tool_use_id" (format "t%d" n)
                                                              "content" (concat (format "out %d " n) (make-string 16000 ?o)))))
          (line "type" "assistant" "uuid" (format "x%d" n) "parentUuid" (format "r%d" n)
                "message" (romacs-mcp--object "id" (format "m%d" n) "role" "assistant" "content"
                                              (vector (romacs-mcp--object "type" "text" "text" (format "filler %04d" n))))))))))

(ert-deftest romacs-agent-history-pages-keep-each-call-with-its-result ()
  ;; Paged up in pages far smaller than a result: every call comes with
  ;; its result, nothing is dropped, and the session's one turn ends once,
  ;; at its end, though its prompt is pages above.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((file (make-temp-file "romacs-history-calls" nil ".jsonl")) (handle nil) (pages nil))
    (unwind-protect
        (let ((budget '(2 4096 65536)) (calls 30))
          (romacs-agent-history-tests--delegated-calls file calls)
          (let ((read (romacs-agent-history-open-page 'claude (list :path file) budget)))
            (push (car read) pages)
            (setq handle (cdr read))
            (while handle
              (let ((page (romacs-agent-history-page 'claude handle budget t)))
                (push (car page) pages)
                (unless (cdr page) (romacs--harness-log-close handle) (setq handle nil)))))
          (should (> (length pages) 5))
          (should (cl-every #'identity pages))
          (let* ((events (apply #'append pages))
                 (tools (cl-remove-if-not (lambda (e) (eq (plist-get e :type) 'tool)) events))
                 (tail (car (last pages))))
            (should (= calls (cl-count 'started tools :key (lambda (e) (plist-get e :state)))))
            (should (= calls (cl-count 'completed tools :key (lambda (e) (plist-get e :state)))))
            ;; Each result after its call, on the call's own page.
            (dolist (page pages)
              (let ((started nil))
                (dolist (e page)
                  (when (eq (plist-get e :type) 'tool)
                    (if (eq (plist-get e :state) 'started) (push (plist-get e :id) started)
                      (should (member (plist-get e :id) started)))))))
            (should (= 1 (cl-count 'done events :key (lambda (e) (plist-get e :type)))))
            (should (eq 'done (plist-get (car (last tail)) :type)))
            (should (equal "the delegated brief" (plist-get (cl-find 'input (car pages) :key (lambda (e) (plist-get e :type))) :text)))))
      (when handle (romacs--harness-log-close handle))
      (delete-file file))))

(ert-deftest romacs-agent-history-a-resumed-delegated-session-draws-its-transcript-then-its-turns ()
  ;; A chat going on with the delegated session: the transcript's end, its
  ;; turn ended, then the chat's own turns; paging up reaches the prompt
  ;; above them all.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((file (make-temp-file "romacs-history-calls" nil ".jsonl"))
        (session (romacs-agent--make :id "resumed" :harness 'claude :state 'idle
                                     :tools (make-hash-table :test #'equal) :streamed (make-hash-table :test #'equal))))
    (unwind-protect
        (progn
          (romacs-agent-history-tests--delegated-calls file 30)
          (setf (romacs-agent-imported session) (list :path file :size (file-attribute-size (file-attributes file))))
          (with-temp-buffer
            (romacs-agent-log-mode)
            (setq romacs-agent-log--session session
                  romacs-agent-log--end (point-min-marker) romacs-agent-log--input (point-min-marker))
            (set-marker-insertion-type romacs-agent-log--end t)
            (cl-letf (((symbol-function 'romacs-agent-tail-start) #'ignore)
                      ((symbol-function 'romacs-agent-log--sync-asks) #'ignore)
                      ((symbol-function 'romacs-agent-log--replay)
                       (lambda (s &rest _)
                         (dolist (event '((:type input :text "resumed ask" :request 1)
                                          (:type delta :text "resumed answer" :message "n1")
                                          (:type message-end :message "n1") (:type done)))
                           (romacs-agent-log-draw s event)))))
              (romacs-agent-log-source-fill romacs-agent-log-local session))
            (should (eq romacs-agent-log--from 'transcript))
            (let* ((text (buffer-substring-no-properties (point-min) romacs-agent-log--end))
                   (ask (string-search "resumed ask" text)))
              (should (< (string-search "filler 0030" text) ask (string-search "resumed answer" text)))
              (should-not (string-search "the delegated brief" text))
              ;; The transcript's turn ends before the chat's own begins.
              (let ((ends nil) (at (point-min)))
                (while (setq at (text-property-any at romacs-agent-log--end 'romacs-agent-log-entry 'turn))
                  (push (- at (point-min)) ends)
                  (setq at (1+ at)))
                (should (= 2 (length ends)))
                (should (< (car (last ends)) ask (car ends)))))
            (should (text-property-any (point-min) romacs-agent-log--end 'romacs-agent-log-turn 1))
            (let ((pages 0))
              (while (and romacs-agent-log--from (< (cl-incf pages) 100))
                (romacs-agent-log-earlier)))
            (should-not romacs-agent-log--transcript)
            (let ((text (buffer-substring-no-properties (point-min) romacs-agent-log--end)))
              (should (< (string-search "the delegated brief" text) (string-search "filler 0001" text)
                         (string-search "resumed ask" text))))))
      (delete-file file))))

(ert-deftest romacs-agent-history-paging-a-resumed-chat-to-its-start-draws-its-transcript ()
  ;; A chat drawn from its records' middle: paging up to their start draws
  ;; the transcript it was imported from above them, as a fill at the
  ;; start does, and paging on reaches the transcript's prompt.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((file (make-temp-file "romacs-history-calls" nil ".jsonl"))
        (session (romacs-agent--make :id "resumed-long" :harness 'claude :state 'idle
                                     :tools (make-hash-table :test #'equal) :streamed (make-hash-table :test #'equal))))
    (unwind-protect
        (progn
          (romacs-agent-history-tests--delegated-calls file 30)
          (setf (romacs-agent-imported session) (list :path file :size (file-attribute-size (file-attributes file))))
          (with-temp-buffer
            (romacs-agent-log-mode)
            (setq romacs-agent-log--session session
                  romacs-agent-log--end (point-min-marker) romacs-agent-log--input (point-min-marker))
            (set-marker-insertion-type romacs-agent-log--end t)
            ;; Two pages of records: the last from place 5, the first before it.
            (cl-letf (((symbol-function 'romacs-agent-tail-start) (lambda (_s _turns _records &optional end) (if end nil 5)))
                      ((symbol-function 'romacs-agent-log--sync-asks) #'ignore)
                      ((symbol-function 'romacs-agent-log--replay)
                       (lambda (s from _end)
                         (let ((n (if from 2 1)))
                           (dolist (event `((:type input :text ,(format "record ask %d" n) :request ,n)
                                            (:type delta :text ,(format "record answer %d" n) :message ,(format "n%d" n))
                                            (:type message-end :message ,(format "n%d" n)) (:type done)))
                             (romacs-agent-log-draw s event))))))
              (romacs-agent-log-source-fill romacs-agent-log-local session)
              (should (eql romacs-agent-log--from 5))
              (should-not (string-search "filler" (buffer-string)))
              (romacs-agent-log-earlier)
              (should (eq romacs-agent-log--from 'transcript))
              (let ((text (buffer-substring-no-properties (point-min) romacs-agent-log--end)))
                (should (< (string-search "filler 0030" text) (string-search "record ask 1" text)
                           (string-search "record ask 2" text))))
              (let ((pages 0))
                (while (and romacs-agent-log--from (< (cl-incf pages) 100))
                  (romacs-agent-log-earlier)))
              (should-not romacs-agent-log--transcript)
              (let ((text (buffer-substring-no-properties (point-min) romacs-agent-log--end)))
                (should (< (string-search "the delegated brief" text) (string-search "filler 0001" text)
                           (string-search "record ask 1" text)))))))
      (delete-file file))))

(ert-deftest romacs-agent-history-a-closed-view-lets-its-transcript-go ()
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((file (make-temp-file "romacs-history-delegated" nil ".jsonl")) (buffer nil) (handle nil))
    (unwind-protect
        (progn
          (romacs-agent-history-tests--delegated file)
          (save-window-excursion
            (setq buffer (romacs-agent-history-open (list :path file :title "d" :harness 'claude :id "d2" :cwd "/"))))
          (setq handle (car (buffer-local-value 'romacs-agent-log--transcript buffer)))
          (should (integerp handle))
          (kill-buffer buffer)
          (should-error (romacs--harness-log-fill handle 'up 1 1 1)))
      (when (buffer-live-p buffer) (kill-buffer buffer))
      (delete-file file))))

(defun romacs-agent-history-tests--hard-cut-fixture (file &optional between)
  "Write FILE, a Claude Code log whose 8 KiB call and ~4 MiB result split at
the hard cap, followed optionally by an unlinked visible row BETWEEN and a
replacement prompt branching from the first."
  (cl-flet ((line (&rest fields) (insert (json-serialize (apply #'romacs-mcp--object fields)) "\n"))
            (content (role block) (romacs-mcp--object "role" role "content" (vector block))))
    (with-temp-file file
      (line "type" "user" "uuid" "base" "parentUuid" :null
            "message" (romacs-mcp--object "role" "user" "content" "first prompt"))
      (line "type" "assistant" "uuid" "call" "parentUuid" "base"
            "message" (content "assistant"
                               (romacs-mcp--object "type" "tool_use" "name" "Bash" "id" "t"
                                                   "input" (romacs-mcp--object "command" (make-string 8192 ?x)))))
      (line "type" "user" "uuid" "result" "parentUuid" "call"
            "message" (content "user"
                               (romacs-mcp--object "type" "tool_result" "tool_use_id" "t"
                                                   "content" (concat "hard-cut-result " (make-string (- (* 4 1024 1024) 512) ?x)))))
      (when between
        (line "type" "assistant" "parentUuid" "result"
              "message" (content "assistant" (romacs-mcp--object "type" "text" "text" "row-before-seam"))))
      (line "type" "user" "uuid" "edit" "parentUuid" "base"
            "message" (romacs-mcp--object "role" "user" "content" "row-after-seam")))))

(ert-deftest romacs-agent-history-delayed-seam-draws-before-its-target ()
  ;; STEP2-01: a seam decided on an earlier page whose target row was already
  ;; drawn below a UUID-less row goes before its target, never at the junction.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((file (make-temp-file "romacs-history-seam-" nil ".jsonl"))
        (romacs-agent-history-page '(50 1024 4194304))
        (buffer nil))
    (unwind-protect
        (progn
          (romacs-agent-history-tests--hard-cut-fixture file t)
          (save-window-excursion
            (setq buffer (romacs-agent-history-open (list :path file :title "seam" :harness 'claude :provider "claude" :id "seam" :cwd "/"))))
          (with-current-buffer buffer
            (should (string-search "row-before-seam" (buffer-string)))
            (let ((pages 0))
              (while (and romacs-agent-log--from (< (cl-incf pages) 10))
                (romacs-agent-log-earlier)))
            (should-not romacs-agent-log--from)
            (let* ((text (buffer-string))
                   (before (string-search "row-before-seam" text))
                   (seam (string-search "goes on from an earlier point" text))
                   (after (string-search "row-after-seam" text)))
              (should (and before seam after (< before seam after))))))
      (when (buffer-live-p buffer) (kill-buffer buffer))
      (delete-file file))))

(ert-deftest romacs-agent-history-hard-cut-keeps-complete-tool-result ()
  ;; STEP2-02: a call and its result split across the hard page cap both
  ;; survive paging, and the view renders the completion rather than dropping it.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((file (make-temp-file "romacs-history-cut-" nil ".jsonl"))
        (budget '(50 1024 4194304))
        (romacs-agent-history-page '(50 1024 4194304))
        (handle nil) (events nil) (buffer nil))
    (unwind-protect
        (progn
          (romacs-agent-history-tests--hard-cut-fixture file)
          (let ((read (romacs-agent-history-open-page 'claude (list :path file) budget)))
            (setq handle (cdr read) events (car read)))
          (let ((more handle))
            (while more
              (let ((page (romacs-agent-history-page 'claude handle budget t)))
                (setq more (cdr page) events (append (car page) events)))))
          (let ((tools (seq-filter (lambda (event) (eq (plist-get event :type) 'tool)) events)))
            (should (equal (mapcar (lambda (e) (plist-get e :state)) tools) '(started completed))))
          (save-window-excursion
            (setq buffer (romacs-agent-history-open (list :path file :title "cut" :harness 'claude :provider "claude" :id "cut" :cwd "/"))))
          (with-current-buffer buffer
            (let ((pages 0))
              (while (and romacs-agent-log--from (< (cl-incf pages) 10))
                (romacs-agent-log-earlier)))
            (let ((pos (point-min)) (found nil))
              (while (and (not found) (setq pos (text-property-not-all pos (point-max) 'romacs-agent-log-full nil)))
                (let ((full (get-text-property pos 'romacs-agent-log-full)))
                  (if (and (stringp (cdr full)) (string-prefix-p "hard-cut-result " (cdr full)))
                      (setq found t)
                    (setq pos (next-single-property-change pos 'romacs-agent-log-full nil (point-max))))))
              (should found))))
      (when handle (romacs--harness-log-close handle))
      (when (buffer-live-p buffer) (kill-buffer buffer))
      (delete-file file))))

(ert-deftest romacs-agent-history-quit-before-transfer-closes-the-handle ()
  ;; STEP2-03: a quit during the first fill or mapping closes the handle.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((file (make-temp-file "romacs-history-quit-" nil ".jsonl"))
        (open (symbol-function 'romacs--harness-log-open))
        (handle nil))
    (unwind-protect
        (progn
          (romacs-agent-history-tests--delegated file)
          (cl-letf (((symbol-function 'romacs--harness-log-open)
                     (lambda (logs &optional harness) (setq handle (funcall open logs harness))))
                    ((symbol-function 'romacs-agent-history-page)
                     (lambda (&rest _) (signal 'quit nil))))
            (should (eq (condition-case nil
                            (romacs-agent-history-open-page 'claude (list :path file) '(1 1 1))
                          (quit 'quit))
                        'quit)))
          (should (integerp handle))
          (should-error (romacs--harness-log-fill handle 'up 1 1 1)))
      (when handle (romacs--harness-log-close handle))
      (delete-file file))))

(ert-deftest romacs-agent-history-changing-mode-closes-the-handle ()
  ;; STEP2-03: leaving the view's major mode releases its handle, and killing
  ;; the buffer afterward is idempotent.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((file (make-temp-file "romacs-history-mode-" nil ".jsonl"))
        (buffer nil) (handle nil))
    (unwind-protect
        (progn
          (romacs-agent-history-tests--delegated file)
          (save-window-excursion
            (setq buffer (romacs-agent-history-open (list :path file :title "m" :harness 'claude :provider "claude" :id "m1" :cwd "/"))))
          (with-current-buffer buffer
            (setq handle (car romacs-agent-log--transcript))
            (should (integerp handle))
            (fundamental-mode)
            (should-not romacs-agent-log--transcript))
          (should-error (romacs--harness-log-fill handle 'up 1 1 1))
          (kill-buffer buffer)
          (romacs-agent-log--close-transcript)
          (romacs--harness-log-close handle))
      (when handle (romacs--harness-log-close handle))
      (when (buffer-live-p buffer) (kill-buffer buffer))
      (delete-file file))))

(ert-deftest romacs-agent-history-earlier-pages-keep-readonly-keys ()
  ;; STEP2-04: rows prepended by `e' in the read-only history view keep the
  ;; history text keymap rather than the editing chat's.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((file (make-temp-file "romacs-history-keys-" nil ".jsonl"))
        (buffer nil))
    (unwind-protect
        (progn
          (romacs-agent-history-tests--delegated file)
          (save-window-excursion
            (setq buffer (romacs-agent-history-open (list :path file :title "k" :harness 'claude :provider "claude" :id "k1" :cwd "/"))))
          (with-current-buffer buffer
            (romacs-agent-log-earlier)
            (goto-char (point-min))
            (forward-line 1)
            (let ((map (get-text-property (point) 'keymap)))
              (should (eq map romacs-agent-history-text-map))
              (should (eq (keymap-lookup map "g") #'undefined))
              (should (eq (keymap-lookup map "u") #'undefined)))))
      (when (buffer-live-p buffer) (kill-buffer buffer))
      (delete-file file))))

(ert-deftest romacs-agent-history-quit-during-earlier-preserves-the-page ()
  ;; STEP2-05: a quit raised after fill advanced the hole does not drop the
  ;; page; the page commits atomically and quit lands after it.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((file (make-temp-file "romacs-history-interrupt-" nil ".jsonl"))
        (item nil) (buffer nil) (records (number-sequence 0 169)))
    (setq item (list :path file :title "int" :harness 'claude :provider "claude" :id "int" :cwd "/"))
    (unwind-protect
        (progn
          (cl-flet ((line (&rest fields) (insert (json-serialize (apply #'romacs-mcp--object fields)) "\n"))
                    (content (role block) (romacs-mcp--object "role" role "content" (vector block))))
            (with-temp-file file
              (line "type" "user" "uuid" "p0" "parentUuid" :null
                    "message" (romacs-mcp--object "role" "user" "content" "cancel probe prompt"))
              (dolist (i records)
                (line "type" "assistant" "uuid" (format "p%d" (1+ i)) "parentUuid" (format "p%d" i)
                      "message" (content "assistant" (romacs-mcp--object "type" "text"
                                                                         "text" (format "cancel-probe-%03d" i)))))))
          (save-window-excursion (setq buffer (romacs-agent-history-open item)))
          (with-current-buffer buffer
            (should (string-search "cancel-probe-169" (buffer-string)))
            (should (eq (key-binding (kbd "e")) #'romacs-agent-log-earlier))
            (let ((draw (symbol-function 'romacs-agent-log--draw-above)) (fired nil))
              (cl-letf (((symbol-function 'romacs-agent-log--draw-above)
                         (lambda (&rest args)
                           (unless fired
                             (setq fired t quit-flag t)
                             (romacs--maybe-quit))
                           (apply draw args))))
                (should (eq (condition-case nil
                                (progn (call-interactively (key-binding (kbd "e")))
                                       (romacs--maybe-quit))
                              (quit 'quit))
                            'quit))
                (setq quit-flag nil)))
            (let ((pages 0))
              (while (and romacs-agent-log--from (< (cl-incf pages) 20))
                (call-interactively (key-binding (kbd "e")))))
            (should-not romacs-agent-log--from)
            (let* ((text (buffer-string))
                   (missing (seq-remove (lambda (n) (string-search (format "cancel-probe-%03d" n) text)) records)))
              (should-not missing))))
      (setq quit-flag nil)
      (when (buffer-live-p buffer) (kill-buffer buffer))
      (delete-file file))))

(ert-deftest romacs-agent-history-quit-during-first-open-does-not-cache-empty-view ()
  ;; STEP2-06: quitting during the first draw kills the half-made buffer so
  ;; reopening the transcript loads and draws it instead of reusing an empty view.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let* ((file (make-temp-file "romacs-history-open-quit-" nil ".jsonl"))
         (item (list :path file :title "open-quit" :harness 'claude :provider "claude" :id "oq" :cwd "/"))
         (open (symbol-function 'romacs--harness-log-open))
         (opens 0) (buffer nil))
    (unwind-protect
        (progn
          (with-temp-file file
            (insert (json-serialize
                     (romacs-mcp--object "type" "user" "uuid" "p0" "parentUuid" :null
                                         "message" (romacs-mcp--object "role" "user" "content" "open retry prompt")))
                    "\n"))
          (cl-letf (((symbol-function 'romacs--harness-log-open)
                     (lambda (logs &optional harness) (cl-incf opens) (funcall open logs harness))))
            (save-window-excursion
              (cl-letf (((symbol-function 'romacs-agent-claude-history--page-events)
                         (lambda (&rest _)
                           (setq quit-flag t)
                           (romacs--maybe-quit))))
                (should (eq (condition-case nil (romacs-agent-history-open item) (quit 'quit)) 'quit))
                (setq quit-flag nil))
              ;; No empty view left behind for this path.
              (should-not (cl-find-if (lambda (b) (equal (plist-get (buffer-local-value 'romacs-agent-history--item b) :path) file))
                                      (buffer-list)))
              (setq buffer (romacs-agent-history-open item)))
            (with-current-buffer buffer
              (should (= opens 2))
              (should (string-search "open retry prompt" (buffer-string))))))
      (setq quit-flag nil)
      (when (buffer-live-p buffer) (kill-buffer buffer))
      (dolist (b (buffer-list))
        (when (equal (plist-get (buffer-local-value 'romacs-agent-history--item b) :path) file)
          (kill-buffer b)))
      (delete-file file))))

(defun romacs-agent-history-tests--paged-logs (session)
  "SESSION's segment logs as (HARNESS . PATHS) when its plan is one paged
harness, else nil."
  (when-let* ((plan (romacs-agent-history-segment-plan session))
              ((= (length plan) 1))
              ((eq (plist-get (car plan) :kind) 'paged)))
    (cons (plist-get (car plan) :harness) (plist-get (car plan) :paths))))

(ert-deftest romacs-agent-history-segments-write-append-and-derive ()
  ;; Launches write `segments' oldest first into manifest.json, updates append
  ;; without duplicates, and existing manifests without `segments' derive one
  ;; from `harnessSession' unless the harness switched.
  (let* ((root (make-temp-file "romacs-segments-" t))
         (dir (expand-file-name "s1" root))
         (claude-dir (expand-file-name "claude-cfg" root))
         (proj (expand-file-name "projects/-tmp-p" claude-dir))
         (id1 "11111111-1111-4111-8111-111111111111")
         (id2 "22222222-2222-4222-8222-222222222222")
         (log1 (expand-file-name (concat id1 ".jsonl") proj))
         (log2 (expand-file-name (concat id2 ".jsonl") proj)))
    (unwind-protect
        (progn
          (make-directory dir t)
          (make-directory proj t)
          (with-temp-file log1 (insert "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n"))
          (with-temp-file log2 (insert "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"next\"}}\n"))
          ;; Launch writes segments into manifest.json.
          (let ((session (romacs-agent--make :id "s1" :harness 'claude :provider "claude"
                                             :config-dir claude-dir :cwd "/tmp/p" :dir dir
                                             :title "seg" :harness-session id1)))
            (romacs-agent--manifest session '("claude"))
            (let* ((raw (romacs-agent--read-json (expand-file-name "manifest.json" dir)))
                   (loaded (romacs-agent--of-manifest dir raw)))
              (should (equal (romacs-agent-segments loaded)
                             (list (list :harness 'claude :config-dir claude-dir :id id1))))
              ;; Re-recording the same id is a no-op; a new id appends oldest first.
              (romacs-agent--put-harness-session loaded id1)
              (romacs-agent--put-harness-session loaded id2)
              (let ((reloaded (romacs-agent--of-manifest dir (romacs-agent--read-json (expand-file-name "manifest.json" dir)))))
                (should (equal (romacs-agent-segments reloaded)
                               (list (list :harness 'claude :config-dir claude-dir :id id1)
                                     (list :harness 'claude :config-dir claude-dir :id id2))))
                (should (equal (romacs-agent-history-tests--paged-logs reloaded)
                               (cons 'claude (list log1 log2)))))))
          ;; Existing manifest without `segments' derives from `renew' notes
          ;; and persists `segments' on first open.
          (let* ((leg-dir (expand-file-name "s2" root))
                 (_ (make-directory leg-dir t))
                 (legacy (romacs-agent--make :id "s2" :harness 'claude :config-dir claude-dir
                                             :dir leg-dir :harness-session id1)))
            (romacs-agent--write-json (expand-file-name "manifest.json" leg-dir)
                                      (romacs-mcp--object "id" "s2" "harness" "claude" "configDir" claude-dir "harnessSession" id1))
            (should (equal (romacs-agent--derive-legacy-segments legacy)
                           (list (list :harness 'claude :config-dir claude-dir :id id1))))
            (should (equal (romacs-agent-history-tests--paged-logs legacy)
                           (cons 'claude (list log1))))
            (should (= (length (gethash "segments" (romacs-agent--read-json (expand-file-name "manifest.json" leg-dir)))) 1)))
          ;; Legacy manifest with `renew' notes derives full chain; null id falls back.
          (let* ((ren-dir (expand-file-name "s2r" root))
                 (_ (make-directory ren-dir t))
                 (ren-j (expand-file-name "journal.jsonl" ren-dir))
                 (renewed (romacs-agent--make :id "s2r" :harness 'claude :config-dir claude-dir
                                              :dir ren-dir :harness-session id2)))
            (romacs-agent--write-json (expand-file-name "manifest.json" ren-dir)
                                      (romacs-mcp--object "id" "s2r" "harness" "claude" "configDir" claude-dir "harnessSession" id2))
            (romacs-agent-history-tests--append-journal
             ren-j 1 "note" (romacs-mcp--object "type" "renew" "from" id1 "to" id2))
            (should (equal (romacs-agent--derive-legacy-segments renewed)
                           (list (list :harness 'claude :config-dir claude-dir :id id1)
                                 (list :harness 'claude :config-dir claude-dir :id id2))))
            (should (equal (romacs-agent-history-tests--paged-logs renewed)
                           (cons 'claude (list log1 log2))))
            ;; A null `to' in a renew note rejects derivation (journal fallback).
            (let* ((null-dir (expand-file-name "s2n" root))
                   (_ (make-directory null-dir t))
                   (null-s (romacs-agent--make :id "s2n" :harness 'claude :config-dir claude-dir
                                               :dir null-dir :harness-session id2)))
              (romacs-agent--write-json (expand-file-name "manifest.json" null-dir)
                                        (romacs-mcp--object "id" "s2n" "harness" "claude" "configDir" claude-dir "harnessSession" id2))
              (romacs-agent-history-tests--append-journal
               (expand-file-name "journal.jsonl" null-dir) 1 "note"
               (romacs-mcp--object "type" "renew" "from" id1 "to" :null))
              (should-not (romacs-agent--derive-legacy-segments null-s))))
          ;; Switched harness without recorded segments cannot be derived.
          (let* ((sw-dir (expand-file-name "s3" root))
                 (_ (make-directory sw-dir t))
                 (switched (romacs-agent--make :id "s3" :harness 'claude :config-dir claude-dir
                                               :dir sw-dir :harness-session id1)))
            (romacs-agent--write-json (expand-file-name "manifest.json" sw-dir)
                                      (romacs-mcp--object "id" "s3" "harness" "claude"
                                                          "startHarness" "codex" "harnessSession" id1))
            (should-not (romacs-agent--derive-legacy-segments switched))
            (should-not (romacs-agent-history-tests--paged-logs switched)))
          ;; Missing log file falls back (nil).
          (let* ((miss-dir (expand-file-name "s4" root))
                 (_ (make-directory miss-dir t))
                 (missing (romacs-agent--make :id "s4" :harness 'claude :config-dir claude-dir
                                              :dir miss-dir :harness-session "33333333-3333-4333-8333-333333333333")))
            (should-not (romacs-agent-history-tests--paged-logs missing))))
      (delete-directory root t))))

(ert-deftest romacs-agent-history-stored-chat-opens-from-harness-log-pages ()
  ;; A stored Claude chat with no live host fills from its harness log pages
  ;; (single or multi-segment) without reading its journal, and pages up to
  ;; the first prompt; a live host or missing log keeps the journal path.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let* ((root (make-temp-file "romacs-stored-chat-" t))
         (dir (expand-file-name "s1" root))
         (claude-dir (expand-file-name "claude-cfg" root))
         (proj (expand-file-name "projects/-tmp-p" claude-dir))
         (id1 "aaaaaaaa-1111-4111-8111-111111111111")
         (id2 "bbbbbbbb-2222-4222-8222-222222222222")
         (log1 (expand-file-name (concat id1 ".jsonl") proj))
         (log2 (expand-file-name (concat id2 ".jsonl") proj)))
    (unwind-protect
        (progn
          (make-directory dir t)
          (make-directory proj t)
          (romacs-agent-history-tests--delegated-calls log1 15)
          (romacs-agent-history-tests--delegated log2)
          (let ((session (romacs-agent--make :id "s1" :harness 'claude :provider "claude"
                                             :config-dir claude-dir :cwd "/tmp/p" :dir dir
                                             :title "stored" :state 'idle
                                             :tools (make-hash-table :test #'equal)
                                             :streamed (make-hash-table :test #'equal))))
            (romacs-agent--set-segments session (list (list :harness 'claude :config-dir claude-dir :id id1)
                                                      (list :harness 'claude :config-dir claude-dir :id id2)))
            (with-temp-buffer
              (romacs-agent-log-mode)
              (setq romacs-agent-log--session session
                    romacs-agent-log--end (point-min-marker)
                    romacs-agent-log--input (point-min-marker))
              (set-marker-insertion-type romacs-agent-log--end t)
              (cl-letf (((symbol-function 'romacs-agent-tail-start)
                         (lambda (&rest _) (error "stored chat should not query journal tail")))
                        ((symbol-function 'romacs-agent-log--replay)
                         (lambda (&rest _) (error "stored chat should not replay journal")))
                        ((symbol-function 'romacs-agent-log--sync-asks) #'ignore))
                (romacs-agent-log-source-fill romacs-agent-log-local session))
              (should (eq romacs-agent-log--from 'transcript))
              (should (string-search "the delegated tail" (buffer-string)))
              (should-not (string-search "the delegated brief" (buffer-string)))
              (let ((pages 0))
                (while (and romacs-agent-log--from (< (cl-incf pages) 100))
                  (romacs-agent-log-earlier)))
              (should-not romacs-agent-log--transcript)
              (let ((text (buffer-substring-no-properties (point-min) romacs-agent-log--end)))
                (should (< (string-search "the delegated brief" text)
                           (string-search "filler 0015" text)
                           (string-search "the delegated tail" text)))))
            ;; Live host keeps the journal path.
            (let ((replayed nil))
              (with-temp-buffer
                (romacs-agent-log-mode)
                (setq romacs-agent-log--session session
                      romacs-agent-log--end (point-min-marker)
                      romacs-agent-log--input (point-min-marker))
                (set-marker-insertion-type romacs-agent-log--end t)
                (cl-letf (((symbol-function 'romacs-agent--live-host-p) (lambda (_) t))
                          ((symbol-function 'romacs-agent-tail-start) (lambda (&rest _) nil))
                          ((symbol-function 'romacs-agent-log--replay) (lambda (&rest _) (setq replayed t)))
                          ((symbol-function 'romacs-agent-log--sync-asks) #'ignore))
                  (romacs-agent-log-source-fill romacs-agent-log-local session))
                (should replayed)))))
      (delete-directory root t))))

(ert-deftest romacs-agent-history-stored-chat-matches-history-view-properties ()
  ;; Golden chat properties: opening a fixture Claude log as a stored chat
  ;; yields the same text, faces, entry kinds and tool payloads as the
  ;; read-only history view.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let* ((root (make-temp-file "romacs-golden-stored-" t))
         (dir (expand-file-name "s1" root))
         (claude-dir (expand-file-name "claude-cfg" root))
         (proj (expand-file-name "projects/-tmp-p" claude-dir))
         (id "cccccccc-3333-4333-8333-333333333333")
         (log (expand-file-name (concat id ".jsonl") proj))
         (view nil))
    (cl-flet ((props-of (buf end)
                (with-current-buffer buf
                  (let ((text (buffer-substring-no-properties (point-min) end))
                        (spans nil) (pos (point-min)))
                    (while (< pos end)
                      (let* ((next (min end
                                        (next-single-property-change pos 'face nil end)
                                        (next-single-property-change pos 'romacs-agent-log-entry nil end)
                                        (next-single-property-change pos 'romacs-agent-log-full nil end))))
                        (let ((full (get-text-property pos 'romacs-agent-log-full)))
                          (push (list (- pos (point-min)) (- next (point-min))
                                      (get-text-property pos 'face)
                                      (get-text-property pos 'romacs-agent-log-entry)
                                      (and full (cons (if (hash-table-p (car full)) (json-serialize (car full)) (car full))
                                                      (cdr full))))
                                spans))
                        (setq pos next)))
                    (cons text (nreverse spans))))))
      (unwind-protect
          (progn
            (make-directory dir t)
            (make-directory proj t)
            (romacs-agent-history-tests--delegated-calls log 5)
            (save-window-excursion
              (setq view (romacs-agent-history-open
                          (list :path log :title "g" :harness 'claude :provider "claude" :id id :cwd "/tmp/p"))))
            (let* ((expected (props-of view (buffer-local-value 'romacs-agent-log--end view)))
                   (session (romacs-agent--make :id "s1" :harness 'claude :provider "claude"
                                                :config-dir claude-dir :cwd "/tmp/p" :dir dir
                                                :title "g" :state 'idle :harness-session id
                                                :tools (make-hash-table :test #'equal)
                                                :streamed (make-hash-table :test #'equal)))
                   (actual nil))
              (romacs-agent--set-segments session (list (list :harness 'claude :config-dir claude-dir :id id)))
              (with-temp-buffer
                (romacs-agent-log-mode)
                (setq romacs-agent-log--session session
                      romacs-agent-log--end (point-min-marker)
                      romacs-agent-log--input (point-min-marker))
                (set-marker-insertion-type romacs-agent-log--end t)
                (cl-letf (((symbol-function 'romacs-agent-log--sync-asks) #'ignore))
                  (romacs-agent-log-source-fill romacs-agent-log-local session))
                (setq actual (props-of (current-buffer) romacs-agent-log--end)))
              (should (equal (car actual) (car expected)))
              (should (equal (cdr actual) (cdr expected)))))
        (when (buffer-live-p view) (kill-buffer view))
        (delete-directory root t)))))

(defun romacs-agent-history-tests--json-line (file object)
  "Append JSON OBJECT as one line to FILE."
  (write-region (concat (json-serialize object) "\n") nil file t 'silent))

(defun romacs-agent-history-tests--user-obj (text &optional request)
  "Claude user message hash table with TEXT and optional REQUEST id."
  (let ((msg (romacs-mcp--object "type" "user" "message"
                                 (romacs-mcp--object "role" "user" "content" text))))
    (when request (puthash "romacsRequest" request msg))
    msg))

(defun romacs-agent-history-tests--assistant-obj (text id parent)
  "Claude assistant message hash table with TEXT, ID and PARENT."
  (romacs-mcp--object "type" "assistant" "uuid" id "parentUuid" parent "message"
                       (romacs-mcp--object "id" id "role" "assistant" "content"
                                            (vector (romacs-mcp--object "type" "text" "text" text)))))

(defun romacs-agent-history-tests--write-log (proj id prompts)
  "Write Claude log ID.jsonl under PROJ with user PROMPTS; return its path."
  (let ((file (expand-file-name (concat id ".jsonl") proj)) (n 0) (prev :null))
    (dolist (prompt prompts file)
      (let ((row (romacs-agent-history-tests--user-obj prompt)) (key (format "u%d" (cl-incf n))))
        (puthash "uuid" key row)
        (puthash "parentUuid" prev row)
        (romacs-agent-history-tests--json-line file row)
        (setq prev key)))))

(defun romacs-agent-history-tests--append-journal (journal seq key payload)
  "Append one journal record (SEQ KEY PAYLOAD) to JOURNAL."
  (romacs-agent-history-tests--json-line
   journal (romacs-mcp--object "seq" seq "t" (+ 100.0 seq) key payload)))

(defun romacs-agent-history-tests--page-all (buffer)
  "Page BUFFER up to its start and verify handle closes."
  (with-current-buffer buffer
    (let ((count 0))
      (while (and romacs-agent-log--from (< (cl-incf count) 40))
        (romacs-agent-log-earlier)))
    (should-not romacs-agent-log--from)
    (should-not romacs-agent-log--transcript)
    (buffer-substring-no-properties (point-min) romacs-agent-log--end)))

(defmacro romacs-agent-history-tests--with-stored (id seg-a &rest body)
  "Run BODY in an isolated stored-chat fixture with session ID and Claude id SEG-A."
  (declare (indent 2))
  `(let* ((root (make-temp-file "romacs-stored-repro-" t))
          (cfg (expand-file-name "claude-cfg" root))
          (proj (expand-file-name "projects/-test" cfg))
          (dir (expand-file-name ,id root))
          (manifest (expand-file-name "manifest.json" dir))
          (journal (expand-file-name "journal.jsonl" dir))
          (process-environment (copy-sequence process-environment))
          (romacs-agent--sessions (make-hash-table :test #'equal))
          (romacs-agent-log--chats (make-hash-table :test #'equal))

          (romacs-agent-store--db nil)
          (romacs-agent-board-source romacs-agent-log-local)
          (romacs-agent-approval-policy 'ask))
     (unwind-protect
         (progn
           (setenv "XDG_RUNTIME_DIR" (expand-file-name "run" root))
           (cl-letf (((symbol-function 'romacs-agent--state-root) (lambda () root)))
             (make-directory dir t)
             (make-directory proj t)
             (romacs-agent--write-json manifest
                                       (romacs-mcp--object "id" ,id "harness" "claude" "provider" "claude"
                                                           "cwd" root "title" "stored repro" "configDir" cfg
                                                           "harnessSession" ,seg-a "options" (romacs-mcp--object)))
             (ignore journal)
             ,@body))
       (maphash (lambda (_ buf) (when (buffer-live-p buf) (kill-buffer buf))) romacs-agent-log--chats)
       (when (cdr romacs-agent-store--db) (ignore-errors (sqlite-close (cdr romacs-agent-store--db))))
       (delete-directory root t))))

(defun romacs-agent-history-tests--board-open (id)
  "Open stored session ID through the board row path."
  (save-window-excursion
    (romacs-agent-board--open-row
     (list :kind 'thread :summary (romacs-agent-summary--make :id id)))))

(ert-deftest romacs-agent-history-renewing-legacy-chat-seeds-old-segment ()
  ;; SP-02a: renewing a legacy chat without explicit `segments' seeds the old
  ;; conversation before appending the new one so old turns stay reachable.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((sid "ac123456-2222-4111-8111-111111111111")
        (seg-a "aa123456-2222-4111-8111-111111111111")
        (seg-b "bb123456-2222-4111-8111-111111111111"))
    (romacs-agent-history-tests--with-stored sid seg-a
      (romacs-agent-history-tests--append-journal journal 1 "in" (romacs-agent-history-tests--user-obj "old-conversation-prompt"))
      (romacs-agent-history-tests--append-journal journal 2 "in" (romacs-agent-history-tests--user-obj "new-conversation-prompt"))
      (romacs-agent-history-tests--write-log proj seg-a '("old-conversation-prompt"))
      (let* ((session (romacs-agent-get sid))
             (romacs-agent-history-page '(1 500 1)))
        (should-not (romacs-agent-segments session))
        (setf (romacs-agent-harness-session session) seg-b)
        (romacs-agent-renew--commit session seg-b)
        (romacs-agent-history-tests--write-log proj seg-b '("new-conversation-prompt"))
        (remhash sid romacs-agent--sessions)
        (let* ((chat (romacs-agent-history-tests--board-open sid))
               (text (romacs-agent-history-tests--page-all chat)))
          (should (string-search "new-conversation-prompt" text))
          (should (string-search "old-conversation-prompt" text)))))))

(ert-deftest romacs-agent-history-legacy-first-record-check-and-persist ()
  ;; SP-02b: a legacy manifest with a round-trip switch (or mismatched first
  ;; prompt) falls back to the journal; a matching legacy manifest persists
  ;; `segments' into manifest.json on first open so subsequent opens skip it.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((sid "ac123456-3333-4111-8111-111111111111")
        (seg-a "aa123456-3333-4111-8111-111111111111"))
    ;; Round-trip Claude -> Codex -> Claude: first prompt differs -> journal.
    (romacs-agent-history-tests--with-stored sid seg-a
      (let ((m (romacs-agent--read-json manifest)))
        (puthash "startHarness" "claude" m)
        (romacs-agent--write-json manifest m))
      (romacs-agent-history-tests--append-journal journal 1 "note" (romacs-mcp--object "type" "run" "harness" "claude" "provider" "claude"))
      (romacs-agent-history-tests--append-journal journal 2 "in" (romacs-agent-history-tests--user-obj "historical turn before switching"))
      (romacs-agent-history-tests--append-journal journal 3 "note" (romacs-mcp--object "type" "run" "harness" "codex" "provider" "codex"))
      (romacs-agent-history-tests--append-journal journal 4 "in" (romacs-mcp--object "prompt" "codex middle turn"))
      (romacs-agent-history-tests--append-journal journal 5 "note" (romacs-mcp--object "type" "run" "harness" "claude" "provider" "claude"))
      (romacs-agent-history-tests--append-journal journal 6 "in" (romacs-agent-history-tests--user-obj "harness final turn"))
      (romacs-agent-history-tests--write-log proj seg-a '("harness final turn"))
      (let* ((chat (romacs-agent-history-tests--board-open sid))
             (text (romacs-agent-history-tests--page-all chat)))
        (should (string-search "historical turn before switching" text))
        (should-not (gethash "segments" (romacs-agent--read-json manifest)))))
    ;; Matching legacy manifest: verified once and persisted into manifest.json.
    (romacs-agent-history-tests--with-stored sid seg-a
      (romacs-agent-history-tests--append-journal journal 1 "in" (romacs-agent-history-tests--user-obj "matching first prompt"))
      (romacs-agent-history-tests--write-log proj seg-a '("matching first prompt"))
      (let ((chat (romacs-agent-history-tests--board-open sid)))
        (should (string-search "matching first prompt" (romacs-agent-history-tests--page-all chat)))
        (should (= (length (gethash "segments" (romacs-agent--read-json manifest))) 1))))))

(ert-deftest romacs-agent-history-account-move-updates-segment-in-place ()
  ;; SP-03: moving a Claude conversation to another account updates the
  ;; existing (harness, id) segment's configDir instead of duplicating it.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((sid "ac123456-4444-4111-8111-111111111111")
        (seg-a "aa123456-4444-4111-8111-111111111111"))
    (romacs-agent-history-tests--with-stored sid seg-a
      (let* ((other (expand-file-name "second-claude" root))
             (log (romacs-agent-history-tests--write-log proj seg-a '("before-account-move")))
             (session (romacs-agent-get sid)))
        (make-directory other)
        (romacs-agent--manifest session '("claude"))
        (cl-letf (((symbol-function 'romacs-agent--configured)
                   (lambda (_) (list :harness 'claude :config-dir other :enabled t)))
                  ((symbol-function 'romacs-agent--check-move) #'ignore))
          (romacs-agent--move-conversation session "second"))
        (should (file-exists-p (expand-file-name (file-relative-name log cfg) other)))
        (romacs-agent--manifest session '("claude" "--resume"))
        (remhash sid romacs-agent--sessions)
        (let ((chat (romacs-agent-history-tests--board-open sid)))
          (romacs-agent-history-tests--page-all chat)
          (should (= (length (romacs-agent-segments (romacs-agent-get sid))) 1))
          (should (= 1 (with-current-buffer chat
                         (how-many "before-account-move" (point-min) romacs-agent-log--end)))))))))

(ert-deftest romacs-agent-history-stored-chat-keeps-turn-actions-and-denials ()
  ;; SP-04: stored paged chats preserve turn request ids (for rollback at point
  ;; and turn diff) and user denial reasons across pages via exact romacs.jsonl
  ;; uuid pairing, with no SQLite scan.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((sid "ac123456-5555-4111-8111-111111111111")
        (seg-a "aa123456-5555-4111-8111-111111111111"))
    (romacs-agent-history-tests--with-stored sid seg-a
      (let* ((log (romacs-agent-history-tests--write-log proj seg-a '("approval prompt")))
             (rlog (expand-file-name "romacs.jsonl" dir))
             (call (romacs-mcp--object "type" "control_request" "request_id" "perm-1" "request"
                                       (romacs-mcp--object "subtype" "can_use_tool" "tool_name" "Bash" "input"
                                                           (romacs-mcp--object "command" "echo fixture"))))
             (denied (romacs-mcp--object "type" "answer" "turnUuid" "u1" "request" "perm-1" "by" "user"
                                         "decision" "deny" "scope" "once" "reason" "distinct denial reason"))
             (answer (romacs-agent-history-tests--assistant-obj "assistant-finished" "assistant-1" "u1")))
        (romacs-agent-history-tests--json-line log answer)
        (romacs-agent-history-tests--json-line rlog (romacs-mcp--object "type" "sent" "request" "req-1" "uuid" "u1"))
        (romacs-agent-history-tests--json-line rlog denied)
        (romacs-agent-history-tests--append-journal journal 1 "in" (romacs-agent-history-tests--user-obj "approval prompt" "req-1"))
        (romacs-agent-history-tests--append-journal journal 2 "out" call)
        (romacs-agent-history-tests--append-journal journal 3 "note" denied)
        (romacs-agent-history-tests--append-journal journal 4 "out" answer)
        (romacs-agent-history-tests--append-journal journal 5 "exit" 0)
        (let ((page (romacs-agent-history-tests--board-open sid)))
          (with-current-buffer page
            (let ((text (buffer-substring-no-properties (point-min) romacs-agent-log--end)))
              (should (string-search "assistant-finished" text))
              (should (string-search "distinct denial reason" text)))
            (goto-char (point-min))
            (search-forward "approval prompt")
            (should (equal (romacs-agent-log-turns-here) "req-1"))
            (cl-letf (((symbol-function 'y-or-n-p) (lambda (&rest _) nil)))
              (should (equal (condition-case err (progn (romacs-agent-chat-rollback) nil)
                               (user-error (error-message-string err)))
                             "Not rolled back")))
            ;; Turn diff reads the same turn request id at point.
            (let ((diff-turn nil))
              (cl-letf (((symbol-function 'romacs-agent-diff-turn)
                         (lambda (_s turn) (setq diff-turn turn))))
                (romacs-agent-chat-diff))
              (should (equal diff-turn "req-1"))))))))
  ;; Multi-page chat: both tail page and paged-up earlier page keep integer
  ;; turn request ids and user denial reasons from exact romacs.jsonl uuids.
  (let ((sid "ac123456-5556-4111-8111-111111111111")
        (seg-a "aa123456-5556-4111-8111-111111111111"))
    (romacs-agent-history-tests--with-stored sid seg-a
      (let* ((romacs-agent-history-page '(1 500 1))
             (rlog (expand-file-name "romacs.jsonl" dir))
             (log (romacs-agent-history-tests--write-log proj seg-a '("earlier turn" "later turn")))
             (denied1 (romacs-mcp--object "type" "answer" "turnUuid" "u1" "request" "p1" "by" "user"
                                          "decision" "deny" "scope" "once" "reason" "earlier page denial"))
             (denied2 (romacs-mcp--object "type" "answer" "turnUuid" "u2" "request" "p2" "by" "user"
                                          "decision" "deny" "scope" "once" "reason" "later page denial")))
        (ignore log)
        (romacs-agent-history-tests--json-line rlog (romacs-mcp--object "type" "sent" "request" 1 "uuid" "u1"))
        (romacs-agent-history-tests--json-line rlog denied1)
        (romacs-agent-history-tests--json-line rlog (romacs-mcp--object "type" "sent" "request" 2 "uuid" "u2"))
        (romacs-agent-history-tests--json-line rlog denied2)
        (let ((chat (romacs-agent-history-tests--board-open sid)))
          (with-current-buffer chat
            (should (eq romacs-agent-log--from 'transcript))
            (should (string-search "later page denial" (buffer-substring-no-properties (point-min) romacs-agent-log--end)))
            (goto-char (point-min)) (search-forward "later turn")
            (should (equal (romacs-agent-log-turns-here) 2))
            (let ((text (romacs-agent-history-tests--page-all chat)))
              (should (string-search "earlier page denial" text)))
            (goto-char (point-min)) (search-forward "earlier turn")
            (should (equal (romacs-agent-log-turns-here) 1))))))))

(ert-deftest romacs-agent-history-vanished-log-mid-open-falls-back-and-retries ()
  ;; SP-05: an I/O error from native open falls back to the journal on first
  ;; open, and an error during draw leaves `romacs-agent-log--filled' nil.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((sid "ac123456-6666-4111-8111-111111111111")
        (seg-a "aa123456-6666-4111-8111-111111111111"))
    (romacs-agent-history-tests--with-stored sid seg-a
      (let* ((log (romacs-agent-history-tests--write-log proj seg-a '("journal backup")))
             (original (symbol-function 'romacs-agent-history-open-logs)))
        (romacs-agent-history-tests--append-journal journal 1 "in" (romacs-agent-history-tests--user-obj "journal backup"))
        (cl-letf (((symbol-function 'romacs-agent-history-open-logs)
                   (lambda (&rest args)
                     (delete-file log)
                     (apply original args))))
          (let ((chat (romacs-agent-history-tests--board-open sid)))
            (should (bufferp chat))
            (should (string-search "journal backup" (romacs-agent-history-tests--page-all chat)))
            (kill-buffer chat)))
        ;; A non-local exit during fill leaves --filled nil so a retry succeeds.
        (let ((failed nil))
          (cl-letf (((symbol-function 'romacs-agent-log-source-fill)
                     (lambda (&rest _) (setq failed t) (error "boom"))))
            (should-error (romacs-agent-history-tests--board-open sid)))
          (should failed)
          (let ((retry (romacs-agent-history-tests--board-open sid)))
            (should (string-search "journal backup" (romacs-agent-history-tests--page-all retry)))))))))

(ert-deftest romacs-agent-history-round-trip-switch-same-prompt-uses-journal ()
  ;; SP-02: a legacy round-trip Claude -> Codex -> Claude session whose first
  ;; prompt repeats in both Claude conversations must stay on the journal path
  ;; and never certify an incomplete segment list.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((sid "ac123456-7701-4111-8111-111111111111")
        (seg-a "aa123456-7701-4111-8111-111111111111"))
    (romacs-agent-history-tests--with-stored sid seg-a
      (let ((m (romacs-agent--read-json manifest)))
        (puthash "startHarness" "claude" m)
        (romacs-agent--write-json manifest m))
      (romacs-agent-history-tests--append-journal journal 1 "note" (romacs-mcp--object "type" "run" "harness" "claude" "provider" "claude"))
      (romacs-agent-history-tests--append-journal journal 2 "in" (romacs-agent-history-tests--user-obj "Look at the current diff" "old-req"))
      (romacs-agent-history-tests--append-journal journal 3 "note" (romacs-mcp--object "type" "run" "harness" "codex" "provider" "codex"))
      (romacs-agent-history-tests--append-journal journal 4 "in" (romacs-mcp--object "prompt" "codex-only middle turn"))
      (romacs-agent-history-tests--append-journal journal 5 "note" (romacs-mcp--object "type" "run" "harness" "claude" "provider" "claude"))
      (romacs-agent-history-tests--append-journal journal 6 "in" (romacs-agent-history-tests--user-obj "Look at the current diff" "new-req"))
      (romacs-agent-history-tests--write-log proj seg-a '("Look at the current diff"))
      (let* ((chat (romacs-agent-history-tests--board-open sid))
             (text (romacs-agent-history-tests--page-all chat)))
        (should (string-search "codex-only middle turn" text))
        (should-not (gethash "segments" (romacs-agent--read-json manifest)))))))

(ert-deftest romacs-agent-history-repeated-prompt-uses-exact-uuid-never-text ()
  ;; SP-04a-1: turn-at-point request id comes only from exact uuid pairing in
  ;; romacs.jsonl, never text matching; an unwritten repeat cannot steal a
  ;; visible turn's target, and an unpaired turn has no target.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((sid "ac123456-7702-4111-8111-111111111111")
        (seg-a "aa123456-7702-4111-8111-111111111111"))
    (romacs-agent-history-tests--with-stored sid seg-a
      (let* ((m (romacs-agent--read-json manifest))
             (log (romacs-agent-history-tests--write-log proj seg-a '("Continue")))
             (reply (romacs-agent-history-tests--assistant-obj "first turn reply" "assistant-1" "u1")))
        (puthash "segments" (romacs-agent--segments-object (list (list :harness 'claude :config-dir cfg :id seg-a))) m)
        (romacs-agent--write-json manifest m)
        (romacs-agent-history-tests--json-line log reply)
        (romacs-agent-history-tests--append-journal journal 1 "in" (romacs-agent-history-tests--user-obj "Continue" "request-visible"))
        (romacs-agent-history-tests--append-journal journal 2 "out" reply)
        (romacs-agent-history-tests--append-journal journal 3 "in" (romacs-agent-history-tests--user-obj "Continue" "request-never-logged"))
        ;; Without romacs.jsonl: no exact pair -> nil target, never guesses request-never-logged.
        (let ((unpaired (romacs-agent-history-tests--board-open sid)))
          (with-current-buffer unpaired
            (goto-char (point-min)) (search-forward "Continue")
            (should-not (romacs-agent-log-turns-here)))
          (kill-buffer unpaired))
        ;; With exact romacs.jsonl pairing: u1 maps to request-visible, never u2.
        (let ((rlog (expand-file-name "romacs.jsonl" dir)))
          (romacs-agent-history-tests--json-line rlog (romacs-mcp--object "type" "sent" "request" "request-visible" "uuid" "u1"))
          (romacs-agent-history-tests--json-line rlog (romacs-mcp--object "type" "sent" "request" "request-never-logged" "uuid" "u2")))
        (let ((paired (romacs-agent-history-tests--board-open sid)))
          (with-current-buffer paired
            (goto-char (point-min)) (search-forward "Continue")
            (should (equal (romacs-agent-log-turns-here) "request-visible"))))))))

(ert-deftest romacs-agent-history-long-reply-keeps-exact-request-and-log-denial ()
  ;; SP-04a-2: a 600 KiB assistant reply does not orphan a turn's request id
  ;; (paired via romacs.jsonl) or a denial reason recorded in Claude's log
  ;; tool_result (is_error: true).
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((sid "ac123456-7703-4111-8111-111111111111")
        (seg-a "aa123456-7703-4111-8111-111111111111"))
    (romacs-agent-history-tests--with-stored sid seg-a
      (let* ((m (romacs-agent--read-json manifest))
             (log (romacs-agent-history-tests--write-log proj seg-a '("long output prompt")))
             (rlog (expand-file-name "romacs.jsonl" dir))
             (tool-call (romacs-mcp--object "type" "assistant" "uuid" "a1" "parentUuid" "u1" "message"
                                            (romacs-mcp--object "id" "a1" "role" "assistant" "content"
                                                                (vector (romacs-mcp--object "type" "tool_use" "id" "tu-1"
                                                                                            "name" "Bash"
                                                                                            "input" (romacs-mcp--object "command" "echo x"))))))
             (denied-result (romacs-mcp--object "type" "user" "uuid" "tr-1" "parentUuid" "a1" "message"
                                                (romacs-mcp--object "role" "user" "content"
                                                                    (vector (romacs-mcp--object "type" "tool_result"
                                                                                                "tool_use_id" "tu-1"
                                                                                                "is_error" t
                                                                                                "content" "distinct pre-output denial")))))
             (big (romacs-agent-history-tests--assistant-obj (concat "visible large reply " (make-string (* 600 1024) ?x)) "big" "tr-1")))
        (puthash "segments" (romacs-agent--segments-object (list (list :harness 'claude :config-dir cfg :id seg-a))) m)
        (romacs-agent--write-json manifest m)
        (romacs-agent-history-tests--json-line log tool-call)
        (romacs-agent-history-tests--json-line log denied-result)
        (romacs-agent-history-tests--json-line log big)
        (romacs-agent-history-tests--json-line rlog (romacs-mcp--object "type" "sent" "request" "request-big" "uuid" "u1"))
        (romacs-agent-history-tests--append-journal journal 1 "in" (romacs-agent-history-tests--user-obj "long output prompt" "request-big"))
        (romacs-agent-history-tests--append-journal journal 2 "out" big)
        (let* ((chat (romacs-agent-history-tests--board-open sid))
               (text (romacs-agent-history-tests--page-all chat)))
          (should (string-search "distinct pre-output denial" text))
          (with-current-buffer chat
            (goto-char (point-min)) (search-forward "long output prompt")
            (should (equal (romacs-agent-log-turns-here) "request-big"))))))))

(ert-deftest romacs-agent-history-page-caps-answers-and-avoids-sqlite-scan ()
  ;; SP-04b: a turn with 400 approval answers caps injected answer notes at 20
  ;; per page with a "more in the journal view" note and performs zero SQLite
  ;; queries on the events table during paging.
  (skip-unless (and (fboundp 'romacs--harness-log-open)
                    (fboundp 'sqlite-available-p) (sqlite-available-p)))
  (let ((sid "ac123456-7704-4111-8111-111111111111")
        (seg-a "aa123456-7704-4111-8111-111111111111"))
    (romacs-agent-history-tests--with-stored sid seg-a
      (let* ((m (romacs-agent--read-json manifest))

             (romacs-agent-history-page '(1 500 1))
             (log (romacs-agent-history-tests--write-log proj seg-a '("long-running turn prompt")))
             (rlog (expand-file-name "romacs.jsonl" dir))
             (sqlite-queries 0))
        (puthash "segments" (romacs-agent--segments-object (list (list :harness 'claude :config-dir cfg :id seg-a))) m)
        (romacs-agent--write-json manifest m)
        (dotimes (i 17)
          (romacs-agent-history-tests--json-line
           log (romacs-agent-history-tests--assistant-obj (format "native row %d" i)
                                                          (format "tool-%d" i)
                                                          (if (= i 0) "u1" (format "tool-%d" (1- i))))))
        (romacs-agent-history-tests--json-line rlog (romacs-mcp--object "type" "sent" "request" "req-1" "uuid" "u1"))
        (dotimes (i 400)
          (romacs-agent-history-tests--json-line
           rlog (romacs-mcp--object "type" "answer" "turnUuid" "u1" "by" "user" "request" (format "perm-%d" (+ i 2))
                                    "decision" "deny" "reason" (format "audit answer %d" (+ i 2)))))
        (romacs-agent-test-old-records
         (romacs-agent--make :id sid)
         (cons (json-serialize (romacs-mcp--object "seq" 1 "in" (romacs-agent-history-tests--user-obj "long-running turn prompt" "req-1")))
               (mapcar (lambda (seq)
                         (json-serialize
                          (romacs-mcp--object "seq" seq "note"
                                              (romacs-mcp--object "type" "answer" "turnUuid" "u1" "by" "user"
                                                                  "request" (format "perm-%d" seq) "decision" "deny"
                                                                  "reason" (format "audit answer %d" seq)))))
                       (number-sequence 2 401))))
        ;; Load the session first so the query count isolates paging (open + page-up).
        (romacs-agent-get sid)
        (let ((orig-select (symbol-function 'sqlite-select)))
          (cl-letf (((symbol-function 'sqlite-select)
                     (lambda (conn sql &rest rest)
                       (when (string-search "from events" sql) (cl-incf sqlite-queries))
                       (apply orig-select conn sql rest))))
            (let* ((chat (romacs-agent-history-tests--board-open sid))
                   (text (romacs-agent-history-tests--page-all chat)))
              (should (= sqlite-queries 0))
              (should (string-search "more in the journal view" text))
              (with-current-buffer chat
                (should (<= (how-many "audit answer " (point-min) romacs-agent-log--end) 20))
                (goto-char (point-min))
                (should (search-forward "more in the journal view" nil t))
                (backward-char 4)
                (let ((jbuf (save-window-excursion (romacs-agent-log-open))))
                  (should (buffer-live-p jbuf))
                  (unwind-protect
                      (with-current-buffer jbuf
                        (should (string-search "audit answer 25" (buffer-string))))
                    (kill-buffer jbuf)))))))))))

(ert-deftest romacs-agent-history-quit-during-enrichment-closes-handle ()
  ;; SP-05a: a quit raised during enrichment after native open must not leak
  ;; the native transcript handle.
  (skip-unless (fboundp 'romacs--harness-log-open))
  (let ((sid "ac123456-7705-4111-8111-111111111111")
        (seg-a "aa123456-7705-4111-8111-111111111111"))
    (romacs-agent-history-tests--with-stored sid seg-a
      (let* ((m (romacs-agent--read-json manifest))
             (romacs-agent-history-page '(1 500 1))
             (handle nil)
             (native-open (symbol-function 'romacs--harness-log-open)))
        (puthash "segments" (romacs-agent--segments-object (list (list :harness 'claude :config-dir cfg :id seg-a))) m)
        (romacs-agent--write-json manifest m)
        (romacs-agent-history-tests--write-log proj seg-a '("first" "second" "third" "fourth"))
        (unwind-protect
            (progn
              (cl-letf (((symbol-function 'romacs--harness-log-open)
                         (lambda (&rest args) (setq handle (apply native-open args))))
                        ((symbol-function 'romacs-agent-history-enrich-page)
                         (lambda (&rest _)
                           (setq quit-flag t)
                           (romacs--maybe-quit))))
                (should (eq (condition-case nil (romacs-agent-history-tests--board-open sid) (quit 'quit)) 'quit)))
              (when-let* ((chat (gethash sid romacs-agent-log--chats)))
                (kill-buffer chat))
              (should (integerp handle))
              (should-not (condition-case nil (progn (romacs--harness-log-fill handle 'up 1 500 1) t)
                            (error nil))))
          (when handle (ignore-errors (romacs--harness-log-close handle))))))))

(ert-deftest romacs-agent-history-new-chat-writes-exact-uuids-to-romacs-jsonl ()
  ;; Sending a prompt and answering an approval on a new Claude chat records
  ;; the shared turn uuid and romacsRequest in romacs.jsonl for exact pairing.
  (let ((sid "ac123456-7706-4111-8111-111111111111")
        (seg-a "aa123456-7706-4111-8111-111111111111"))
    (romacs-agent-history-tests--with-stored sid seg-a
      (let ((session (romacs-agent-get sid))
            (wire-uuid nil)
            (rec-uuid nil))
        (cl-letf (((symbol-function 'romacs-agent--fold-now) #'ignore)
                  ((symbol-function 'romacs-agent--line)
                   (lambda (_s wire &optional record)
                     (when record
                       (setq wire-uuid (gethash "uuid" wire)
                             rec-uuid (gethash "uuid" record)))))
                  ((symbol-function 'romacs-agent--input-sent) #'ignore)
                  ((symbol-function 'romacs-agent--note) #'ignore))
          (romacs-agent--input session "hello exact uuid")
          (should (stringp wire-uuid))
          (should (equal wire-uuid rec-uuid))
          (puthash "perm-9" (romacs-mcp--object "tool_name" "Bash" "input" (romacs-mcp--object))
                   (romacs-agent-approvals session))
          (romacs-agent--answer session "perm-9" nil "user denied reason" 'user))
        (let ((index (romacs-agent-history-romacs-index session)))
          (should index)
          (should (equal (gethash wire-uuid (car index)) 1))
          (let ((ans (gethash wire-uuid (cdr index))))
            (should (= (car ans) 1))
            (should (equal (plist-get (cadr ans) :reason) "user denied reason"))))))))

(ert-deftest romacs-agent-history-reads-a-transcript-however-spaced ()
  ;; A transcript written again by another JSON writer, spaced: read as one
  ;; the harness wrote compactly.
  (let ((file (make-temp-file "romacs-history-spaced" nil ".jsonl")) (buffer nil))
    (unwind-protect
        (progn
          (with-temp-file file
            (insert "{\"type\": \"user\", \"message\": {\"role\": \"user\", \"content\": \"spaced words\"}}\n"
                    "{\"type\" : \"assistant\", \"message\": {\"id\": \"m1\", \"content\": [{\"type\": \"text\", \"text\": \"spaced reply\"}]}}\n"))
          (save-window-excursion
            (setq buffer (romacs-agent-history-open (list :path file :title "s" :harness 'claude :id "s1" :cwd "/"))))
          (with-current-buffer buffer
            (should (string-match-p "spaced words" (buffer-string)))
            (should (string-match-p "spaced reply" (buffer-string))))
          ;; Codex's kept lines, spaced, are kept too.
          (with-temp-file file
            (insert "{\"type\": \"response_item\", \"payload\": {\"type\": \"message\", \"role\": \"user\"}}\n"
                    "{\"type\": \"event_msg\", \"payload\": {\"type\": \"item_completed\", \"item\": {\"type\": \"UserMessage\"}}}\n"
                    "{\"type\": \"event_msg\", \"payload\": {\"type\": \"agent_reasoning\"}}\n"))
          (should (= (length (romacs-agent-transcript-read file 0 (file-attribute-size (file-attributes file))
                                                         (romacs-agent-history--get 'codex :keep)))
                     2))
          ;; Its keys in any order, and the last line without its newline.
          (with-temp-file file
            (insert "{\"payload\": {\"item\": {\"content\": [], \"type\": \"UserMessage\"}, \"type\": \"item_completed\"}, \"type\": \"event_msg\"}\n"
                    "{\"payload\": {\"type\": \"message\"}, \"type\": \"response_item\"}"))
          (should (= (length (romacs-agent-transcript-read file 0 (file-attribute-size (file-attributes file))
                                                         (romacs-agent-history--get 'codex :keep)))
                     2))
          ;; A read ending after a whole object, before its newline and the
          ;; file's end, leaves it out: the line may go on.
          (with-temp-file file
            (insert "{\"payload\": {\"type\": \"message\"}, \"type\": \"response_item\"}\n"
                    "{\"payload\": {\"type\": \"message\"}, \"type\": \"response_item\"}\n"))
          (should (= (length (romacs-agent-transcript-read file 0 (1- (file-attribute-size (file-attributes file)))
                                                         (romacs-agent-history--get 'codex :keep)))
                     1)))
      (when (buffer-live-p buffer) (kill-buffer buffer))
      (delete-file file))))

(provide 'romacs-agent-history-tests)
;;; romacs-agent-history-tests.el ends here

(ert-deftest romacs-agent-history-an-import-without-its-transcript-makes-nothing ()
  ;; An import given no transcript, or one not there (a listing read before
  ;; its scan, an item gone since): refused before anything is made.
  (let* ((root (make-temp-file "romacs-import-" t))
         (process-environment (cons (concat "XDG_STATE_HOME=" root) process-environment)))
    (unwind-protect
        (progn
          (should-error (romacs-agent-import 'claude "aaaaaaaa-0000-4000-8000-000000000001" nil root "t" "claude" nil)
                        :type 'user-error)
          (should-error (romacs-agent-import 'claude "aaaaaaaa-0000-4000-8000-000000000001"
                                             (expand-file-name "gone.jsonl" root) root "t" "claude" nil)
                        :type 'user-error)
          (should-not (file-exists-p (romacs-agent--state-root))))
      (delete-directory root t))))

(ert-deftest romacs-agent-history-a-harness-defined-in-a-file-is-scanned-from-it ()
  ;; A harness an init or a package defines: its file is kept, and the
  ;; process that writes the transcripts' rows loads it, so its
  ;; transcripts are listed too.
  (let* ((file (make-temp-file "romacs-driver-" nil ".el"
                               "(romacs-agent-define-harness 'romacs-history-test-driver :display \"T\")\n"))
         (romacs-agent--drivers (copy-sequence romacs-agent--drivers))
         (romacs-agent--driver-table (copy-hash-table romacs-agent--driver-table)))
    (unwind-protect
        (progn
          (load file nil t)
          (should (equal (plist-get (romacs-agent--driver-of 'romacs-history-test-driver) :file) file))
          (should (member file (romacs-agent--driver-files))))
      (delete-file file))))

(ert-deftest romacs-agent-history-reads-a-registered-format ()
  (let ((file (make-temp-file "romacs-history-" nil ".jsonl"
                             "{\"message\":\"custom prompt\"}\n{\"skip\":true}\n"))
        (romacs-agent--drivers romacs-agent--drivers)
        (romacs-agent--driver-table (copy-hash-table romacs-agent--driver-table))
        (romacs-agent--driver-generation romacs-agent--driver-generation)
        (romacs-agent-history--descriptions (make-hash-table :test #'equal)))
    (unwind-protect
        (let ((find-file (lambda (_dir id) (and (equal id "custom") file)))
              (read-events (lambda (rows)
                             (mapcar (lambda (row) (list :type 'input :text (gethash "message" row))) rows))))
          (romacs-agent-define-harness 'history-test :config-default "/tmp"
                                       :history (list :find find-file :keep (lambda (row) (gethash "message" row))
                                                      :describe (lambda (rows _path) (list :title (gethash "message" (car rows))))
                                                      :events read-events))
          (let ((item (romacs-agent-history-find 'history-test nil "custom")))
            (should (equal (plist-get item :title) "custom prompt"))
            (should (equal (romacs-agent-history-events 'history-test item)
                           '(((:type input :text "custom prompt")))))))
      (delete-file file))))

(ert-deftest romacs-agent-history-a-scan-loads-harnesses-with-what-they-require ()
  ;; The scan's process loads each harness's file with this editor's
  ;; `load-path', so a library it requires from elsewhere is found; one
  ;; that fails to load leaves the others.
  (let* ((root (make-temp-file "romacs-drivers-" t))
         (helpers (expand-file-name "helpers" root))
         (good (expand-file-name "good-driver.el" root))
         (bad (expand-file-name "bad-driver.el" root))
         (load-path (cons helpers load-path))
         (romacs-agent--drivers (list (list 'bad :file bad) (list 'good :file good))))
    (unwind-protect
        (progn
          (make-directory helpers)
          (write-region "(provide 'romacs-history-test-helper)\n" nil (expand-file-name "romacs-history-test-helper.el" helpers))
          (write-region "(require 'romacs-history-test-helper)\n(provide 'romacs-history-test-good)\n" nil good)
          (write-region "(error \"Broken driver\")\n" nil bad)
          (with-temp-buffer
            (call-process (expand-file-name invocation-name invocation-directory) nil t nil "--batch"
                          "-l" "romacs-agent-history"
                          "--eval" (prin1-to-string `(romacs-agent--load-driver-sources ',(romacs-agent--driver-sources)))
                          "--eval" "(princ (list (featurep 'romacs-history-test-helper) (featurep 'romacs-history-test-good)))")
            (should (string-search "(t t)" (buffer-string)))))
      (delete-directory root t))))

(ert-deftest romacs-agent-history-codex-head-escalates-without-sqlite ()
  ;; Direct Rust scan escalates past 128 KiB to find a Codex prompt without SQLite.
  (let* ((root (make-temp-file "romacs-history-" t))
         (day (expand-file-name "sessions/2026/11/03" root))
         (id "01234567-89ab-4cde-8012-3456789abcde")
         (path (expand-file-name (format "rollout-2026-11-03-%s.jsonl" id) day))
         (romacs-agent-history--listing nil)
         (romacs-agent-history--descriptions (make-hash-table :test #'equal)))
    (unwind-protect
        (cl-letf (((symbol-function 'romacs-agent-history--places)
                   (lambda () (list (list root 'codex "codex" root))))
                  ((symbol-function 'sqlite-open) (lambda (&rest _) (error "SQLite must not be opened"))))
          (make-directory day t)
          (with-temp-file path
            (insert (format "{\"type\":\"session_meta\",\"payload\":{\"id\":\"%s\",\"cwd\":\"/late\"}}\n" id)
                    (format "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"content\":\"%s\"}}\n" (make-string 140000 ?a))
                    "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"found late\"}}\n"))
          (romacs-agent-history-list)
          (should (= (length romacs-agent-history--listing) 1))
          (should (equal (plist-get (car romacs-agent-history--listing) :title) "found late"))
          (should (equal (plist-get (car romacs-agent-history--listing) :cwd) "/late")))
      (delete-directory root t))))

(ert-deftest romacs-agent-history-unreadable-transcript-is-not-cached-as-untitled ()
  ;; S5B-05: a temporary read failure on a transcript is never cached as
  ;; untitled; once readable again with the same mtime/size, relisting finds
  ;; its real title.
  (skip-unless (and (fboundp 'set-file-modes) (not (eql (user-uid) 0))))
  (let* ((config (make-temp-file "romacs-history-s5b05-" t))
         (romacs-agent-history--listing nil)
         (romacs-agent-history--descriptions (make-hash-table :test #'equal)))
    (unwind-protect
        (cl-letf (((symbol-function 'romacs-agent-history--places)
                   (lambda () (list (list config 'claude "claude" config)))))
          (let ((path (romacs-agent-history-tests--transcript config romacs-agent-history-tests--id "real title")))
            (set-file-modes path #o000)
            (unwind-protect
                (progn
                  (romacs-agent-history-list)
                  (should-not (gethash path romacs-agent-history--descriptions))
                  (set-file-modes path #o600)
                  (romacs-agent-history-list)
                  (should (= (length romacs-agent-history--listing) 1))
                  (should (equal (plist-get (car romacs-agent-history--listing) :title) "real title")))
              (ignore-errors (set-file-modes path #o600)))))
      (delete-directory config t))))

(ert-deftest romacs-agent-history-arrivals-are-rounds-of-their-own ()
  ;; A notification Claude Code wrote into a transcript: an arrival, a
  ;; round of its own, its answer's turn ended; never the user's prompt.
  (let ((file (make-temp-file "romacs-history" nil ".jsonl")))
    (unwind-protect
        (progn
          (with-temp-file file
            (dolist (line '("{\"type\":\"user\",\"timestamp\":\"2026-11-20T10:00:00Z\",\"message\":{\"content\":\"build it\"}}"
                            "{\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"content\":[{\"type\":\"text\",\"text\":\"Started.\"}]}}"
                            "{\"type\":\"user\",\"timestamp\":\"2026-11-20T10:01:00Z\",\"message\":{\"content\":\"<task-notification>\\n<status>completed</status>\\n<summary>Build done</summary>\\n<result>all 40 ok</result>\\n</task-notification>\"}}"
                            "{\"type\":\"assistant\",\"message\":{\"id\":\"m2\",\"content\":[{\"type\":\"text\",\"text\":\"It passed.\"}]}}"))
              (insert line "\n")))
          (let* ((events (car (romacs-agent-history-events 'claude (list :path file :size (file-attribute-size (file-attributes file))))))
                 (types (mapcar (lambda (e) (plist-get e :type)) events))
                 (arrival (seq-find (lambda (e) (eq (plist-get e :type) 'arrival)) events)))
            (should (equal (plist-get arrival :text) "Build done"))
            (should (string-match-p "all 40 ok" (plist-get arrival :full)))
            (should-not (seq-find (lambda (e) (and (eq (plist-get e :type) 'input)
                                                   (string-match-p "task-notification" (plist-get e :text))))
                                  events))
            ;; Each round ended: one turn end after each opener.
            (should (= (cl-count 'done types) 2))))
      (delete-file file))))

;;; romacs-agent-service-tests.el --- The agents service and a client of it -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>
(require 'ert)
(require 'cl-lib)
(require 'romacs-mcp)
(require 'romacs-test-socket)

(let ((romacs-mcp-call-function romacs-mcp-call-function)
      (romacs-mcp-tools (copy-alist romacs-mcp-tools)))
  (require 'romacs-agent)
  (require 'romacs-agent-service)
  (require 'romacs-agent-client))
(require 'romacs-agent-test-stored)
;; Remote file names, as the editor and the headless service have them.
(require 'romacs-remote)

(defun romacs-agent-service-tests--make (id state now &rest fields)
  "Register a session ID in STATE at NOW, with extra FIELDS."
  (let ((session (apply #'romacs-agent--make
                        (append fields (list :id id :harness 'claude :provider "claude" :title id
                                             :state state :cwd "/p/one/" :last-time now)))))
    (puthash id session romacs-agent--sessions)
    (romacs-agent--index session)
    session))

(defmacro romacs-agent-service-tests--with (&rest body)
  "BODY with a registry of its own, no store, `mk' making a session in it
\(ID STATE &rest FIELDS), a service on a socket of its own (`socket'),
and `wait' waiting until its form holds (5 s at most)."
  (declare (indent 0))
  `(let* ((root (romacs-test-socket-directory "rsv"))
          (socket (expand-file-name "s.sock" root))
          (romacs-agent--sessions (make-hash-table :test #'equal))
          (romacs-agent--children (make-hash-table :test #'equal))
          (romacs-agent-event-functions nil)
          (romacs-agent-client-rows-functions nil)
          (now (float-time)))
     (cl-letf (((symbol-function 'romacs-agent-index-unloaded) #'ignore)
               ((symbol-function 'romacs-agent-index-one) #'ignore))
       (cl-flet ((mk (id state &rest fields)
                   (apply #'romacs-agent-service-tests--make id state now fields)))
         (unwind-protect
             (cl-macrolet ((wait (form) `(let ((deadline (+ (float-time) 5)))
                                            (while (and (not ,form) (< (float-time) deadline))
                                              (accept-process-output nil 0.02))
                                            ,form)))
               ,@body)
           (romacs-agent-service-stop)
           (delete-directory root t))))))

(defun romacs-agent-service-tests--row (id &optional parent done)
  "A 23-element disk row (`romacs-agent-store--row-of') of an idle Claude
session ID in /p/, delegated by PARENT, its turns done through DONE."
  (list id nil "claude" nil nil nil "/p/" parent "idle" nil nil nil (or done 0)
        nil nil nil 0 nil nil nil nil 0 nil))

(defun romacs-agent-service-tests--raw (socket)
  "A raw connection to SOCKET whose lines are kept, in order, under its
`lines' property."
  (let ((process (make-network-process :name "rsv-raw" :family 'local :service socket :noquery t
                                       :coding 'no-conversion :sentinel #'ignore
                                       :filter (lambda (process chunk)
                                                 (process-put process 'partial (concat (process-get process 'partial) chunk))
                                                 (let ((lines (split-string (process-get process 'partial) "\n")))
                                                   (process-put process 'partial (car (last lines)))
                                                   (process-put process 'lines (append (process-get process 'lines)
                                                                                      (mapcar #'json-parse-string (butlast lines)))))))))
    process))

(ert-deftest romacs-agent-service-mirrors-the-board ()
  ;; A client's rows are the board's: each key made by the service, as the
  ;; board makes it; a running session reads running, from the service.
  (romacs-agent-service-tests--with
    (mk "busy" 'running)
    (mk "done" 'idle :done-seq 3)
    (mk "kid" 'running :options '(:parent "busy"))
    (romacs-agent-service-start socket)
    (let ((client (romacs-agent-client-connect socket)))
      (should (wait (romacs-agent-client-revision client)))
      (let ((rows (romacs-agent-client-rows client)))
        (should (= (hash-table-count rows) 3))
        (dolist (id '("busy" "done" "kid"))
          (should (equal (gethash "key" (gethash id rows))
                         (symbol-name (romacs-agent-summary-state-key (romacs-agent-summary id))))))
        (should (equal (gethash "key" (gethash "busy" rows)) "working"))
        (should (equal (gethash "state" (gethash "kid" rows)) "running"))
        (should (equal (gethash "children" (gethash "busy" rows)) 1))
        (should (equal (gethash "parent" (gethash "kid" rows)) "busy"))
        (should (eq (gethash "effort" (gethash "kid" rows)) :null))))))

(ert-deftest romacs-agent-service-tells-what-changed ()
  ;; A session's change reaches the client as the next revision, its row
  ;; alone; a session gone, by its id.
  (romacs-agent-service-tests--with
    (let ((busy (mk "busy" 'running)))
      (mk "other" 'idle)
      (romacs-agent-service-start socket)
      (let* ((client (romacs-agent-client-connect socket)) (seen nil))
        (should (wait (romacs-agent-client-revision client)))
        (let ((revision (romacs-agent-client-revision client)))
          (add-hook 'romacs-agent-client-rows-functions (lambda (_ changed removed) (push (list changed removed) seen)))
          (setf (romacs-agent-state busy) 'idle)
          ;; As the editor tells a change made beside its events.
          (romacs-agent--changed busy)
          (should (wait (eql (romacs-agent-client-revision client) (1+ revision))))
          (should (equal (gethash "state" (gethash "busy" (romacs-agent-client-rows client))) "idle"))
          (should (equal seen '((("busy") nil))))
          ;; Gone without an event: the next whole pass says so.
          (remhash "other" romacs-agent--sessions)
          (romacs-agent-service--refresh t)
          (should (wait (eql (romacs-agent-client-revision client) (+ 2 revision))))
          (should-not (gethash "other" (romacs-agent-client-rows client)))
          (should (equal (car seen) '(nil ("other")))))))))

(ert-deftest romacs-agent-service-rows-list-the-running-workers ()
  ;; A row lists the work its harness still runs, with the record it was
  ;; read at; put to sleep here, with no event its followers are sent,
  ;; its next row lists none.
  (let* ((romacs-agent--sessions (make-hash-table :test #'equal))
         (romacs-agent--children (make-hash-table :test #'equal))
         (romacs-agent-ui--children-changed (make-hash-table :test #'eq))
         (romacs-agent-ui--children-timer 'coalesced)
         (busy (romacs-agent-service-tests--make "busy" 'idle (float-time))))
    (cl-letf (((symbol-function 'romacs-agent-index-unloaded) #'ignore)
              ((symbol-function 'romacs-agent-index-one) #'ignore))
      (romacs-agent-ui-track-workers busy '(:type task :id "t9" :state started :task "b1" :background t))
      (romacs-agent-ui-track-workers busy '(:type task :id "t8" :state started :task "b2"))
      (setf (romacs-agent-seq busy) 12)
      (let ((workers (gethash "workers" (romacs-agent-service-row (romacs-agent-summary "busy")))))
        (should (= (gethash "seq" workers) 12))
        (should (equal (sort (append (gethash "running" workers) nil) #'string<) '("t8" "t9"))))
      (romacs-agent-ui-track-workers busy '(:type status :text "asleep"))
      (romacs-agent-ui--summarize-children busy)
      (should (equal (gethash "running" (gethash "workers" (romacs-agent-service-row (romacs-agent-summary "busy"))))
                     []))
      ;; Not loaded here: its work is not known.
      (remhash "busy" romacs-agent--sessions)
      (should (eq (romacs-agent-service--workers (romacs-agent-summary--make :id "busy")) :null)))))

(ert-deftest romacs-agent-service-counts-a-new-child ()
  ;; A task delegated after the list was made: its parent's row counts it,
  ;; though only the child raised an event.
  (romacs-agent-service-tests--with
    (mk "lead" 'running)
    (romacs-agent-service-start socket)
    (let ((client (romacs-agent-client-connect socket)))
      (should (wait (romacs-agent-client-revision client)))
      (should (equal (gethash "children" (gethash "lead" (romacs-agent-client-rows client))) 0))
      (let ((kid (mk "kid" 'running :options '(:parent "lead"))))
        (run-hook-with-args 'romacs-agent-event-functions kid '(:type changed)))
      (should (wait (gethash "kid" (romacs-agent-client-rows client))))
      (should (equal (gethash "children" (gethash "lead" (romacs-agent-client-rows client))) 1)))))

(ert-deftest romacs-agent-service-skips-unchanged-summaries ()
  (romacs-agent-service-tests--with
    (romacs-agent-service-tests--make "lead" 'idle 1)
    (romacs-agent-service-tests--make "kid" 'idle 1 :options '(:parent "lead"))
    (let ((romacs-agent-service--list (romacs-agent-service--list-make)))
      (romacs-agent-service--refresh t)
      (let ((revision (romacs-agent-service--list-revision romacs-agent-service--list))
            (build (symbol-function 'romacs-agent-service-row))
            (built nil))
        (cl-letf (((symbol-function 'romacs-agent-service-row)
                   (lambda (summary)
                     (push (romacs-agent-summary-id summary) built)
                     (funcall build summary))))
          (romacs-agent-service--refresh t)
          (should-not built)
          (let ((romacs-agent-service--dirty '("kid")))
            (romacs-agent-service--refresh))
          (should-not built)
          (romacs-agent--summary-stale "kid")
          (romacs-agent-service--refresh t)
          (should (equal built '("kid")))
          (setq built nil)
          (romacs-agent-service--refresh t)
          (should-not built)
          (should (= (romacs-agent-service--list-revision romacs-agent-service--list) revision)))))))

(ert-deftest romacs-agent-service-whole-remakes-only-the-changed-summary ()
  (romacs-agent-service-tests--with
    (romacs-agent-service-tests--make "lead" 'idle 1)
    (romacs-agent-service-tests--make "other" 'idle 1)
    (let ((kid (romacs-agent-service-tests--make "kid" 'idle 1 :options '(:parent "lead")))
          (romacs-agent-service--list (romacs-agent-service--list-make)))
      (romacs-agent-service--refresh t)
      (let ((revision (romacs-agent-service--list-revision romacs-agent-service--list))
            (romacs-agent-service--peers
             (list (romacs-agent-rpc-make nil (romacs-agent-service--peer-make :watching t))))
            (build (symbol-function 'romacs-agent-service-row))
            (built nil) (sent nil))
        (cl-letf (((symbol-function 'romacs-agent-service-row)
                   (lambda (summary)
                     (push (romacs-agent-summary-id summary) built)
                     (funcall build summary)))
                  ((symbol-function 'romacs-agent-rpc-send)
                   (lambda (_ message) (push message sent))))
          (setf (romacs-agent-title kid) "New title")
          (romacs-agent--summary-stale "kid")
          (romacs-agent-service--refresh t))
        (should (equal built '("kid")))
        (should (= (length sent) 1))
        (should (equal (gethash "method" (car sent)) "agents/sessions.changed"))
        (let* ((params (gethash "params" (car sent)))
               (rows (gethash "rows" params)))
          (should (= (gethash "revision" params) (1+ revision)))
          (should (= (length rows) 1))
          (should (equal (gethash "id" (aref rows 0)) "kid"))
          (should (equal (gethash "title" (aref rows 0)) "New title"))
          (should (equal (gethash "removed" params) [])))))))

(ert-deftest romacs-agent-service-whole-counts-children-of-kept-parents ()
  (romacs-agent-service-tests--with
    (romacs-agent-service-tests--make "old" 'idle 1)
    (romacs-agent-service-tests--make "new" 'idle 1)
    (let ((romacs-agent-service--list (romacs-agent-service--list-make)))
      (romacs-agent-service--refresh t)
      (let ((rows (romacs-agent-service--list-rows romacs-agent-service--list))
            (old (romacs-agent-summary "old"))
            (new (romacs-agent-summary "new"))
            (kid (romacs-agent-service-tests--make "kid" 'idle 1 :options '(:parent "old"))))
        (romacs-agent-service--refresh t)
        (should (= (gethash "children" (gethash "old" rows)) 1))
        (setf (romacs-agent-options kid) '(:parent "new"))
        (romacs-agent--summary-stale "kid")
        (romacs-agent-service--refresh t)
        (should (= (gethash "children" (gethash "old" rows)) 0))
        (should (= (gethash "children" (gethash "new" rows)) 1))
        (remhash "kid" romacs-agent--sessions)
        (romacs-agent-service--refresh t)
        (should-not (gethash "kid" rows))
        (should (= (gethash "children" (gethash "new" rows)) 0))
        (should (eq old (romacs-agent-summary "old")))
        (should (eq new (romacs-agent-summary "new")))))))

(ert-deftest romacs-agent-service-pages-a-list ()
  ;; A list over the reply's budget comes in pages of whole rows, at least
  ;; one each; a token used again, or never made, is stale.
  (romacs-agent-service-tests--with
    (dotimes (i 5) (mk (format "s%d" i) 'idle))
    (let ((romacs-agent-service--unit-budget 1))
      (romacs-agent-service-start socket)
      (let ((client (romacs-agent-client-connect socket)) (pages 0) (stale nil))
        (advice-add 'romacs-agent-client--listed :before (lambda (&rest _) (cl-incf pages)) '((name . rsv-count)))
        (unwind-protect
            (progn
              (should (wait (romacs-agent-client-revision client)))
              (should (= (hash-table-count (romacs-agent-client-rows client)) 5))
              (should (= pages 5)))
          (advice-remove 'romacs-agent-client--listed 'rsv-count))
        (romacs-agent-client-request client "agents/page" (romacs-agent-rpc-object "more" "nope")
                                     (lambda (_ error) (setq stale error)))
        (should (wait stale))
        (should (equal (gethash "code" stale) -32017))))))

(ert-deftest romacs-agent-service-wants-hello-first ()
  (romacs-agent-service-tests--with
    (romacs-agent-service-start socket)
    (let ((raw (romacs-agent-service-tests--raw socket)))
      (process-send-string raw "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"agents/nothing\",\"params\":{}}\n")
      (process-send-string raw "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"agents/hello\",\"params\":{\"protocol\":\"romacs-agents\",\"version\":[2,0]}}\n")
      (process-send-string raw "not json\n")
      (should (wait (= (length (process-get raw 'lines)) 3)))
      (pcase-let ((`(,first ,second ,third) (process-get raw 'lines)))
        (should (equal (gethash "code" (gethash "error" first)) -32002))
        (should (equal (gethash "kind" (gethash "data" (gethash "error" second))) "unsupported"))
        (should (equal (gethash "code" (gethash "error" third)) -32700)))
      (delete-process raw))))

(ert-deftest romacs-agent-rpc-never-waits-on-a-peer-that-stops-reading ()
  ;; A peer that never reads: what its socket does not take is queued,
  ;; never waited for, and the connection is closed once the queue is
  ;; over its limit.
  (romacs-agent-service-tests--with
    (romacs-agent-service-start socket)
    (let ((raw (make-network-process :name "rsv-stuck" :family 'local :service socket :noquery t
                                     :coding 'no-conversion :sentinel #'ignore)))
      ;; The stuck peer never reads: its filter is nil and it is stopped.
      (set-process-filter raw nil)
      (stop-process raw)
      (should (wait (car romacs-agent-service--peers)))
      (let* ((rpc (car romacs-agent-service--peers))
             (chunk (make-string (* 512 1024) ?x))
             (start (float-time)) (sent 0))
        (while (and (romacs-agent-rpc-live-p rpc) (< sent 64))
          (romacs-agent-rpc-send rpc (romacs-agent-rpc-object "x" chunk))
          (cl-incf sent))
        (should (< (- (float-time) start) 1.0))
        (should-not (romacs-agent-rpc-live-p rpc))
        (should (< sent 64)))
      (delete-process raw))))

(ert-deftest romacs-agent-service-keeps-rows-small ()
  ;; A title of any length: a row carries its first 1,024 characters.
  (romacs-agent-service-tests--with
    (mk "long" 'idle :title (make-string 5000 ?t))
    (romacs-agent-service-start socket)
    (romacs-agent-service--watch (romacs-agent-rpc-make nil (romacs-agent-service--peer-make))
                                (romacs-agent-rpc-object))
    (let ((row (gethash "long" (romacs-agent-service--list-rows romacs-agent-service--list))))
      (should (= (length (gethash "title" row)) 1024)))))

(ert-deftest romacs-agent-service-pages-removed-ids-too ()
  ;; Removed ids are units of a page as rows are: a page holds at least
  ;; one, never more than its budget, and the rest continue it.
  (let* ((romacs-agent-service--unit-budget 1)
         (rpc (romacs-agent-rpc-make nil (romacs-agent-service--peer-make)))
         (first (romacs-agent-service--paged rpc (list :revision 3 :reset nil :rows nil :removed '("a" "b" "c"))))
         (second (romacs-agent-service--paged
                  rpc (cddr (assoc (gethash "more" first) (romacs-agent-service--peer-tokens (romacs-agent-rpc-data rpc)))))))
    (should (equal (gethash "removed" first) ["a"]))
    (should (stringp (gethash "more" first)))
    (should (equal (gethash "removed" second) ["b"]))
    (should (eq (gethash "reset" second) :false))))

(ert-deftest romacs-agent-service-a-watch-lists-rows-as-registered ()
  ;; As recent, the rows come in the order the sessions were registered,
  ;; whatever their ids or directories.
  (romacs-agent-service-tests--with
    (dolist (id '("52" "51" "50" "4f" "4e" "4d")) (mk id 'idle :dir (expand-file-name id root)))
    (romacs-agent-service-start socket)
    (let ((raw (romacs-agent-service-tests--raw socket)))
      (process-send-string raw "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"agents/hello\",\"params\":{\"protocol\":\"romacs-agents\",\"version\":[1,0]}}\n")
      (process-send-string raw "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"agents/sessions.watch\",\"params\":{\"since\":0}}\n")
      (should (wait (= (length (process-get raw 'lines)) 2)))
      (should (equal (mapcar (lambda (row) (gethash "id" row))
                             (gethash "rows" (gethash "result" (cadr (process-get raw 'lines)))))
                     '("52" "51" "50" "4f" "4e" "4d")))
      (delete-process raw))))

(ert-deftest romacs-agent-service-since-is-of-a-generation ()
  ;; A revision of another generation reads as none: the whole list.
  (romacs-agent-service-tests--with
    (mk "a" 'idle)
    (romacs-agent-service-start socket)
    (let ((raw (romacs-agent-service-tests--raw socket)))
      (process-send-string raw "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"agents/hello\",\"params\":{\"protocol\":\"romacs-agents\",\"version\":[1,0]}}\n")
      (process-send-string raw (format "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"agents/sessions.watch\",\"params\":{\"since\":1,\"generation\":\"%s\"}}\n"
                                       romacs-agent-service--generation))
      (process-send-string raw "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"agents/sessions.watch\",\"params\":{\"since\":1,\"generation\":\"another\"}}\n")
      (should (wait (= (length (process-get raw 'lines)) 3)))
      (pcase-let ((`(,_ ,same ,other) (process-get raw 'lines)))
        (should (eq (gethash "reset" (gethash "result" same)) :false))
        (should (equal (gethash "rows" (gethash "result" same)) []))
        (should (eq (gethash "reset" (gethash "result" other)) t))
        (should (= (length (gethash "rows" (gethash "result" other))) 1)))
      (delete-process raw))))

(ert-deftest romacs-agent-service-remakes-a-parent-with-its-child ()
  ;; A worker's event remakes its parent's row too: its key follows its
  ;; workers'.
  (romacs-agent-service-tests--with
    (let ((lead (mk "lead" 'idle))
          (kid (mk "kid" 'idle :options '(:parent "lead"))))
      (romacs-agent-service-start socket)
      (setf (romacs-agent-state kid) 'running)
      (romacs-agent--summary-stale "kid")
      (romacs-agent-ui--summarize-children lead)
      (let ((romacs-agent-service--dirty '("kid"))
            (rows (romacs-agent-service--list-rows romacs-agent-service--list)))
        (romacs-agent-service--refresh)
        (should (equal (gethash "key" (gethash "kid" rows)) "working"))
        (should (equal (gethash "key" (gethash "lead" rows)) "waiting"))))))

(ert-deftest romacs-agent-service-looks-up-a-batch-before-its-keys ()
  ;; An unloaded parent and its finished child found in one poll, the
  ;; child first: the child's key reads its parent known, as the board's.
  (romacs-agent-service-tests--with
    (romacs-agent-service-start socket)
    (let ((stored (list (cons "p" (romacs-agent-service-tests--row "p"))
                        (cons "c" (romacs-agent-service-tests--row "c" "p" 4)))))
      (cl-letf (((symbol-function 'romacs-agent-index-one) (lambda (id) (cdr (assoc id stored)))))
        (let ((romacs-agent-service--dirty '("c" "p"))
              (rows (romacs-agent-service--list-rows romacs-agent-service--list)))
          (romacs-agent-service--refresh)
          (should (equal (gethash "key" (gethash "c" rows)) "completed")))))))

(ert-deftest romacs-agent-service-leaves-the-board-its-own-view ()
  ;; The service's whole pass reads the sessions' summaries, as the board
  ;; does: an unloaded parent's finished child reads completed, as on the
  ;; board.
  (romacs-agent-service-tests--with
    (let ((stored (list (romacs-agent-service-tests--row "p") (romacs-agent-service-tests--row "c" "p" 4))))
      (cl-letf (((symbol-function 'romacs-agent-index-unloaded) (lambda (&rest _) stored))
                ((symbol-function 'romacs-agent-index-one) (lambda (id) (assoc id stored))))
        (romacs-agent-service-start socket)
        (romacs-agent-service--refresh t))
      (should (equal (gethash "key" (gethash "c" (romacs-agent-service--list-rows romacs-agent-service--list)))
                     "completed")))))

(ert-deftest romacs-agent-service-remakes-a-child-when-its-parent-comes ()
  ;; A finished child's key reads its parent known: a parent come since
  ;; the child's row was made remakes the child's key, completed.
  (romacs-agent-service-tests--with
    (mk "c-late" 'idle :done-seq 4 :options '(:parent "p-late"))
    (let ((stored nil))
      (cl-letf (((symbol-function 'romacs-agent-index-unloaded) (lambda (&rest _) stored))
                ((symbol-function 'romacs-agent-index-one) (lambda (id) (assoc id stored))))
        (romacs-agent-service-start socket)
        (romacs-agent-service--refresh t)
        (should (equal (gethash "key" (gethash "c-late" (romacs-agent-service--list-rows romacs-agent-service--list)))
                       "idle"))
        (push (romacs-agent-service-tests--row "p-late") stored)
        (let ((romacs-agent-service--dirty '("p-late"))
              (rows (romacs-agent-service--list-rows romacs-agent-service--list)))
          (romacs-agent-service--refresh)
          (should (equal (gethash "key" (gethash "c-late" rows)) "completed")))))))

(ert-deftest romacs-agent-service-a-child-first-in-a-batch-reads-its-parent-come ()
  ;; The child looked up before its parent in one batch: its key reads the
  ;; parent known all the same.
  (romacs-agent-service-tests--with
    (mk "c-first" 'idle :done-seq 4 :options '(:parent "p-first"))
    (let ((stored nil))
      (cl-letf (((symbol-function 'romacs-agent-index-unloaded) (lambda (&rest _) stored))
                ((symbol-function 'romacs-agent-index-one) (lambda (id) (assoc id stored))))
        (romacs-agent-service-start socket)
        (romacs-agent-service--refresh t)
        (should (equal (gethash "key" (gethash "c-first" (romacs-agent-service--list-rows romacs-agent-service--list)))
                       "idle"))
        (push (romacs-agent-service-tests--row "p-first") stored)
        (let ((romacs-agent-service--dirty '("c-first" "p-first"))
              (rows (romacs-agent-service--list-rows romacs-agent-service--list)))
          (romacs-agent-service--refresh)
          (should (equal (gethash "key" (gethash "c-first" rows)) "completed")))))))

(ert-deftest romacs-agent-service-remakes-a-child-when-its-parent-goes-unsaid ()
  ;; A parent gone with no event: the next whole pass says so, and its
  ;; finished child's key no longer reads it known.
  (romacs-agent-service-tests--with
    (mk "p-gone" 'idle)
    (mk "c-gone" 'idle :done-seq 4 :options '(:parent "p-gone"))
    (romacs-agent-service-start socket)
    (romacs-agent-service--refresh t)
    (should (equal (gethash "key" (gethash "c-gone" (romacs-agent-service--list-rows romacs-agent-service--list)))
                   "completed"))
    (remhash "p-gone" romacs-agent--sessions)
    (romacs-agent-service--refresh t)
    (should-not (gethash "p-gone" (romacs-agent-service--list-rows romacs-agent-service--list)))
    (should (equal (gethash "key" (gethash "c-gone" (romacs-agent-service--list-rows romacs-agent-service--list)))
                   "idle"))))

(ert-deftest romacs-agent-service-unwatched-start-makes-no-rows ()
  (romacs-agent-service-tests--with
    (mk "quiet" 'idle)
    (romacs-agent-service-start socket)
    (should (= 0 (hash-table-count
                  (romacs-agent-service--list-rows romacs-agent-service--list))))))

(ert-deftest romacs-agent-service-unwatched-poll-schedules-no-pass ()
  (romacs-agent-service-tests--with
    (romacs-agent-service-start socket)
    (dotimes (_ 2)
      (setq romacs-agent-service--whole-at (- (float-time) 61))
      (romacs-agent-service--poll)
      (should-not romacs-agent-service--idle-timer))))

(ert-deftest romacs-agent-service-unwatched-event-schedules-no-pass ()
  (romacs-agent-service-tests--with
    (let ((session (mk "quiet" 'idle)))
      (romacs-agent-service-start socket)
      (romacs-agent-service--event session nil)
      (should-not romacs-agent-service--dirty)
      (should-not romacs-agent-service--refresh-timer))))

(ert-deftest romacs-agent-service-open-catches-up-after-last-watch ()
  (romacs-agent-service-tests--with
    (let* ((parent (mk "parent" 'idle :dir root))
           (watcher (romacs-agent-rpc-make nil (romacs-agent-service--peer-make)))
           (reader (romacs-agent-rpc-make nil (romacs-agent-service--peer-make))))
      (romacs-agent-service-start socket)
      (setq romacs-agent-service--peers (list watcher))
      (romacs-agent-service--watch watcher (romacs-agent-rpc-object))
      (setq romacs-agent-service--peers (list reader))
      (setf (romacs-agent-title parent) "new")
      (romacs-agent--changed parent)
      (mk "child" 'idle :options '(:parent "parent"))
      (let ((row (gethash "row" (romacs-agent-service--open reader (romacs-agent-rpc-object "id" "parent")))))
        (should (equal (gethash "title" row) "new"))
        (should (= (gethash "children" row) 1))))))

(ert-deftest romacs-agent-service-open-alone-gets-rows-until-close ()
  (romacs-agent-service-tests--with
    (let ((session (mk "session" 'idle :dir root)) sent)
      (romacs-agent-service-start socket)
      (let* ((raw (romacs-agent-service-tests--raw socket))
             (reader (car (should (wait romacs-agent-service--peers))))
             (params (romacs-agent-rpc-object "id" "session")))
        (cl-letf (((symbol-function 'romacs-agent-rpc-send)
                   (lambda (_rpc message &rest _) (push message sent))))
          (romacs-agent-service--open reader params)
          (setf (romacs-agent-title session) "changed")
          (romacs-agent--changed session)
          (should (wait (cl-find "agents/session.changed" sent
                                 :key (lambda (message) (gethash "method" message)) :test #'equal)))
          (romacs-agent-service--close reader params)
          (romacs-agent--changed session)
          (should-not romacs-agent-service--refresh-timer)
          (romacs-agent-service--open reader params)
          (delete-process raw)
          (should (wait (null romacs-agent-service--peers)))
          (romacs-agent--changed session)
          (should-not romacs-agent-service--refresh-timer))))))

(defmacro romacs-agent-service-tests--with-lock-store (&rest body)
  "Run BODY with a private database and service socket."
  (declare (indent 0))
  `(let* ((root (romacs-test-socket-directory "rsv-lock"))
          (socket (expand-file-name "s.sock" root))
          (process-environment (cons (concat "XDG_STATE_HOME=" root) process-environment))
          (romacs-agent--sessions (make-hash-table :test #'equal))
          (romacs-agent-store--db nil)
)
     (unwind-protect
         (progn ,@body)
       (setq romacs-agent-service--peers nil)
       (romacs-agent-service-stop)
       (when (cdr romacs-agent-store--db) (sqlite-close (cdr romacs-agent-store--db)))
       (delete-directory root t))))

(defun romacs-agent-service-tests--lock (file)
  "Start a separate SQLite process with an exclusive lock on FILE."
  (unless (executable-find "python3") (ert-skip "SQLite lock helper needs Python"))
  (let* ((program (concat "import sqlite3, sys\n"
                          "db = sqlite3.connect(sys.argv[1], timeout=0)\n"
                          "db.execute('PRAGMA locking_mode=EXCLUSIVE')\n"
                          "db.execute('BEGIN EXCLUSIVE')\n"
                          "print('locked', flush=True)\n"
                          "sys.stdin.readline()\n"
                          "db.close()\n"
                          "print('released', flush=True)\n"))
         (buffer (generate-new-buffer " *rsv-lock*"))
         (process (make-process :name "rsv-lock" :buffer buffer :noquery t
                                :connection-type 'pipe :sentinel #'ignore
                                :command (list "python3" "-B" "-c" program file))))
    (while (and (process-live-p process) (with-current-buffer buffer (= (buffer-size) 0)))
      (accept-process-output process 0.1))
    (unless (with-current-buffer buffer (equal (buffer-string) "locked\n"))
      (delete-process process)
      (kill-buffer buffer)
      (ert-fail "Could not acquire private SQLite lock"))
    process))

(defun romacs-agent-service-tests--unlock (process)
  "Release the SQLite lock held by PROCESS."
  (let ((buffer (process-buffer process)))
    (process-send-string process "release\n")
    (while (and (process-live-p process)
                (with-current-buffer buffer (not (string-search "released" (buffer-string)))))
      (accept-process-output process 0.1))
    (delete-process process)
    (kill-buffer buffer)))

(defun romacs-agent-service-tests--put-lock-row ()
  "Create a private store with one idle session."
  (make-directory (romacs-agent--state-root) t)
  (let ((db (romacs-agent-store--open)))
    (should (equal (sqlite-select db "pragma journal_mode=DELETE") '(("delete"))))
    (sqlite-execute db "insert into sessions (id,dir,harness,state) values ('kept','/kept','claude','idle')")))

(defun romacs-agent-service-tests--lock-peer ()
  "Return an RPC ready for a watch request."
  (romacs-agent-rpc-make nil (romacs-agent-service--peer-make :hello t)))

(defun romacs-agent-service-tests--write-manifest (id &optional parent)
  "Write minimal ring manifest, host, and status for session ID under state root."
  (let* ((dir (expand-file-name id (romacs-agent--state-root)))
         (obj (romacs-mcp--object "id" id "harness" "claude" "seenSeq" 1))
         (host (romacs-mcp--object "ring" t "hostRun" "test-run"))
         (status (romacs-mcp--object "state" "idle" "harness" "claude" "hostRun" "test-run" "seq" 1 "doneSeq" 1)))
    (when parent
      (puthash "options" (romacs-mcp--object "parent" parent) obj))
    (make-directory dir t)
    (romacs-agent--write-json (expand-file-name "manifest.json" dir) obj)
    (romacs-agent--write-json (expand-file-name "host.json" dir) host)
    (romacs-agent--write-json (expand-file-name "status.json" dir) status)))

(ert-deftest romacs-agent-service-lock-first-watch ()
  ;; An error reading rows on first watch refuses the watch without marking
  ;; the peer watching; once readable, the next watch succeeds.  A locked
  ;; SQLite store does not block reading rows from disk.
  (romacs-agent-service-tests--with-lock-store
    (romacs-agent-service-tests--write-manifest "kept")
    (romacs-agent-service-start socket)
    (let ((peer (romacs-agent-service-tests--lock-peer)))
      (setq romacs-agent-service--peers (list peer))
      (cl-letf (((symbol-function 'romacs-agent-index-unloaded)
                 (lambda (&rest _) (error "Transient disk read error"))))
        (let ((reply (romacs-agent-service--answer peer 1 "agents/sessions.watch"
                                                   (romacs-agent-rpc-object))))
          (should (gethash "error" reply))
          (should-not (gethash "result" reply))
          (should-not (romacs-agent-service--peer-watching (romacs-agent-rpc-data peer)))
          (should (= 0 romacs-agent-service--whole-at))))
      (let ((next (romacs-agent-service-tests--lock-peer)))
        (setq romacs-agent-service--peers (list next))
        (should (= 1 (length (gethash "rows" (romacs-agent-service--watch next (romacs-agent-rpc-object))))))))))

(ert-deftest romacs-agent-service-lock-minute-retries-at-next-poll ()
  (romacs-agent-service-tests--with-lock-store
    (romacs-agent-service-tests--write-manifest "kept")
    (romacs-agent-service-start socket)
    (let ((peer (romacs-agent-service-tests--lock-peer))
          (romacs-agent-rows-since nil))
      (setq romacs-agent-service--peers (list peer))
      (romacs-agent-service--watch peer (romacs-agent-rpc-object))
      (let* ((list romacs-agent-service--list)
             (revision (romacs-agent-service--list-revision list))
             (due (- (float-time) 61)))
        (setq romacs-agent-service--whole-at due
              romacs-agent-service--dirty '("kept"))
        (cl-letf (((symbol-function 'romacs-agent-index-unloaded)
                   (lambda (&rest _) (error "Transient disk read error"))))
          (should-error (romacs-agent-service--refresh t))
          (should (= revision (romacs-agent-service--list-revision list)))
          (should (equal romacs-agent-service--dirty '("kept")))
          (should (= due romacs-agent-service--whole-at)))
        (romacs-agent-service--poll)
        (should (timerp romacs-agent-service--idle-timer))
        (romacs-agent-service--refresh t)
        (should (> romacs-agent-service--whole-at due))
        (should-not romacs-agent-service--dirty)))))

(ert-deftest romacs-agent-service-lock-empty-and-absent-stores ()
  (dolist (empty '(t nil))
    (romacs-agent-service-tests--with-lock-store
      (when empty
        (make-directory (romacs-agent--state-root) t)
        (romacs-agent-test--store-write #'ignore))
      (romacs-agent-service-start socket)
      (let ((rows (romacs-agent-service--watch (romacs-agent-service-tests--lock-peer)
                                              (romacs-agent-rpc-object))))
        (should (equal (gethash "rows" rows) []))))))

(ert-deftest romacs-agent-service-idle-checks-membership-and-stale-summaries ()
  (romacs-agent-service-tests--with-lock-store
    (romacs-agent-service-tests--write-manifest "kept")
    (romacs-agent-service-tests--write-manifest "child" "kept")
    (romacs-agent-service-start socket)
    (let ((peer (romacs-agent-service-tests--lock-peer))
          (romacs-agent-ui--unloaded-waiting (make-hash-table :test #'equal)))
      (setq romacs-agent-service--peers (list peer))
      (romacs-agent-service--watch peer (romacs-agent-rpc-object))
      (cl-letf (((symbol-function 'romacs-agent-index-unloaded)
                 (lambda (&rest _) (ert-fail "Idle pass must read ids only")))
                ((symbol-function 'romacs-agent-rpc-send) #'ignore))
        (romacs-agent-service--reconcile-ids)
        (should-not romacs-agent-service--dirty)
        (delete-directory (expand-file-name "kept" (romacs-agent--state-root)) t)
        (romacs-agent-service-tests--write-manifest "new")
        (romacs-agent-ui--put-unloaded-waiting "child" t)
        (romacs-agent-service--reconcile-ids)
        (should (equal (sort (copy-sequence romacs-agent-service--dirty) #'string<)
                       '("child" "kept" "new")))
        (romacs-agent-service--refresh)
        (let ((rows (romacs-agent-service--list-rows romacs-agent-service--list)))
          (should-not (gethash "kept" rows))
          (should (gethash "new" rows))
          (should (equal (gethash "key" (gethash "child" rows)) "waiting")))))))



(ert-deftest romacs-agent-service-projects-list-refreshes-without-a-watcher ()
  (romacs-agent-service-tests--with
    (romacs-agent-service-start socket)
    (mk "new" 'idle :cwd root)
    (should (= 1 (length (gethash "projects" (romacs-agent-service--projects-list nil nil)))))
    (should-not romacs-agent-service--peers)))

(ert-deftest romacs-agent-service-projects-fold-worktrees ()
  "A directory in a repository is its top's project, in a linked worktree
its main checkout's; a directory gone is none; a plain or remote one is
itself."
  (let* ((root (make-temp-file "romacs-projects" t))
         (main (expand-file-name "main" root))
         (tree (expand-file-name "trees/wt" root))
         (admin (expand-file-name ".git/worktrees/wt" main)))
    (unwind-protect
        (progn
          (make-directory admin t)
          (make-directory (expand-file-name "sub" tree) t)
          (make-directory (expand-file-name "lisp" main))
          (make-directory (expand-file-name "plain" root))
          (write-region "../..\n" nil (expand-file-name "commondir" admin))
          (write-region (format "gitdir: %s\n" admin) nil (expand-file-name ".git" tree))
          (should (equal (romacs-agent-service--project-of tree) main))
          (should (equal (romacs-agent-service--project-of (concat tree "/sub/")) main))
          (should (equal (romacs-agent-service--project-of (concat main "/")) main))
          (should (equal (romacs-agent-service--project-of (expand-file-name "lisp" main)) main))
          (should (equal (romacs-agent-service--project-of (expand-file-name "plain" root))
                         (expand-file-name "plain" root)))
          (should-not (romacs-agent-service--project-of (expand-file-name "gone" root)))
          (should (equal (romacs-agent-service--project-of "/ssh:far:/srv/x") "/ssh:far:/srv/x")))
      (delete-directory root t))))

(ert-deftest romacs-agent-service-runs-its-whole-pass-when-idle ()
  (romacs-agent-service-tests--with
    (romacs-agent-service-start socket)
    (let ((rpc (romacs-agent-rpc-make nil (romacs-agent-service--peer-make))))
      (romacs-agent-service--watch rpc (romacs-agent-rpc-object))
      (push rpc romacs-agent-service--peers))
    (setq romacs-agent-service--whole-at 0 romacs-agent-service--dirty nil)
    (when (timerp romacs-agent-service--refresh-timer) (cancel-timer romacs-agent-service--refresh-timer))
    (setq romacs-agent-service--refresh-timer nil)
    (romacs-agent-service--poll)
    ;; Due: once the editor is idle, never while the user types.
    (should (timerp romacs-agent-service--idle-timer))
    (should-not romacs-agent-service--refresh-timer)))

(ert-deftest romacs-agent-service-answers-a-long-request-in-bounds ()
  ;; A method name near a message's limit: answered, its error bounded.
  (romacs-agent-service-tests--with
    (romacs-agent-service-start socket)
    (let ((raw (romacs-agent-service-tests--raw socket)))
      (process-send-string raw "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"agents/hello\",\"params\":{\"protocol\":\"romacs-agents\",\"version\":[1,0]}}\n")
      (process-send-string raw (format "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"%s\",\"params\":{}}\n"
                                       (make-string (- (* 1024 1024) 100) ?m)))
      (should (wait (= (length (process-get raw 'lines)) 2)))
      (should (equal (gethash "code" (gethash "error" (cadr (process-get raw 'lines)))) -32601))
      (delete-process raw))))

(ert-deftest romacs-agent-service-starts-beside-agents-already-running ()
  ;; The agents' runtime directory made by others with the usual umask:
  ;; the service's socket is in a directory of its own.
  (let* ((root (romacs-test-socket-directory "rsv-run"))
         (process-environment (cons (concat "XDG_RUNTIME_DIR=" root) process-environment))
         (romacs-agent--sessions (make-hash-table :test #'equal)))
    (unwind-protect
        (cl-letf (((symbol-function 'romacs-agent-index-unloaded) #'ignore))
          (make-directory (romacs-agent--runtime-root) t)
          (set-file-modes (romacs-agent--runtime-root) #o755)
          (should (equal (romacs-agent-service-start) (romacs-agent-service-socket)))
          (should (file-exists-p (romacs-agent-service-socket))))
      (romacs-agent-service-stop)
      (delete-directory root t))))

(ert-deftest romacs-agent-service-long-bind-path-reports-its-byte-length ()
  (let* ((root (romacs-test-socket-directory "rsv"))
         (dir (expand-file-name (make-string 50 ?é) root))
         (socket (expand-file-name "s.sock" dir)))
    (unwind-protect
        (progn
          (make-directory dir)
          (dolist (address (list (list :family 'local :service socket) (list :local socket)))
            (let* ((err (should-error (apply #'make-network-process
                                            :name "rsv-long" :server t :noquery t address)))
                   (message (cadr err)))
              (should (eq (car err) 'error))
              (should (null (cddr err)))
              (should (string-prefix-p "Service name too long" message))
              (should (string-search socket message))
              (should (string-search (format "%d bytes" (string-bytes socket)) message)))))
      (delete-directory root t))))

(defun romacs-agent-service-tests--log (client)
  "What CLIENT hears of its sessions, oldest first, under its `log' property."
  (let ((log (list nil)))
    (add-hook 'romacs-agent-client-session-functions
              (lambda (c id notice)
                (when (and (eq c client) (not (equal notice '(opening))))
                  (setcar log (append (car log) (list (cons id notice)))))))
    log))

(ert-deftest romacs-agent-service-sends-a-session-s-record-units ()
  ;; Open: the row and the cursor live events follow from, the last
  ;; record kept; then each record unit past it, once whole, in revision
  ;; order.  A replay's copy of the session sends nothing, nor a unit at
  ;; or below the cursor (a supervisor's replay on attach).
  (romacs-agent-service-tests--with
    (let ((busy (mk "busy" 'running :seq 7)))
      (romacs-agent-service-start socket)
      (advice-add 'romacs-agent-service--last-seq :override (lambda (_) 7) '((name . rsv-kept)))
      (let* ((client (romacs-agent-client-connect socket)) (log (romacs-agent-service-tests--log client)))
        (should (wait (romacs-agent-client-revision client)))
        (romacs-agent-client-open client "busy")
        (should (wait (car log)))
        (pcase-let ((`("busy" opened ,reply) (car (car log))))
          (should (equal (gethash "seq" (gethash "cursor" reply)) 7))
          (should (equal (gethash "id" (gethash "row" reply)) "busy")))
        (run-hook-with-args 'romacs-agent-event-functions busy '(:type delta :seq 6 :message "r" :text "replayed" :last t))
        (run-hook-with-args 'romacs-agent-event-functions busy '(:type delta :seq 8 :message "m" :text "Hel"))
        (run-hook-with-args 'romacs-agent-event-functions (romacs-agent--scratch busy)
                            '(:type delta :seq 3 :message "m" :text "old" :last t))
        (run-hook-with-args 'romacs-agent-event-functions busy '(:type delta :seq 8 :message "m" :text "lo" :last t))
        (should (wait (cl-find 'event (car log) :key #'cadr)))
        (let* ((notices (seq-filter (lambda (entry) (eq (cadr entry) 'event)) (car log)))
               (params (nth 2 (car notices))))
          (should (= (length notices) 1))
          (should (equal (gethash "seq" params) 8))
          (should (equal (mapcar (lambda (event) (gethash "text" event)) (gethash "events" params)) '("Hel" "lo"))))
        (advice-remove 'romacs-agent-service--last-seq 'rsv-kept)))))

(ert-deftest romacs-agent-service-cuts-a-long-string ()
  ;; A tool's output over 64 KiB: its first 64 KiB, the event saying how
  ;; long it was.
  (let* ((sent (romacs-agent-service--bounded
                (list (list :type 'tool :seq 4 :id "t" :name "Bash" :state 'completed
                            :output (make-string 100000 ?o)))))
         (event (aref sent 0)))
    (should (= (string-bytes (gethash "output" event)) (* 64 1024)))
    (should (equal (gethash "/output" (gethash "truncated" event)) 100000))))

(ert-deftest romacs-agent-client-reopens-on-a-missed-revision ()
  ;; A notice past the next revision: something was missed, and the
  ;; session is opened again, the notice not applied.
  (romacs-agent-service-tests--with
    (mk "busy" 'running)
    (romacs-agent-service-start socket)
    (let* ((client (romacs-agent-client-connect socket)) (opened 0) (events 0))
      (add-hook 'romacs-agent-client-session-functions
                (lambda (_ _ notice) (pcase (car notice) ('opened (cl-incf opened)) ('event (cl-incf events)))))
      (should (wait (romacs-agent-client-revision client)))
      (romacs-agent-client-open client "busy")
      (should (wait (= opened 1)))
      (romacs-agent-client--session-notice client "agents/event"
                                           (romacs-agent-rpc-object "session" "busy" "revision" 3 "seq" 9 "events" []))
      (should (wait (= opened 2)))
      (should (= events 0)))))

(ert-deftest romacs-agent-client-applies-only-its-own-open ()
  ;; Open, close and open again before the first reply: the first reply
  ;; never takes the second open's place.
  (romacs-agent-service-tests--with
    (mk "busy" 'running)
    (romacs-agent-service-start socket)
    (let* ((client (romacs-agent-client-connect socket)) (opened 0))
      (add-hook 'romacs-agent-client-session-functions (lambda (_ _ notice) (when (eq (car notice) 'opened) (cl-incf opened))))
      (should (wait (romacs-agent-client-revision client)))
      (romacs-agent-client-open client "busy")
      (romacs-agent-client-close-session client "busy")
      (romacs-agent-client-open client "busy")
      (should (wait (= opened 1)))
      (accept-process-output nil 0.2)
      (should (= opened 1))
      (should (vectorp (gethash "busy" (romacs-agent-client-sessions client)))))))

(ert-deftest romacs-agent-service-tells-a-gap-it-never-sent ()
  ;; A session loaded past a subscription's cutoff with no events (a
  ;; worker's fold): told at once as a gap, its bounds the records never
  ;; sent live; then live units follow it.
  (romacs-agent-service-tests--with
    (let ((busy (mk "busy" 'running :seq 9)))
      (romacs-agent-service-start socket)
      (advice-add 'romacs-agent-service--last-seq :override (lambda (_) 7) '((name . rsv-kept)))
      (let* ((client (romacs-agent-client-connect socket)) (log (romacs-agent-service-tests--log client))
             (events (lambda () (mapcar (lambda (entry) (nth 2 entry))
                                        (seq-filter (lambda (entry) (eq (cadr entry) 'event)) (car log))))))
        (unwind-protect
            (progn
              (should (wait (romacs-agent-client-revision client)))
              (romacs-agent-client-open client "busy")
              (should (wait (car log)))
              (romacs-agent-service--loaded busy nil)
              (should (wait (funcall events)))
              (let ((gap (gethash "gap" (car (funcall events)))))
                (should (equal (list (gethash "after" gap) (gethash "upto" gap)) '(7 9)))
                (should (equal (gethash "events" (car (funcall events))) [])))
              (run-hook-with-args 'romacs-agent-event-functions busy '(:type delta :seq 10 :message "m" :text "x" :last t))
              (should (wait (= (length (funcall events)) 2)))
              (should-not (gethash "gap" (cadr (funcall events)))))
          (advice-remove 'romacs-agent-service--last-seq 'rsv-kept))))))

(ert-deftest romacs-agent-service-refuses-an-unknown-session ()
  (romacs-agent-service-tests--with
    (romacs-agent-service-start socket)
    (cl-letf (((symbol-function 'romacs-agent-index-session) #'ignore))
      (let ((client (romacs-agent-client-connect socket)) (answer nil))
        (should (wait (romacs-agent-client-revision client)))
        (romacs-agent-client-request client "agents/session.open" (romacs-agent-rpc-object "id" "nope")
                                     (lambda (_ error) (setq answer error)))
        (should (wait answer))
        (should (equal (gethash "code" answer) -32010))))))

(ert-deftest romacs-agent-service-tells-a-subscriber-its-row ()
  (romacs-agent-service-tests--with
    (let ((busy (mk "busy" 'running)))
      (romacs-agent-service-start socket)
      (let* ((client (romacs-agent-client-connect socket)) (log (romacs-agent-service-tests--log client)))
        (should (wait (romacs-agent-client-revision client)))
        (romacs-agent-client-open client "busy")
        (should (wait (car log)))
        (setf (romacs-agent-state busy) 'idle)
        ;; As the editor tells a change made beside its events.
        (romacs-agent--changed busy)
        (should (wait (cl-find 'changed (car log) :key #'cadr)))
        (should (equal (gethash "state" (gethash "row" (nth 2 (cl-find 'changed (car log) :key #'cadr)))) "idle"))))))

(ert-deftest romacs-agent-service-binds-a-relay-s-caller ()
  ;; On the relay's socket the first message says who called; hello then
  ;; answers that identity.  Anything else first closes the connection.
  (romacs-agent-service-tests--with
    (romacs-agent-service-start socket)
    (let* ((relay (expand-file-name "service-relay.sock" (file-name-directory socket)))
           (named (romacs-agent-service-tests--raw relay))
           (unnamed (romacs-agent-service-tests--raw relay)))
      (process-send-string named "{\"jsonrpc\":\"2.0\",\"method\":\"agents/transport\",\"params\":{\"via\":\"tailnet\",\"login\":\"me@example\",\"peer\":\"Me\"}}\n")
      (process-send-string named "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"agents/hello\",\"params\":{\"protocol\":\"romacs-agents\",\"version\":[1,0]}}\n")
      (should (wait (process-get named 'lines)))
      (should (equal (json-serialize (gethash "identity" (gethash "result" (car (process-get named 'lines)))))
                     "{\"via\":\"tailnet\",\"login\":\"me@example\",\"peer\":\"Me\"}"))
      (process-send-string unnamed "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"agents/hello\",\"params\":{\"protocol\":\"romacs-agents\",\"version\":[1,0]}}\n")
      (should (wait (not (process-live-p unnamed))))
      (should-not (process-get unnamed 'lines))
      (delete-process named))))

(ert-deftest romacs-agent-service-binds-an-ssh-caller ()
  ;; `romacs-relay stdio' says the caller came over ssh; a via the service
  ;; does not know closes the connection.
  (romacs-agent-service-tests--with
    (mk "listed" 'idle)
    (romacs-agent-service-start socket)
    (let* ((relay (expand-file-name "service-relay.sock" (file-name-directory socket)))
           (ssh (romacs-agent-service-tests--raw relay))
           (other (romacs-agent-service-tests--raw relay)))
      (process-send-string ssh "{\"jsonrpc\":\"2.0\",\"method\":\"agents/transport\",\"params\":{\"via\":\"ssh\",\"login\":\"me\",\"peer\":\"192.0.2.7 51234\"}}\n")
      (process-send-string ssh "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"agents/hello\",\"params\":{\"protocol\":\"romacs-agents\",\"version\":[1,0]}}\n")
      (should (wait (process-get ssh 'lines)))
      (should (equal (json-serialize (gethash "identity" (gethash "result" (car (process-get ssh 'lines)))))
                     "{\"via\":\"ssh\",\"login\":\"me\",\"peer\":\"192.0.2.7 51234\"}"))
      (process-send-string other "{\"jsonrpc\":\"2.0\",\"method\":\"agents/transport\",\"params\":{\"via\":\"local\",\"login\":\"me\"}}\n")
      (should (wait (not (process-live-p other))))
      (delete-process ssh))))

;;; History

(defun romacs-agent-service-tests--line (seq key value)
  (concat (json-serialize (romacs-mcp--object key value "seq" seq "t" (+ 1794600000.25 seq))) "\n"))

(defun romacs-agent-service-tests--turn (seq n)
  "A Claude turn from SEQ: its prompt, its reply streamed in two deltas,
the whole reply, its result."
  (let ((id (format "m%d" n)) (text (format "answer %d" n)))
    (concat (romacs-agent-service-tests--line
             seq "in" (romacs-mcp--object "message" (romacs-mcp--object "content" (format "question %d" n) "role" "user")
                                          "romacsRequest" n "type" "user"))
            (romacs-agent-service-tests--line
             (+ seq 1) "out" (romacs-mcp--object "type" "stream_event" "parent_tool_use_id" :null "api_message_id" id
                                                 "event" (romacs-mcp--object "type" "message_start"
                                                                             "message" (romacs-mcp--object "id" id))))
            (romacs-agent-service-tests--line
             (+ seq 2) "out" (romacs-mcp--object "type" "stream_event" "parent_tool_use_id" :null "api_message_id" id
                                                 "event" (romacs-mcp--object "type" "content_block_delta" "index" 0
                                                                             "delta" (romacs-mcp--object "type" "text_delta" "text" "answer "))))
            (romacs-agent-service-tests--line
             (+ seq 3) "out" (romacs-mcp--object "type" "stream_event" "parent_tool_use_id" :null "api_message_id" id
                                                 "event" (romacs-mcp--object "type" "content_block_delta" "index" 0
                                                                             "delta" (romacs-mcp--object "type" "text_delta" "text" (number-to-string n)))))
            (romacs-agent-service-tests--line
             (+ seq 4) "out" (romacs-mcp--object "type" "assistant" "parent_tool_use_id" :null
                                                 "message" (romacs-mcp--object "id" id "content"
                                                                               (vector (romacs-mcp--object "type" "text" "text" text)))))
            (romacs-agent-service-tests--line (+ seq 5) "out" (romacs-mcp--object "type" "result" "result" text)))))

(defmacro romacs-agent-service-tests--with-stored (&rest body)
  "BODY with `session', a Claude session of three turns kept in SQLite, in
a state root of its own, and a service of its own on `socket'."
  (declare (indent 0))
  `(let* ((root (romacs-test-socket-directory "rsv-store"))
          (socket (expand-file-name "s.sock" root))
          (process-environment (append (list (concat "XDG_STATE_HOME=" root "/state")
                                             (concat "XDG_RUNTIME_DIR=" root "/run"))
                                       process-environment))
          (romacs-agent--sessions (make-hash-table :test #'equal))
          (romacs-agent--launched (make-hash-table :test #'equal))
          (romacs-agent--held-notes (make-hash-table :test #'equal))
          (romacs-agent-store--db nil)
          (romacs-agent-event-functions nil)
          (id "e7e70000-2222-4333-8444-555566667778")
          (dir (expand-file-name id (romacs-agent--state-root))))
     (unwind-protect
         (progn
           (make-directory dir t)
           (romacs-agent--write-json (expand-file-name "manifest.json" dir)
                                     (romacs-mcp--object "id" id "harness" "claude" "provider" "claude" "cwd" root
                                                         "title" "stored" "titleAuto" :false "argv" []
                                                         "options" (romacs-mcp--object)))
           (let ((coding-system-for-write 'utf-8-unix))
             (write-region (concat (romacs-agent-service-tests--line 1 "note" (romacs-mcp--object "type" "run"))
                                   (romacs-agent-service-tests--turn 2 1) (romacs-agent-service-tests--turn 8 2)
                                   (romacs-agent-service-tests--turn 14 3))
                           nil (expand-file-name "journal.jsonl" dir) nil 'silent))
           (romacs-agent--load dir)
           (let ((session (romacs-agent-get id)))
             (romacs-agent-test-import session)
             (cl-macrolet ((wait (form) `(let ((deadline (+ (float-time) 5)))
                                            (while (and (not ,form) (< (float-time) deadline))
                                              (accept-process-output nil 0.02))
                                            ,form)))
               ,@body)))
       (romacs-agent-service-stop)
       (when (cdr romacs-agent-store--db) (ignore-errors (sqlite-close (cdr romacs-agent-store--db))))
       (delete-directory root t))))

(defun romacs-agent-service-tests--live (session)
  "SESSION's records as live delivery sends them: each unit (SEQ . JSON)."
  (let ((units nil) (unit nil))
    (dolist (event (romacs-agent-events session))
      (push event unit)
      (when (plist-get event :last)
        (let ((sent (romacs-agent-service--bounded (nreverse unit))))
          (unless (equal sent []) (push (cons (plist-get event :seq) (json-serialize sent)) units)))
        (setq unit nil)))
    (nreverse units)))

(defun romacs-agent-service-tests--connect (socket &optional name)
  "The source of the service on SOCKET, named NAME (else its file name),
connected the way a machine is, and the one the board shows."
  (let* ((name (or name socket))
         (romacs-agent-machines nil)
         (romacs-agent-remote-hosts (list (cons name socket)))
         (source (romacs-agent-remote-source name)))
    (setq romacs-agent-remote--source source romacs-agent-board-source source)
    source))

(defun romacs-agent-service-tests--history (client id params)
  "Session ID's history through CLIENT, each unit (SEQ . JSON), and its reset."
  (let ((answer nil))
    (romacs-agent-client-history client id params (lambda (result) (setq answer result)))
    (let ((deadline (+ (float-time) 5)))
      (while (and (not answer) (< (float-time) deadline)) (accept-process-output nil 0.02)))
    (cons (mapcar (lambda (unit) (cons (gethash "seq" unit) (json-serialize (gethash "events" unit)))) (car answer))
          (nth 2 answer))))

(ert-deftest romacs-agent-service-history-is-what-live-sent ()
  ;; A session's history is its records' units as live delivery sent
  ;; them; from a place mid-message, folded from its turn's start, its
  ;; text never comes twice; too far behind, a reset.
  (romacs-agent-service-tests--with-stored
    (romacs-agent-service-start socket)
    (let ((client (romacs-agent-client-connect socket)) (live (romacs-agent-service-tests--live session)))
      (should (wait (romacs-agent-client-revision client)))
      (should (> (length live) 9))
      (should (equal (car (romacs-agent-service-tests--history
                           client id (romacs-agent-rpc-object "upto" 19 "turns" 10)))
                     live))
      ;; The last turn alone.
      (should (equal (car (romacs-agent-service-tests--history client id (romacs-agent-rpc-object "upto" 19 "turns" 1)))
                     (seq-filter (lambda (unit) (>= (car unit) 14)) live)))
      ;; After seq 10, the first delta of turn 2: its second delta, then the
      ;; whole message raising no text, as live.
      (let ((after (car (romacs-agent-service-tests--history client id (romacs-agent-rpc-object "upto" 19 "after" 10)))))
        (should (equal after (seq-filter (lambda (unit) (> (car unit) 10)) live)))
        (should-not (string-search "answer 2" (cdr (assoc 12 after)))))
      (let ((romacs-agent-service--catch-up 5))
        (should (cdr (romacs-agent-service-tests--history client id (romacs-agent-rpc-object "upto" 19 "after" 2)))))
      ;; Where a chat begins, an end given or not: a running session's
      ;; history read up to a seq before its end starts as its chat does.
      (should (equal (romacs-agent-tail-start session 1 100) 14))
      (should (equal (romacs-agent-tail-start session 1 100 20) 14))
      (should (equal (romacs-agent-tail-start session 1 100 14) 8))
      ;; A read from the end begins where a chat of its turns does
      ;; (`romacs-agent-tail-start'): a turn within RECORDS of the end from
      ;; its start (14, six records before 20), one longer from within it,
      ;; its first records left out; a catch-up folds from its turn's start
      ;; whatever RECORDS.
      (should (equal (romacs-agent-service-tests--history client id (romacs-agent-rpc-object "upto" 19 "turns" 1 "records" 6))
                     (cons (seq-filter (lambda (unit) (>= (car unit) 14)) live) nil)))
      (should (equal (romacs-agent-service-tests--history client id (romacs-agent-rpc-object "upto" 19 "turns" 3 "records" 6))
                     (cons (seq-filter (lambda (unit) (>= (car unit) 14)) live) nil)))
      (should (equal (romacs-agent-service-tests--history client id (romacs-agent-rpc-object "upto" 19 "turns" 1 "records" 3))
                     (cons (seq-filter (lambda (unit) (>= (car unit) 17)) live) nil)))
      (should (equal (car (romacs-agent-service-tests--history client id (romacs-agent-rpc-object "upto" 19 "after" 17)))
                     (seq-filter (lambda (unit) (> (car unit) 17)) live))))))

;; An old chat resumed: its turns past SQLite's records are its journal's,
;; and its history and open serve them, its cursor no further than read.
(ert-deftest romacs-agent-service-history-reads-on-past-sqlite ()
  (romacs-agent-service-tests--with-stored
    (write-region (romacs-agent-service-tests--turn 20 4) nil (expand-file-name "journal.jsonl" dir) nil 'silent)
    (romacs-agent-service-start socket)
    (let ((client (romacs-agent-client-connect socket)) (live (romacs-agent-service-tests--live session)))
      (should (wait (romacs-agent-client-revision client)))
      (let ((answer nil))
        (romacs-agent-client-history client id (romacs-agent-rpc-object "upto" 25 "after" 19)
                                     (lambda (result) (setq answer result)))
        (should (wait answer))
        (should (car answer))
        (should (equal (gethash "seq" (car (last (car answer)))) 25))
        (should (= (romacs-agent-service--last-seq session) 25))
        (should (equal (mapcar (lambda (unit) (cons (gethash "seq" unit) (json-serialize (gethash "events" unit)))) (car answer))
                       (seq-filter (lambda (unit) (> (car unit) 19)) live)))
        (should (= (gethash "seq" (nth 1 answer)) 25)))
      ;; Asked past what there is: its cursor says how far it read.
      (let ((answer nil))
        (romacs-agent-client-history client id (romacs-agent-rpc-object "upto" 40 "after" 22)
                                     (lambda (result) (setq answer result)))
        (should (wait answer))
        (should (= (gethash "seq" (nth 1 answer)) 25)))
      ;; Read from the end: the turn past SQLite's comes.
      (let ((units (car (romacs-agent-service-tests--history client id (romacs-agent-rpc-object "upto" 25 "turns" 1)))))
        (should (equal (last units 2) (last live 2)))))))

;; An old chat resumed for three turns: a read of its last turns from
;; the end begins in its journal past SQLite's, and the read before it
;; goes on into SQLite.
(ert-deftest romacs-agent-service-history-from-the-end-past-sqlite ()
  (romacs-agent-service-tests--with-stored
    (write-region (concat (romacs-agent-service-tests--turn 20 4) (romacs-agent-service-tests--turn 26 5)
                          (romacs-agent-service-tests--turn 32 6))
                  nil (expand-file-name "journal.jsonl" dir) nil 'silent)
    (romacs-agent-service-start socket)
    (let ((client (romacs-agent-client-connect socket))
          (live (mapcar #'car (romacs-agent-service-tests--live session))))
      (should (wait (romacs-agent-client-revision client)))
      (cl-flet ((read (upto)
                  (let ((answer nil))
                    (romacs-agent-client-history client id (romacs-agent-rpc-object "upto" upto "turns" 2)
                                                 (lambda (result) (setq answer result)))
                    (should (wait answer))
                    (cons (nth 3 answer) (mapcar (lambda (unit) (gethash "seq" unit)) (car answer)))))
                (live (from end) (seq-filter (lambda (seq) (and (>= seq from) (< seq end))) live)))
        (should (equal (read 37) (cons 26 (live 26 38))))
        ;; The journal's first turn is never a cut: SQLite's last comes too.
        (should (equal (read 25) (cons 14 (live 14 26))))))))

(ert-deftest romacs-agent-service-a-remote-chat-draws-as-the-local-one ()
  ;; A chat of the session drawn through the service (another machine's,
  ;; here this one's) is the chat this editor draws of it: its history,
  ;; then a unit that comes live.
  (require 'romacs-agent-remote)
  (romacs-agent-service-tests--with-stored
    (romacs-agent-service-start socket)
    (add-hook 'romacs-agent-event-functions #'romacs-agent-log--on-event)
    (let* ((romacs-agent-remote--source nil)
           (source (romacs-agent-service-tests--connect socket))
           (local (romacs-agent-log-chat session))
           (remote nil)
           (text (lambda (buffer) (with-current-buffer buffer (buffer-substring-no-properties (point-min) (point-max))))))
      (unwind-protect
          (progn
            (should (wait (romacs-agent-client-revision (romacs-agent-remote-client source))))
            (setq remote (romacs-agent-remote-chat id))
            (should-not (eq remote local))
            (should (wait (string-search "answer 3" (funcall text remote))))
            (should (equal (funcall text remote) (funcall text local)))
            (run-hook-with-args 'romacs-agent-event-functions session
                                (list :type 'status :text "live now" :seq 20 :last t :time (float-time)))
            (should (wait (string-search "live now" (funcall text remote))))
            (should (equal (funcall text remote) (funcall text local)))
            ;; Its board too: the rows, their keys the service's.
            (require 'romacs-agent-board)
            (cl-flet ((board (source)
                        (let ((romacs-agent-board-source source) (buffer (romacs-agent-board--buffer)))
                          (romacs-agent-board--render buffer 100)
                          (funcall text buffer))))
              (should (string-search "stored" (board source)))
              (should (equal (board source) (board romacs-agent-log-local)))
              ;; Running a tool: what it runs and how long, as drawn here.
              (setf (romacs-agent-state session) 'running (romacs-agent-activity session) "Grep"
                    (romacs-agent-turn-start session) (- (float-time) 75))
              ;; Raised, as the editor tells its views of an event.
              (romacs-agent--raise session (list :type 'status :text "working" :seq 21 :last t :time (float-time)))
              (should (wait (equal (gethash "activity" (gethash id (romacs-agent-client-rows (romacs-agent-remote-client source))))
                                   "Grep")))
              (should (string-search "Grep" (board source)))
              (should (equal (board source) (board romacs-agent-log-local)))
              ;; Shown, not acted on: no command of this editor's reaches it,
              ;; nor once the board's source is this editor's again, until
              ;; the board is drawn of its sessions.
              (let ((romacs-agent-board-source source))
                (with-current-buffer (romacs-agent-board--buffer)
                  (romacs-agent-board--render (current-buffer) 100)
                  (goto-char (point-min))
                  (romacs-list-next 1)
                  (should-error (romacs-agent-board-settle) :type 'user-error)
                  (should-error (romacs-agent-board-settle-finished) :type 'user-error)))
              (with-current-buffer (romacs-agent-board--buffer)
                (should-error (romacs-agent-board-settle-finished) :type 'user-error))
              ;; The rows it serves are its own board's, whatever its board shows.
              (let ((romacs-agent-board-source source)
                    (rows (romacs-agent-service--list-rows romacs-agent-service--list)))
                (romacs-agent-service--refresh t)
                (should (equal (gethash "key" (gethash id rows))
                               (let ((romacs-agent-board-source romacs-agent-log-local))
                                 (romacs-agent-service--refresh t)
                                 (gethash "key" (gethash id rows))))))))
        (romacs-agent-remote-disconnect)
        (kill-buffer local)
        (when remote (kill-buffer remote))))))

(ert-deftest romacs-agent-service-a-remote-chat-reads-all-it-is-told ()
  ;; A remote chat is drawn whole when its history comes in replies cut
  ;; short; its earlier turns are read as the local chat's are; killed,
  ;; it follows the session no longer.
  (require 'romacs-agent-remote)
  (romacs-agent-service-tests--with-stored
    (romacs-agent-service-start socket)
    (let* ((romacs-agent-remote--source nil) (romacs-agent-log-turns 1)
           (source (romacs-agent-service-tests--connect socket))
           (client (romacs-agent-remote-client source))
           (local (romacs-agent-log-chat session))
           (remote nil)
           (text (lambda (buffer) (with-current-buffer buffer (buffer-substring-no-properties (point-min) (point-max))))))
      (unwind-protect
          (progn
            (should (wait (romacs-agent-client-revision client)))
            ;; Read a unit a reply, on in ranges the service reads whole.
            (let ((romacs-agent-service--history-bytes 1) (romacs-agent-service--catch-up 2)
                  (romacs-agent-client--catch-up 2))
              (setq remote (romacs-agent-remote-chat id))
              (should (wait (string-search "answer 3" (funcall text remote))))
              ;; Opened again while it reads: drawn once, afresh.
              (romacs-agent-client-open client id)
              (romacs-agent-client-open client id)
              (should (wait (let ((follow (gethash id (romacs-agent-client-follows client))))
                              (and follow (not (romacs-agent-client--follow-pulling follow)))))))
            (should (string-search "earlier turns" (funcall text remote)))
            (should (equal (funcall text remote) (funcall text local)))
            (with-current-buffer local (romacs-agent-log-earlier))
            (with-current-buffer remote
              (romacs-agent-log-earlier)
              ;; Asked again while they are read: once.
              (should-error (romacs-agent-log-earlier) :type 'user-error))
            (should (wait (string-search "answer 2" (funcall text remote))))
            (should (equal (funcall text remote) (funcall text local)))
            ;; The connection gone, the chat says so; connected again, it
            ;; is drawn afresh.
            (romacs-agent-client-close client)
            (should (wait (string-search "connection ended" (funcall text remote))))
            (let ((source (romacs-agent-service-tests--connect socket)))
              (romacs-agent-remote--open source)
              (setq client (romacs-agent-remote-client source)))
            (should (wait (not (string-search "connection ended" (funcall text remote)))))
            (should (wait (string-search "answer 3" (funcall text remote))))
            (with-current-buffer local (romacs-agent-log--clear) (romacs-agent-log-source-fill romacs-agent-log-local session))
            (should (equal (funcall text remote) (funcall text local)))
            (kill-buffer remote)
            (setq remote nil)
            (should-not (gethash id (romacs-agent-client-follows client)))
            (should (wait (null (romacs-agent-service--subscriptions id)))))
        (romacs-agent-remote-disconnect)
        (kill-buffer local)
        (when remote (kill-buffer remote))))))

(ert-deftest romacs-agent-client-speaks-over-a-command-s-pipes ()
  ;; A command's pipes carry the protocol as a socket does (`ssh HOST
  ;; romacs-relay stdio'): what it says on stderr stays out of the stream,
  ;; and its exit ends the connection.
  (let* ((stderr (generate-new-buffer " *rsv-stderr*")) (ended nil)
         (romacs-agent-client-ended-functions (list (lambda (client) (setq ended client))))
         (client (romacs-agent-client-connect
                  (list "sh" "-c" (concat "echo 'Warning: Permanently added' >&2; read hello; "
                                          "echo '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":"
                                          "{\"version\":[1,1],\"server\":{\"generation\":\"g\"}}}'; read watch"))
                  stderr)))
    (unwind-protect
        (let ((deadline (+ (float-time) 5)))
          (while (and (not ended) (< (float-time) deadline)) (accept-process-output nil 0.02))
          (should (eq ended client))
          (should (equal (romacs-agent-client-minor client) 1))
          (should (string-search "Warning" (with-current-buffer stderr (buffer-string)))))
      (romacs-agent-client-close client)
      (kill-buffer stderr))))

(ert-deftest romacs-agent-remote-runs-ssh-as-a-pipe ()
  ;; No pty, no prompt, a dead link found, a master connection reused; the
  ;; remote relay as the host names it, else the default.
  (require 'romacs-agent-remote)
  (let ((romacs-agent-remote-ssh "ssh") (romacs-agent-remote-relay-command "romacs-relay"))
    (should (equal (romacs-agent-remote--ssh-command '(:ssh "me@box" :relay "~/bin/romacs-relay") "/run/r/ssh")
                   (append '("ssh") romacs-agent-remote--ssh-options romacs-agent-remote--master-options
                           '("-o" "ControlPath=/run/r/ssh/%C" "--" "me@box" "~/bin/romacs-relay" "stdio"))))
    (should (equal (last (romacs-agent-remote--ssh-command '(:ssh "box") "/run/r/ssh") 2) '("romacs-relay" "stdio")))
    ;; No place for a master's socket: none.
    (should (member "ControlPath=none" (romacs-agent-remote--ssh-command '(:ssh "box") nil)))
    (let ((romacs-agent-remote--socket-path-most 20)) (should-not (romacs-agent-remote--control-dir)))
    (should (member "BatchMode=yes" romacs-agent-remote--ssh-options))
    (should (member "-T" romacs-agent-remote--ssh-options))))

;; Shadows `system-name' in the dynamic scope of these tests.
(defun romacs-agent-machines-tests--here (name)
  (lambda () name))

(ert-deftest romacs-agent-machines-one-init-for-every-machine ()
  ;; The same catalog on two machines: each finds itself by its system
  ;; name (or :system), runs its own providers and pools, and reaches the
  ;; other over ssh to the service its Romacs serves.
  (require 'romacs-agent-remote)
  (let ((romacs-agent-machines
         '(("desk" :providers (("claude" . "~/.claude") ("codex" . "~/.codex")) :default-provider "codex"
            :pools ((claude "claude")))
           ("lap" :ssh "me@laptop" :system "laptop.lan" :providers (("claude" . "~/.claude")))))
        (romacs-agent-providers '(("fallback" . "~/.fallback")))
        (romacs-agent-default-provider "fallback")
        (romacs-agent-remote-hosts nil)
        (romacs-agent-remote-relay-command "romacs-relay"))
    (cl-letf (((symbol-function 'system-name) (romacs-agent-machines-tests--here "desk")))
      (should (equal (car (romacs-agent-machine-here)) "desk"))
      (should (equal (mapcar #'car (romacs-agent--providers)) '("claude" "codex")))
      (should (equal (romacs-agent--default-provider-name) "codex"))
      (should (equal (romacs-agent-remote--hosts)
                     '(("lap" :ssh "me@laptop" :relay "romacs-relay" :owner t)))))
    (cl-letf (((symbol-function 'system-name) (romacs-agent-machines-tests--here "laptop.lan")))
      (should (equal (car (romacs-agent-machine-here)) "lap"))
      (should (equal (mapcar #'car (romacs-agent--providers)) '("claude")))
      ;; Left out of its entry: the variable's value.
      (should (equal (romacs-agent--default-provider-name) "fallback"))
      (should (equal (romacs-agent-remote--hosts)
                     '(("desk" :ssh "desk" :relay "romacs-relay" :owner t)))))
    ;; A machine not in the catalog: the variables, every entry another.
    (cl-letf (((symbol-function 'system-name) (romacs-agent-machines-tests--here "elsewhere")))
      (should-not (romacs-agent-machine-here))
      (should (equal (romacs-agent--providers) romacs-agent-providers))
      (should (equal (mapcar #'car (romacs-agent-remote--hosts)) '("desk" "lap"))))))

(ert-deftest romacs-agent-machines-reach-the-owning-romacs-only ()
  ;; A catalog machine's relay connects to the service its Romacs serves,
  ;; named for the far shell to expand, and starts none of its own.
  (require 'romacs-agent-remote)
  (let ((command (romacs-agent-remote--ssh-command '(:ssh "box" :relay "romacs-relay" :owner t) nil)))
    (should (equal (last command 4)
                   (list "romacs-relay" "stdio" "--service" romacs-agent-remote--owner-socket)))
    (should (string-prefix-p "\"$XDG_RUNTIME_DIR\"/" romacs-agent-remote--owner-socket)))
  ;; One named the old way still may start a service there.
  (should (equal (last (romacs-agent-remote--ssh-command '(:ssh "box") nil) 2) '("romacs-relay" "stdio"))))

(ert-deftest romacs-agent-machines-new-asks-the-machine-only-with-others ()
  ;; One machine: c starts here without asking; others: asked, this one
  ;; first and offered by default.
  (require 'romacs-agent-remote)
  (let ((romacs-agent-machines nil) (romacs-agent-remote-hosts nil)
        (romacs-agent-board-source romacs-agent-log-local) (asked nil))
    (should (eq (romacs-agent-board--read-machine) romacs-agent-log-local))
    (let ((romacs-agent-machines '(("desk") ("lap"))))
      (cl-letf (((symbol-function 'system-name) (romacs-agent-machines-tests--here "desk"))
                ((symbol-function 'completing-read)
                 (lambda (_prompt names &rest args) (setq asked (cons names (nth 4 args))) "desk")))
        (should (eq (romacs-agent-board--read-machine) romacs-agent-log-local))
        (should (equal asked '(("desk" "lap") . "desk")))))))

(ert-deftest romacs-agent-remote-a-machine-not-reached-is-tried-again ()
  ;; No ssh to run, or a service that never answers hello: each is a
  ;; connection that ended, tried again later, nothing left running.
  (require 'romacs-agent-remote)
  (let* ((romacs-agent-remote--source nil) (romacs-agent-remote--sources (make-hash-table :test #'equal))
         (romacs-agent-machines nil) (romacs-agent-remote-hosts '(("far" :ssh "far")))
         (romacs-agent-remote--answer-within 0.3)
         (inhibit-message t) (command '("/nonexistent/ssh"))
         (stderr-pipes (lambda () (seq-filter (lambda (p) (string-prefix-p "romacs-agent-client stderr" (process-name p)))
                                              (process-list))))
         (before (length (funcall stderr-pipes)))
         (source nil))
    (cl-letf (((symbol-function 'romacs-agent-remote--ssh-command) (lambda (_place _control) command)))
      (unwind-protect
          (progn
            (setq source (romacs-agent-remote-source "far"))
            (should (timerp (romacs-agent-remote-retry source)))
            (should (= (length (funcall stderr-pipes)) before))
            ;; Reached, but no answer: closed once its time is up.
            (setq command '("sleep" "30"))
            (romacs-agent-remote--open source)
            (let ((client (romacs-agent-remote-client source)))
              (should (romacs-agent-client-live-p client))
              (let ((deadline (+ (float-time) 5)))
                (while (and (romacs-agent-client-live-p client) (< (float-time) deadline))
                  (accept-process-output nil 0.05)))
              (should-not (romacs-agent-client-live-p client))
              (should (timerp (romacs-agent-remote-retry source)))))
        (romacs-agent-remote-disconnect source)))))

(ert-deftest romacs-agent-remote-a-name-is-its-latest-machine-s ()
  ;; A name connected again at a new place is a new machine's; letting go
  ;; of an old source under it lets go of nothing newer.
  (require 'romacs-agent-remote)
  (let* ((romacs-agent-remote--sources (make-hash-table :test #'equal))
         (romacs-agent-remote--source nil)
         (old (romacs-agent-remote--host-source "n" "/a")))
    (should (eq (romacs-agent-remote--host-source "n" "/a") old))
    ;; Somewhere else: another machine's, the old one let go of.
    (should-not (eq (romacs-agent-remote--host-source "n" "/b") old))
    (should (equal (romacs-agent-remote-place (gethash "n" romacs-agent-remote--sources)) "/b"))
    ;; A place edited where it came from is another place too: its value
    ;; replaced, or its string changed in place.
    (let* ((place (list :ssh (copy-sequence "a"))) (kept (romacs-agent-remote--host-source "p" place)))
      (setf (plist-get place :ssh) "b")
      (should-not (eq (romacs-agent-remote--host-source "p" place) kept)))
    (let* ((place (list :ssh (copy-sequence "a"))) (kept (romacs-agent-remote--host-source "q" place)))
      (aset (plist-get place :ssh) 0 ?c)
      (should-not (eq (romacs-agent-remote--host-source "q" place) kept)))
    (romacs-agent-remote-disconnect old)
    (let ((new (romacs-agent-remote--host-source "n" "/c")))
      (romacs-agent-remote-disconnect old)
      (should (eq (gethash "n" romacs-agent-remote--sources) new)))))

(ert-deftest romacs-agent-service-several-machines-keep-their-own-sessions ()
  ;; Two machines connected at once, each its own client, mirrors and
  ;; chats: a session id they share is two sessions here.
  (require 'romacs-agent-remote)
  (romacs-agent-service-tests--with
    (mk "same" 'running)
    (romacs-agent-service-start socket)
    (let ((romacs-agent-remote--source nil) (romacs-agent-remote--sources (make-hash-table :test #'equal))
          (a nil) (b nil))
      (unwind-protect
          (progn
            (setq a (romacs-agent-service-tests--connect socket "a") b (romacs-agent-service-tests--connect socket "b"))
            (should (eq romacs-agent-remote--source b))
            (should (wait (and (romacs-agent-client-revision (romacs-agent-remote-client a))
                               (romacs-agent-client-revision (romacs-agent-remote-client b)))))
            (should (eq (romacs-agent-remote--of (romacs-agent-remote-client a)) a))
            (should (eq (romacs-agent-remote--of (romacs-agent-remote-client b)) b))
            (let ((mirror-a (romacs-agent-board-source-live a "same"))
                  (mirror-b (romacs-agent-board-source-live b "same")))
              (should (and mirror-a mirror-b (not (eq mirror-a mirror-b)))))
            (should-not (eq (romacs-agent-log-source-chats a) (romacs-agent-log-source-chats b))))
        (when a (romacs-agent-remote-disconnect a))
        (when b (romacs-agent-remote-disconnect b))))))

(ert-deftest romacs-agent-service-a-remote-machine-is-connected-again ()
  ;; Its connection ended, a machine kept is connected again once its
  ;; service answers; let go, it is not.
  (require 'romacs-agent-remote)
  (romacs-agent-service-tests--with
    (mk "busy" 'running)
    (romacs-agent-service-start socket)
    (let* ((romacs-agent-remote--source nil) (romacs-agent-remote--sources (make-hash-table :test #'equal))
           (inhibit-message t)
           (source (romacs-agent-service-tests--connect socket))
           (first (romacs-agent-remote-client source)))
      (unwind-protect
          (progn
            (should (wait (romacs-agent-client-revision first)))
            (romacs-agent-service-stop)
            (should (wait (not (romacs-agent-client-live-p first))))
            (should (timerp (romacs-agent-remote-retry source)))
            (romacs-agent-service-start socket)
            (let ((deadline (+ (float-time) 8)))
              (while (and (not (let ((client (romacs-agent-remote-client source)))
                                 (and client (not (eq client first)) (romacs-agent-client-revision client))))
                          (< (float-time) deadline))
                (accept-process-output nil 0.05)))
            (should (gethash "busy" (romacs-agent-client-rows (romacs-agent-remote-client source))))
            (romacs-agent-remote-disconnect source)
            (should-not (gethash socket romacs-agent-remote--sources))
            (should-not (memq (romacs-agent-remote-retry source) timer-list)))
        (romacs-agent-remote-disconnect source)))))

(ert-deftest romacs-agent-service-a-remote-chat-shows-what-waits ()
  ;; A question the session waits on when its remote chat opens is drawn
  ;; there as here; one that comes live is added, then resolved with how
  ;; and by whom, the chat settling it.
  (require 'romacs-agent-remote)
  (romacs-agent-service-tests--with-stored
    (romacs-agent-service-start socket)
    (let* ((romacs-agent-remote--source nil) (romacs-agent-approval-policy 'ask)
           (question (lambda (id text)
                       (let ((request (make-hash-table :test #'equal)))
                         (puthash "tool_name" "AskUserQuestion" request)
                         (puthash "input" (json-parse-string (format "{\"questions\":[{\"question\":%S,\"options\":[{\"label\":\"Tea\"},{\"label\":\"Coffee\"}]}]}" text)) request)
                         (puthash id request (romacs-agent-approvals session)))))
           (text (lambda (buffer) (with-current-buffer buffer (buffer-substring-no-properties (point-min) (point-max)))))
           (source nil) (client nil) (local nil) (remote nil))
      (funcall question "q-old" "Tea or coffee?")
      (funcall question "q-old2" "Sugar?")
      (setq source (romacs-agent-service-tests--connect socket) client (romacs-agent-remote-client source)
            local (romacs-agent-log-chat session))
      (unwind-protect
          (progn
            (should (wait (romacs-agent-client-revision client)))
            ;; What waits, a request a reply: paged; told with its history,
            ;; never before it.
            (let ((romacs-agent-service--unit-budget 1) (told nil))
              (add-hook 'romacs-agent-client-follow-functions
                        (lambda (c id notice)
                          (unless (eq (car notice) 'row)
                            ;; With each notice, how far its history is read.
                            (push (cons (car notice) (romacs-agent-client--follow-seq (gethash id (romacs-agent-client-follows c))))
                                  told))))
              (setq remote (romacs-agent-remote-chat id))
              ;; Drawn whole: its history, then what it waits on.
              (should (wait (and (string-search "answer 3" (funcall text remote))
                                 (string-search "Tea or coffee?" (funcall text remote))
                                 (string-search "Sugar?" (funcall text remote)))))
              (should (equal (mapcar #'car (reverse told)) '(pending drawn)))
              (should (> (cdr (car (last told))) 0)))
            (should (equal (funcall text remote) (funcall text local)))
            (let ((follow (gethash id (romacs-agent-client-follows client))))
              (should (= (hash-table-count (romacs-agent-client--follow-pending follow)) 2))
              ;; One asked live: its approval event, and it waits.
              (funcall question "q-new" "Milk?")
              (run-hook-with-args 'romacs-agent-event-functions session
                                  (list :type 'approval :request-id "q-new" :tool "AskUserQuestion" :user t
                                        :input (romacs-agent-rpc-object)
                                        :questions '(("Milk?" :header nil :options ("Tea" "Coffee") :notes nil :multi nil))
                                        :seq 20 :last t :time (float-time)))
              (should (wait (= (hash-table-count (romacs-agent-client--follow-pending follow)) 3)))
              (should (string-search "Milk?" (funcall text remote)))
              ;; Answered: it leaves, answered, by the user.
              (let ((resolved nil))
                (add-hook 'romacs-agent-client-session-functions
                          (lambda (_c _id notice) (when (eq (car notice) 'pending-resolved) (setq resolved (cadr notice)))))
                ;; Who answered is said a unit before the answer: kept for it.
                (run-hook-with-args 'romacs-agent-event-functions session
                                    (list :type 'attributed :request-id "q-new" :decision "deny" :reason "no milk"
                                          :actor '(:kind "user" :login "ada" :client "x220")
                                          :seq 21 :last t :time (float-time)))
                (remhash "q-new" (romacs-agent-approvals session))
                (run-hook-with-args 'romacs-agent-event-functions session
                                    (list :type 'answered :request-id "q-new" :behavior "deny" :seq 22 :last t :time (float-time)))
                (should (wait resolved))
                (should (equal (gethash "how" resolved) "answered"))
                (should (equal (gethash "kind" (gethash "actor" resolved)) "user"))
                (should (equal (gethash "login" (gethash "actor" resolved)) "ada"))
                (should (equal (gethash "client" (gethash "actor" resolved)) "x220"))
                (should (equal (gethash "reason" resolved) "no milk"))
                (should (= (hash-table-count (romacs-agent-client--follow-pending follow)) 2)))))
        (romacs-agent-remote-disconnect)
        (kill-buffer local)
        (when remote (kill-buffer remote))))))

(ert-deftest romacs-agent-service-remote-send-keeps-a-refused-draft-and-its-id ()
  ;; Refused or unconfirmed, a remote draft stays in the composer under its
  ;; draft id: sent again, it names that id, which the service sends once.
  (require 'romacs-agent-remote)
  (let ((source (romacs-agent-remote--make
                 :client (romacs-agent-client--make :server (romacs-agent-rpc-object "version" [1 1]))))
        (session (romacs-agent--make :id "remote-test" :harness 'claude :state 'idle))
        (intent (list :draft-id "d1" :kind 'send :text "t" :attachments nil))
        (sent nil) (reply nil))
    ;; One that may have gone is unconfirmed; the others, refusals.
    (pcase-dolist (`(,kind . ,reason) '(("disconnected" . unconfirmed) ("not-kept" . unconfirmed)
                                        ("unknown-session" . no-session) ("not-live" . closed)
                                        ("bad-params" . invalid)))
      (let ((answer (romacs-agent-remote--submit-answer
                     intent nil (romacs-agent-rpc-object "message" "Test error"
                                                         "data" (romacs-agent-rpc-object "kind" kind)))))
        (should (eq (if (eq (plist-get answer :status) 'unconfirmed) 'unconfirmed (plist-get answer :reason))
                    reason))))
    (cl-letf (((symbol-function 'romacs-agent-client-live-p) (lambda (_) t))
              ((symbol-function 'romacs-agent-client-command)
               (lambda (_client _method params callback) (push params sent) (setq reply callback))))
      (with-temp-buffer
        (romacs-agent-log-mode)
        (setq-local romacs-agent-log--session session
                    romacs-agent-log--source source
                    romacs-agent-log--end (point-min-marker)
                    romacs-agent-log--input (point-min-marker)
                    romacs-agent-log--prompts nil)
        (set-marker-insertion-type romacs-agent-log--end t)
        (romacs-agent-log--separator t)
        (goto-char (point-max))
        (insert "sent prompt")
        (cl-flet ((answer (result error)
                    (funcall reply result error)
                    (let ((deadline (+ (float-time) 3)))
                      (while (and romacs-agent-log--sending (< (float-time) deadline))
                        (accept-process-output nil 0.01)))
                    (should-not romacs-agent-log--sending)))
          (romacs-agent-log-send)
          (answer nil (romacs-agent-rpc-object "message" "Test error"
                                               "data" (romacs-agent-rpc-object "kind" "disconnected")))
          (should (equal (romacs-agent-log--draft) "sent prompt"))
          (romacs-agent-log-send)
          (should (= (length sent) 2))
          (should (stringp (gethash "draftId" (car sent))))
          (should (equal (gethash "draftId" (car sent)) (gethash "draftId" (cadr sent))))
          (answer (romacs-agent-rpc-object "state" "written") nil)
          (should (equal (romacs-agent-log--draft) "")))))))

(ert-deftest romacs-agent-service-command-digest-orders-nested-objects ()
  (let ((a (json-parse-string "{\"cid\":\"a\",\"rows\":[{\"b\":2,\"a\":1},null]}"))
        (b (json-parse-string "{\"rows\":[{\"a\":1,\"b\":2},null],\"cid\":\"b\"}"))
        (c (json-parse-string "{\"rows\":[null,{\"a\":1,\"b\":2}]}")))
    (let ((digest-a (romacs-agent-service--command-digests "test" a))
          (digest-b (romacs-agent-service--command-digests "test" b))
          (digest-c (romacs-agent-service--command-digests "test" c)))
      (should (equal (car digest-a) (car digest-b)))
      (should-not (equal (car digest-a) (car digest-c)))
      (should (equal (cadr digest-a) (secure-hash 'sha1 "test {\"rows\":[{\"b\":2,\"a\":1},null]}"))))))

(ert-deftest romacs-agent-service-runs-a-command-once ()
  ;; A command runs once by its cid: again, its kept result; the cid with
  ;; other params, refused.  An answer reserves its request: a second
  ;; finds it gone.  A remote chat's keys are commands.
  (require 'romacs-agent-remote)
  (romacs-agent-service-tests--with-stored
    (romacs-agent-service-start socket)
    (let* ((romacs-agent-remote--source nil) (romacs-agent-approval-policy 'ask) (calls nil) (notes nil)
           (romacs-agent-service--commands (make-hash-table :test #'equal))
           (romacs-agent-service--answering (make-hash-table :test #'equal))
           (source (romacs-agent-service-tests--connect socket)) (client (romacs-agent-remote-client source))
           (remote nil)
           (ask (lambda (method params)
                  (let ((answer nil))
                    (romacs-agent-client-request client method params (lambda (r e) (setq answer (list r e))))
                    (wait answer)
                    answer))))
      (cl-letf (((symbol-function 'romacs-agent--ended-p) #'ignore)
                ((symbol-function 'romacs-agent--admit)
                 (lambda (_s item &rest _)
                   (push (list (if (eq (romacs-agent-item-kind item) 'next) 'later 'send) (romacs-agent-item-text item)) calls)
                   ;; As its write would say.
                   (romacs-agent--draft-written (romacs-agent-item-id item))
                   item))
                ((symbol-function 'romacs-agent-interrupt) (lambda (_s) (push '(interrupt) calls)))
                ((symbol-function 'romacs-agent-run-on)
                 (lambda (_s provider model effort _next then)
                   (push (list 'select provider model effort (functionp then)) calls)
                   (pcase model ("bad" (user-error "No model bad")) ("same" nil) (_ 'selected))))
                ;; Answered as the harness is written to: its line.
                ((symbol-function 'romacs-agent--line)
                 (lambda (_s line &rest _) (push (list 'line (if (stringp line) line (json-serialize line))) calls)))
                ((symbol-function 'romacs-agent--note) (lambda (_s note) (push note notes))))
        (unwind-protect
            (progn
              (should (wait (romacs-agent-client-revision client)))
              (let ((send (romacs-agent-rpc-object "cid" "c1" "id" id "text" "hi" "mode" "now"))
                    (repeat (romacs-agent-rpc-object "mode" "now" "text" "hi" "id" id "cid" "c1")))
                (should (equal (gethash "state" (car (funcall ask "agents/send" send))) "written"))
                (should (equal (gethash "state" (car (funcall ask "agents/send" repeat))) "written"))
                (should (equal calls '((send "hi"))))
                ;; Kept in the store too: a service started again runs it no second time.
                (clrhash romacs-agent-service--commands)
                (should (equal (gethash "state" (car (funcall ask "agents/send" repeat))) "written"))
                (should (equal calls '((send "hi"))))
                (puthash "text" "other" send)
                (should (equal (gethash "kind" (gethash "data" (cadr (funcall ask "agents/send" send)))) "cid-conflict"))
                ;; Another method by the same cid is another command: refused.
                (should (equal (gethash "kind" (gethash "data" (cadr (funcall ask "agents/interrupt"
                                                                              (romacs-agent-rpc-object "cid" "c1" "id" id)))))
                               "cid-conflict")))
              ;; A selection by its cid: once, its failure later told in its chat.
              (let ((select (lambda (cid model)
                              (funcall ask "agents/select" (romacs-agent-rpc-object "cid" cid "id" id "model" model "effort" "low")))))
                (should (equal (gethash "state" (car (funcall select "s1" "m"))) "written"))
                (should (equal (gethash "state" (car (funcall select "s1" "m"))) "written"))
                (should (equal (car calls) (list 'select (romacs-agent-provider session) "m" "low" t)))
                (should (= (cl-count 'select calls :key #'car) 1))
                (should (equal (gethash "state" (car (funcall select "s2" "same"))) "unchanged"))
                (should (equal (gethash "kind" (gethash "data" (cadr (funcall select "s3" "bad")))) "bad-params")))
              ;; A question waits; answered by its handle, then again.
              (let ((request (make-hash-table :test #'equal)))
                (puthash "tool_name" "AskUserQuestion" request)
                (puthash "input" (json-parse-string "{\"questions\":[{\"question\":\"Tea or coffee?\",\"options\":[{\"label\":\"Tea\"},{\"label\":\"Coffee\"}]}]}") request)
                (puthash "q-1" request (romacs-agent-approvals session)))
              (let* ((handle (romacs-agent-wire-handle (plist-get (romacs-agent-driver-state session) :run) "q-1"))
                     (stale (romacs-agent-wire-handle 999 "q-1"))
                     (answer (lambda (cid)
                               (funcall ask "agents/answer"
                                        (romacs-agent-rpc-object "cid" cid "id" id "handle" handle "decision" "allow"
                                                                 "answers" (romacs-agent-rpc-object
                                                                            "q1" (romacs-agent-rpc-object "options" ["o2"] "text" :null)))))))
                ;; Its handle whole: another run's is no request.
                (should (equal (gethash "kind" (gethash "data" (cadr (funcall ask "agents/answer"
                                                                              (romacs-agent-rpc-object "cid" "c9" "id" id "handle" stale
                                                                                                       "decision" "allow")))))
                               "request-gone"))
                (should (equal (gethash "state" (car (funcall answer "c2"))) "written"))
                ;; Credited to its caller: its login and its client's instance.
                (should (equal (gethash "login" (car notes)) (user-login-name)))
                (should (equal (gethash "client" (car notes)) (romacs-agent-client--instance)))
                (should (eq (car (car calls)) 'line))
                (should (string-search "Coffee" (cadr (car calls))))
                (should (equal (gethash "kind" (gethash "data" (cadr (funcall answer "c3")))) "request-gone")))
              ;; The remote chat's keys: a send, and an answer through its layer.
              (setq remote (romacs-agent-remote-chat id))
              (should (wait (string-search "answer 3" (with-current-buffer remote (buffer-string)))))
              (with-current-buffer remote
                (goto-char (point-max))
                (insert "from afar")
                (romacs-agent-log-send))
              (should (wait (equal (car calls) '(send "from afar"))))
              (should (wait (equal (with-current-buffer remote (romacs-agent-log--draft)) "")))
              ;; Refused: the text stays the composer's.
              (cl-letf (((symbol-function 'romacs-agent--admit) (lambda (&rest _) (user-error "Its harness ended"))))
                (with-current-buffer remote
                  (goto-char (point-max))
                  (insert "not sent")
                  (romacs-agent-log-send)
                  (should (equal (romacs-agent-log--draft) "not sent"))
                  (should (wait (not romacs-agent-log--sending)))
                  (should (equal (romacs-agent-log--draft) "not sent")))))
          (romacs-agent-remote-disconnect)
          (when remote (kill-buffer remote)))))))

(ert-deftest romacs-agent-service-starts-a-session-once ()
  ;; agents/start starts a session, its host tracked, once by its cid: a
  ;; repeat names the same session.  The lists say where and under what.
  (romacs-agent-service-tests--with-stored
    (romacs-agent-service-start socket)
    (let* ((home (make-temp-file "rsv-claude" t)) (cwd (make-temp-file "rsv-project" t))
           (romacs-agent-providers (list (cons "claude" home))) (romacs-agent-default-provider "claude")
           (romacs-agent-start-deadline 0.5)
           (romacs-agent-service--commands (make-hash-table :test #'equal))
           (client (romacs-agent-client-connect socket)) (launched nil)
           (ask (lambda (method params)
                  (let ((answer nil))
                    (romacs-agent-client-request client method params (lambda (r e) (setq answer (list r e))))
                    (wait answer)
                    answer))))
      (cl-letf (((symbol-function 'romacs-agent--launch-attempt)
                 (lambda (session _launch) (push (romacs-agent-options session) launched)))
                ((symbol-function 'romacs-agent--check-companions) #'ignore))
        (should (wait (romacs-agent-client-revision client)))
        (let* ((params (romacs-agent-rpc-object "cid" "s1" "cwd" cwd "title" "far start"))
               (first (car (funcall ask "agents/start" params)))
               (again (car (funcall ask "agents/start" params))))
          (should (stringp (gethash "id" first)))
          ;; Its launch still waited for at its deadline: queued.
          (should (equal (gethash "state" first) "queued"))
          (should (equal (gethash "id" again) (gethash "id" first)))
          ;; Kept in the store: a service started again names the same one.
          (clrhash romacs-agent-service--commands)
          (should (equal (gethash "id" (car (funcall ask "agents/start" params))) (gethash "id" first)))
          ;; Found on disk after restart (in-memory table cleared): a repeat all the same.
          (clrhash romacs-agent-service--commands)
          (setq romacs-agent-service--commands-root nil)
          (should (equal (gethash "id" (car (funcall ask "agents/start" params))) (gethash "id" first)))
          (should (= (length launched) 1))
          (should (plist-get (car launched) :tracked))
          (should (equal (romacs-agent-title (romacs-agent-loaded (gethash "id" first))) "far start")))
        (should (equal (gethash "kind" (gethash "data" (cadr (funcall ask "agents/start" (romacs-agent-rpc-object "cid" "s2" "cwd" "relative")))))
                       "bad-params"))
        ;; One that fails after the deadline: queued, then its repeats say so.
        (cl-letf (((symbol-function 'romacs-agent--launch-attempt)
                   (lambda (session _launch)
                     (run-at-time 1 nil (lambda () (setf (romacs-agent-state session) 'unstarted))))))
          (let ((params (romacs-agent-rpc-object "cid" "s4" "cwd" cwd)))
            (should (equal (gethash "state" (car (funcall ask "agents/start" params))) "queued"))
            (should (wait (let ((error (cadr (funcall ask "agents/start" params))))
                            (and error (equal (gethash "kind" (gethash "data" error)) "not-live")))))))
        ;; A host that does not start: the start says so, and so does its repeat.
        (cl-letf (((symbol-function 'romacs-agent--launch-attempt)
                   (lambda (session _launch) (setf (romacs-agent-state session) 'unstarted))))
          (let ((params (romacs-agent-rpc-object "cid" "s3" "cwd" cwd)))
            (should (equal (gethash "kind" (gethash "data" (cadr (funcall ask "agents/start" params)))) "not-live"))
            (should (equal (gethash "kind" (gethash "data" (cadr (funcall ask "agents/start" params)))) "not-live"))))
        (should (seq-some (lambda (p) (equal (gethash "cwd" p) root))
                          (gethash "projects" (car (funcall ask "agents/projects.list" (romacs-agent-rpc-object))))))
        (cl-letf (((symbol-function 'romacs-agent--want-models) #'ignore))
          (should (equal (mapcar (lambda (p) (gethash "name" p))
                                 (gethash "providers" (car (funcall ask "agents/providers.list" (romacs-agent-rpc-object)))))
                         '("claude"))))))))

(ert-deftest romacs-agent-service-history-stops-at-its-bound ()
  ;; Past its bytes' bound a reply stops, its cursor where; the client asks
  ;; on from there.  A reply under another epoch than the history held is
  ;; a reset for it.
  (romacs-agent-service-tests--with-stored
    (romacs-agent-service-start socket)
    (let ((client (romacs-agent-client-connect socket)) (live (romacs-agent-service-tests--live session)))
      (should (wait (romacs-agent-client-revision client)))
      (let ((romacs-agent-service--history-bytes 1) (answer nil))
        (romacs-agent-client-history client id (romacs-agent-rpc-object "upto" 19 "turns" 10) (lambda (r) (setq answer r)))
        (should (wait answer))
        (should (= (length (car answer)) 1))
        (should (equal (gethash "seq" (nth 1 answer)) (car (car live))))
        (should (equal (gethash "seq" (car (car answer))) (car (car live)))))
      (let ((answer nil))
        (romacs-agent-client-history client id (romacs-agent-rpc-object "upto" 19 "turns" 10) (lambda (r) (setq answer r))
                                     (romacs-agent-rpc-object "epoch" 99 "adapter" "other"))
        (should (wait answer))
        (should (nth 2 answer))
        (should-not (car answer))))))

(ert-deftest romacs-agent-replay-copies-touch-nothing-live ()
  ;; A replay's copy starts with no turn under way, whatever the session
  ;; does; folding a note there never lets go of the live session's held
  ;; note of the same id.
  (let* ((romacs-agent--held-notes (make-hash-table :test #'equal))
         (session (romacs-agent--make :id "live" :harness 'claude :input-seq 40 :completed-seq 30))
         (copy (romacs-agent-replay-copy session nil))
         (held (romacs-mcp--object "romacsNote" 1 "type" "selection")))
    (should (equal (list (romacs-agent-input-seq copy) (romacs-agent-completed-seq copy)) '(0 0)))
    (puthash "live" (list held) romacs-agent--held-notes)
    (romacs-agent-replay-record copy (json-parse-string "{\"note\":{\"romacsNote\":1,\"type\":\"selection\"},\"seq\":3,\"t\":1.0}"))
    (should (equal (gethash "live" romacs-agent--held-notes) (list held)))))

(ert-deftest romacs-agent-held-notes-of-two-runs-never-collide ()
  ;; A journal an older run wrote has numeric note ids, this run's are
  ;; UUIDs: replaying both lets go of each held note once, on its own echo.
  (let* ((romacs-agent--held-notes (make-hash-table :test #'equal))
         (session (romacs-agent--make :id "mixed" :harness 'claude :state 'idle))
         (record (lambda (id) (json-parse-string (format "{\"note\":{\"romacsNote\":%s,\"type\":\"selection\"},\"seq\":3}"
                                                         (if (numberp id) id (format "\"%s\"" id)))))))
    (cl-letf (((symbol-function 'romacs-agent--check-note) #'ignore)
              ((symbol-function 'romacs-agent--ensure-host) #'ignore)
              ((symbol-function 'romacs-agent--notes-written) #'ignore))
      (romacs-agent--note session (romacs-mcp--object "type" "selection"))
      (romacs-agent--note session (romacs-mcp--object "type" "handoff")))
    (let* ((held (gethash "mixed" romacs-agent--held-notes))
           (ids (mapcar (lambda (h) (gethash "romacsNote" h)) held)))
      (should (= (length ids) 2))
      (should (cl-every #'romacs-agent--uuid-p ids))
      (should-not (equal (car ids) (cadr ids)))
      ;; The older run's notes, numbered from 1: none is this run's echo.
      (dolist (old '(1 2 3)) (romacs-agent--held-echoed session (funcall record old)))
      (should (equal (gethash "mixed" romacs-agent--held-notes) held))
      ;; Each echo lets go of its own note, once; one seen again changes nothing.
      (romacs-agent--held-echoed session (funcall record (car ids)))
      (should (equal (gethash "mixed" romacs-agent--held-notes) (cdr held)))
      (romacs-agent--held-echoed session (funcall record (car ids)))
      (should (equal (gethash "mixed" romacs-agent--held-notes) (cdr held)))
      (romacs-agent--held-echoed session (funcall record (cadr ids)))
      (should-not (gethash "mixed" romacs-agent--held-notes)))))

;;; romacs-agent-service-tests.el ends here

(ert-deftest romacs-agent-service-keeps-unchanged-pending-projections ()
  (romacs-agent-service-tests--with
    (let* ((session (mk "followed" 'waiting-approval))
           (approvals (romacs-agent-approvals session))
           (subscription (romacs-agent-service--subscription-make :cutoff 0))
           (project (symbol-function 'romacs-agent-service--bounded-request))
           (projections 0) notices)
      (cl-flet ((ask (path)
                  (puthash "r" (romacs-agent-rpc-object "method" "can_use_tool"
                                                       "tool_name" "Read"
                                                       "input" (romacs-agent-rpc-object "path" path))
                           approvals)))
        (ask "/before")
        (setf (romacs-agent-service--subscription-pending subscription)
              (romacs-agent-service--requests session))
        (cl-letf (((symbol-function 'romacs-agent-service--subscriptions)
                   (lambda (_) (list (cons nil subscription))))
                  ((symbol-function 'romacs-agent-service--bounded-request)
                   (lambda (request) (cl-incf projections) (funcall project request)))
                  ((symbol-function 'romacs-agent-service--notify)
                   (lambda (_rpc _sub _id method params)
                     (when (equal method "agents/pending.added") (push (gethash "request" params) notices)))))
          (dotimes (index 3)
            (romacs-agent-service--unit-event "followed" session
                                              (list :type 'delta :text "output" :seq (1+ index) :last t)))
          (should (= projections 0))
          (should-not notices)
          (ask "/after")
          (romacs-agent-service--unit-event "followed" session
                                            '(:type approval :request-id "r" :tool "Read"
                                              :description "updated" :seq 4 :last t))
          (should (= projections (length notices) 1))
          (should (equal (gethash "reason" (gethash "tool" (car notices))) "updated")))))))

(defun romacs-agent-service-tests--keep-draft (id settle floating)
  "Check SETTLE keeps ID's draft in a FLOATING or inline composer."
  (cl-letf (((symbol-function 'romacs-agent-composer-active-p) (lambda () floating))
            ((symbol-function 'romacs-agent-composer-sync-pill) #'ignore))
    (let ((chat (romacs-agent-log-chat (romacs-agent-get id) t)))
      (unwind-protect
          (progn
            (with-current-buffer chat
              (should (eq (and romacs-agent-log--floating t) floating))
              (romacs-agent-log--edit-draft (lambda () (goto-char (point-max)) (insert "draft\n"))))
            (dolist (on '(t :false))
              (let ((reply (funcall settle (format "%s-%s" floating on) id on)))
                (should (equal "applied" (gethash "state" reply)))
                (should (eq (not (romacs-agent-settled-p (romacs-agent-get id))) (eq on :false)))
                (should (buffer-live-p chat))
                (should (eq chat (romacs-agent-log-chat (romacs-agent-get id) t)))
                (should (equal "draft\n" (with-current-buffer chat (romacs-agent-log--draft-raw)))))))
        (when (buffer-live-p chat) (kill-buffer chat))))))

;; As the board's settle does: settled, brought back; an unknown id, unknown.
(ert-deftest romacs-agent-service-settles-and-brings-back ()
  (romacs-agent-service-tests--with-stored
    (romacs-agent-service-start socket)
    (let* ((romacs-agent-service--commands (make-hash-table :test #'equal))
           (client (romacs-agent-client-connect socket))
           (settle (lambda (cid id on)
                     (let ((answer nil))
                       (romacs-agent-client-request client "agents/settle" (romacs-agent-rpc-object "cid" cid "id" id "on" on)
                                                    (lambda (result error) (setq answer (list result error))))
                       (wait answer)
                       (car answer))))
           (key (lambda () (gethash "key" (gethash id (romacs-agent-service--list-rows romacs-agent-service--list))))))
      (should (wait (romacs-agent-client-revision client)))
      (let* ((romacs-agent-log--chats (make-hash-table :test #'equal))
             (chat (romacs-agent-log-chat (romacs-agent-get id) t)))
        (unwind-protect
            (progn
              (should (buffer-live-p chat))
              (let ((reply (funcall settle "c1" id t)))
                (should (equal (gethash "state" reply) "applied"))
                (should (eql (romacs-agent-settled-seq (romacs-agent-get id)) romacs-agent--inactive-settlement))
                (should (equal (funcall key) "settled"))
                (should (= (gethash "revision" reply) (romacs-agent-service--list-revision romacs-agent-service--list)))
                (should-not (buffer-live-p chat))
                (should-not (gethash id romacs-agent-log--chats)))
              ;; Repeated settle on an already-settled session leaves a reopened chat open.
              (setq chat (romacs-agent-log-chat (romacs-agent-get id) t))
              (should (equal (gethash "state" (funcall settle "c1b" id t)) "applied"))
              (should (buffer-live-p chat))
              (should (equal (gethash "state" (funcall settle "c2" id :false)) "applied"))
              (should-not (romacs-agent-settled-seq (romacs-agent-get id)))
              (should-not (equal (funcall key) "settled"))
              (cl-letf (((symbol-function 'romacs-agent-index-session) #'ignore))
                (should (equal (gethash "state" (funcall settle "c3" "nope" t)) "unknown"))))
          (when (buffer-live-p chat) (kill-buffer chat)))
        (dolist (floating '(nil t)) (romacs-agent-service-tests--keep-draft id settle floating))))))

(ert-deftest romacs-agent-service-select-reads-what-is-named ()
  ;; What is not named stays as it runs, on its own account.
  (romacs-agent-service-tests--with
    (let ((session (mk "sel" 'idle :options '(:model "a" :effort "high")))
          (params (lambda (&rest pairs) (apply #'romacs-agent-rpc-object "cid" "c" "id" "sel" pairs))))
      (should (assoc "agents/select" romacs-agent-service--methods))
      (should (equal (romacs-agent-service--selection session (funcall params "effort" "low")) '("claude" "a" "low")))
      (should (equal (romacs-agent-service--selection session (funcall params "model" "b" "effort" ""))
                     '("claude" "b" "high")))
      ;; Another account: its own, unless named.
      (should (equal (romacs-agent-service--selection session (funcall params "provider" "codex")) '("codex" nil nil)))
      (should (equal (romacs-agent-service--selection session (funcall params "provider" "codex" "model" "c"))
                     '("codex" "c" nil))))))

(ert-deftest romacs-agent-service-commands-survive-restart-without-sqlite ()
  ;; Service command idempotency persists in `service-commands.json' with zero
  ;; SQLite, survives restarts, prunes expired/excess entries, and refuses on
  ;; write failure.
  (let* ((root (file-name-as-directory (make-temp-file "rsv-cmds-" t)))
         (romacs-agent-service--commands (make-hash-table :test #'equal))
         (romacs-agent-service--command-most 2)
         (calls 0))
    (cl-letf (((symbol-function 'romacs-agent--state-root) (lambda () root))
              ((symbol-function 'sqlite-open) (lambda (&rest _) (error "SQLite must not be opened")))
              ((symbol-function 'sqlite-select) (lambda (&rest _) (error "SQLite must not be queried"))))
      (unwind-protect
          (let* ((run (lambda (key digests effect)
                        (let ((reply nil))
                          (romacs-agent-service--command-admit key digests effect (lambda (r) (setq reply r)))
                          reply)))
                 (r1 (funcall run "u c1" '("d1") (lambda () (cl-incf calls) (romacs-agent-rpc-object "state" "written")))))
            (should (equal (gethash "state" r1) "written"))
            (should (= calls 1))
            (should (file-exists-p (romacs-agent-service--commands-file)))
            ;; Simulate service restart: clear in-memory table; repeat returns kept outcome.
            (clrhash romacs-agent-service--commands)
            (let ((kept (romacs-agent-service--kept "u c1")))
              (should kept)
              (should (equal (car kept) "d1"))
              (should (equal (gethash "state" (romacs-agent-service--kept-result (cddr kept))) "written")))
            ;; Even if fast lookup misses, admit discovers the disk entry and does not re-run.
            (clrhash romacs-agent-service--commands)
            (let ((r2 (funcall run "u c1" '("d1") (lambda () (cl-incf calls) (romacs-agent-rpc-object "state" "dup")))))
              (should (equal (gethash "state" r2) "written"))
              (should (= calls 1)))
            ;; Different digest on same cid -> cid-conflict.
            (clrhash romacs-agent-service--commands)
            (let ((conflict (funcall run "u c1" '("d-other") (lambda () (cl-incf calls) nil))))
              (should (equal (nth 2 conflict) "cid-conflict"))
              (should (= calls 1)))
            ;; Cap at `romacs-agent-service--command-most' keeps only the newest 2 on disk.
            (let ((now (float-time)))
              (romacs-agent-service--command-put "u old" "do" "{\"state\":\"ok\"}" (+ now 10))
              (romacs-agent-service--command-put "u mid" "dm" "{\"state\":\"ok\"}" (+ now 20))
              (romacs-agent-service--command-put "u new" "dn" "{\"state\":\"ok\"}" (+ now 30))
              (let ((disk (romacs-agent--read-json (romacs-agent-service--commands-file))))
                (should (= (hash-table-count disk) 2))
                (should-not (gethash "u c1" disk))
                (should-not (gethash "u old" disk))
                (should (gethash "u mid" disk))
                (should (gethash "u new" disk))))
            ;; Write failure on admit refuses before running effect.
            (cl-letf (((symbol-function 'romacs-agent--write-json) (lambda (&rest _) (error "disk full"))))
              (let ((failed (funcall run "u c-fail" '("df") (lambda () (cl-incf calls) nil))))
                (should (eq (car failed) 'error))
                (should (= (nth 1 failed) -32603))
                (should (= calls 1)))))
        (romacs-agent-store--release-owner)
        (delete-directory root t)))))

(ert-deftest romacs-agent-service-commands-migrate-legacy-sqlite-once ()
  ;; S5B-03: when `service-commands.json' is missing and legacy SQLite
  ;; `commands' exists, unexpired rows move once into `service-commands.json'
  ;; while leaving SQLite untouched.
  (skip-unless (and (fboundp 'sqlite-available-p) (sqlite-available-p)))
  (let* ((root (file-name-as-directory (make-temp-file "rsv-cmds-mig-" t)))
         (romacs-agent-service--commands (make-hash-table :test #'equal))
         (romacs-agent-service--commands-json (make-hash-table :test #'equal))
         (romacs-agent-service--commands-root nil)
         (romacs-agent-service--commands-empty nil)
         (romacs-agent-store--db nil))
    (cl-letf (((symbol-function 'romacs-agent--state-root) (lambda () root)))
      (unwind-protect
          (let* ((db-file (romacs-agent-store--file))
                 (now (float-time))
                 (old (- now (* 48 60 60)))
                 (db (sqlite-open db-file)))
            (unwind-protect
                (progn
                  (sqlite-execute db "create table commands (key text primary key, digest text not null, outcome text not null, at real not null)")
                  (sqlite-execute db "insert into commands values (?, ?, ?, ?)" (list "u live" "d1" "{\"state\":\"applied\"}" now))
                  (sqlite-execute db "insert into commands values (?, ?, ?, ?)" (list "u stale" "d0" "{\"state\":\"old\"}" old)))
              (sqlite-close db))
            (should-not (file-exists-p (romacs-agent-service--commands-file)))
            ;; First load moves unexpired row and persists `service-commands.json'.
            (let ((kept (romacs-agent-service--kept "u live")))
              (should kept)
              (should (equal (car kept) "d1"))
              (should (equal (gethash "state" (romacs-agent-service--kept-result (cddr kept))) "applied"))
              (should-not (romacs-agent-service--kept "u stale"))
              (should (file-exists-p (romacs-agent-service--commands-file))))
            ;; Reloading never touches SQLite again.
            (clrhash romacs-agent-service--commands)
            (setq romacs-agent-service--commands-root nil)
            (cl-letf (((symbol-function 'sqlite-open) (lambda (&rest _) (error "SQLite must not be re-opened"))))
              (should (equal (car (romacs-agent-service--kept "u live")) "d1")))
            ;; Legacy SQLite `commands' table was left untouched.
            (let ((db (sqlite-open db-file t)))
              (unwind-protect
                  (should (= (caar (sqlite-select db "select count(*) from commands")) 2))
                (sqlite-close db))))
        (romacs-agent-store--release-owner)
        (delete-directory root t)))))

(ert-deftest romacs-agent-service-unreadable-legacy-commands-refuse-and-retry ()
  ;; S5B-03: if legacy `sessions.sqlite' cannot be read, commands stay unloaded,
  ;; admission refuses without running the effect, and migration retries once readable.
  (skip-unless (and (fboundp 'sqlite-available-p) (sqlite-available-p)
                    (fboundp 'set-file-modes) (not (eql (user-uid) 0))))
  (let* ((root (file-name-as-directory (make-temp-file "rsv-cmds-unr-" t)))
         (romacs-agent-service--commands (make-hash-table :test #'equal))
         (romacs-agent-service--commands-json (make-hash-table :test #'equal))
         (romacs-agent-service--commands-root nil)
         (romacs-agent-service--commands-empty nil)
         (romacs-agent-store--db nil)
         (rpc (romacs-agent-rpc-make nil (romacs-agent-service--peer-make
                                          :instance "r" :identity (romacs-agent-rpc-object "login" "u"))))
         (params (romacs-agent-rpc-object "cid" "c1" "cwd" "/x"))
         (key (concat (romacs-agent-service--peer-key (romacs-agent-rpc-data rpc)) " c1"))
         (digest (car (romacs-agent-service--command-digests "agents/start" params)))
         (runs 0))
    (cl-letf (((symbol-function 'romacs-agent--state-root) (lambda () root)))
      (unwind-protect
          (let* ((db-file (romacs-agent-store--file))
                 (db (sqlite-open db-file))
                 (call (lambda ()
                         (let* ((reply (romacs-agent-service--command
                                        rpc "agents/start" params
                                        (lambda () (cl-incf runs) (romacs-agent-rpc-object "state" "new"))))
                                (out nil))
                           (if (functionp reply) (progn (funcall reply (lambda (v) (setq out v))) out) reply)))))
            (unwind-protect
                (progn
                  (sqlite-execute db "create table commands (key text primary key, digest text not null, outcome text not null, at real not null)")
                  (sqlite-execute db "insert into commands values (?, ?, ?, ?)"
                                  (list key digest "{\"state\":\"running\",\"id\":\"old-host\"}" (float-time))))
              (sqlite-close db))
            (set-file-modes db-file #o000)
            (unwind-protect
                (let ((refused (funcall call)))
                  (should (eq (car refused) 'error))
                  (should (= (nth 1 refused) -32603))
                  (should (= runs 0))
                  (should-not romacs-agent-service--commands-root)
                  (should-not (file-exists-p (romacs-agent-service--commands-file))))
              (set-file-modes db-file #o600))
            ;; Once readable again, legacy migration retries and replays the old outcome.
            (let ((replayed (funcall call)))
              (should (equal (gethash "id" replayed) "old-host"))
              (should (= runs 0))
              (should (file-exists-p (romacs-agent-service--commands-file)))))
        (romacs-agent-store--release-owner)
        (delete-directory root t)))))

(ert-deftest romacs-agent-service-stop-keeps-owner-lock-until-exit ()
  ;; S5B-08: once acquired, `STATE-ROOT/owner.lock' stays held across
  ;; `romacs-agent-service-stop' until process exit.
  (let* ((root (file-name-as-directory (make-temp-file "rsv-stop-lock-" t)))
         (socket (expand-file-name "service/s.sock" root))
         (romacs-agent-service--listeners nil)
         (romacs-agent-service--commands-root nil))
    (cl-letf (((symbol-function 'romacs-agent--state-root) (lambda () root))
              ((symbol-function 'romacs-agent--runtime-root) (lambda () root)))
      (unwind-protect
          (progn
            (romacs-agent-service-start socket)
            (should (romacs--agent-owner-lock root 'held))
            (romacs-agent-service-stop)
            (should (romacs--agent-owner-lock root 'held)))
        (romacs-agent-service-stop)
        (romacs-agent-store--release-owner)
        (delete-directory root t)))))

(ert-deftest romacs-agent-service-history-reads-plain-journal ()
  ;; A session whose records live only in `journal.jsonl' (never imported to
  ;; SQLite) serves tail turns, earlier pages, and mid-turn `after' catch-up.
  (let* ((root (romacs-test-socket-directory "rsv-journal"))
         (socket (expand-file-name "s.sock" root))
         (process-environment (append (list (concat "XDG_STATE_HOME=" root "/state")
                                            (concat "XDG_RUNTIME_DIR=" root "/run"))
                                      process-environment))
         (romacs-agent--sessions (make-hash-table :test #'equal))
         (romacs-agent--launched (make-hash-table :test #'equal))
         (romacs-agent--held-notes (make-hash-table :test #'equal))
         (romacs-agent-store--db nil)
         (romacs-agent-event-functions nil)
         (id "e7e70000-2222-4333-8444-555566667790")
         (dir (expand-file-name id (romacs-agent--state-root))))
    (unwind-protect
        (progn
          (make-directory dir t)
          (romacs-agent--write-json (expand-file-name "manifest.json" dir)
                                    (romacs-mcp--object "id" id "harness" "claude" "provider" "claude" "cwd" root
                                                        "title" "journal-only" "titleAuto" :false "argv" []
                                                        "options" (romacs-mcp--object)))
          (let ((coding-system-for-write 'utf-8-unix))
            (write-region (concat (romacs-agent-service-tests--line 1 "note" (romacs-mcp--object "type" "run"))
                                  (romacs-agent-service-tests--turn 2 1) (romacs-agent-service-tests--turn 8 2)
                                  (romacs-agent-service-tests--turn 14 3))
                          nil (expand-file-name "journal.jsonl" dir) nil 'silent))
          (romacs-agent--load dir)
          (let ((session (romacs-agent-get id)))
            (should-not (romacs-agent-events-p session))
            (should (= (romacs-agent-service--last-seq session) 19))
            (romacs-agent-service-start socket)
            (cl-macrolet ((wait (form) `(let ((deadline (+ (float-time) 5)))
                                          (while (and (not ,form) (< (float-time) deadline))
                                            (accept-process-output nil 0.02))
                                          ,form)))
              (let ((client (romacs-agent-client-connect socket))
                    (live (romacs-agent-service-tests--live session)))
                (should (wait (romacs-agent-client-revision client)))
                (should (equal (car (romacs-agent-service-tests--history
                                     client id (romacs-agent-rpc-object "upto" 19 "turns" 10)))
                               live))
                ;; Last turn reports `from' for earlier paging.
                (let ((answer nil))
                  (romacs-agent-client-history client id (romacs-agent-rpc-object "upto" 19 "turns" 1)
                                               (lambda (r) (setq answer r)))
                  (should (wait answer))
                  (should (equal (nth 3 answer) 14))
                  (should (equal (mapcar (lambda (u) (cons (gethash "seq" u) (json-serialize (gethash "events" u))))
                                         (car answer))
                                 (seq-filter (lambda (u) (>= (car u) 14)) live))))
                ;; Mid-turn catch-up folds from turn start without duplicating text.
                (let ((after (car (romacs-agent-service-tests--history
                                   client id (romacs-agent-rpc-object "upto" 19 "after" 10)))))
                  (should (equal after (seq-filter (lambda (u) (> (car u) 10)) live)))
                  (should-not (string-search "answer 2" (cdr (assoc 12 after)))))
                ;; Too far behind triggers reset.
                (let ((romacs-agent-service--catch-up 5))
                  (should (cdr (romacs-agent-service-tests--history
                                client id (romacs-agent-rpc-object "upto" 19 "after" 2)))))))))
      (romacs-agent-service-stop)
      (when (cdr romacs-agent-store--db) (ignore-errors (sqlite-close (cdr romacs-agent-store--db))))
      (delete-directory root t))))

(defun romacs-agent-service-tests--claude-log-turn (n)
  "Two Claude transcript JSONL lines for turn N."
  (concat (json-serialize
           (romacs-mcp--object "type" "user" "uuid" (format "u%d" n) "timestamp" "2026-12-06T10:00:00Z"
                               "message" (romacs-mcp--object "role" "user" "content" (format "prompt %d" n))))
          "\n"
          (json-serialize
           (romacs-mcp--object "type" "assistant" "uuid" (format "a%d" n) "timestamp" "2026-12-06T10:00:01Z"
                               "message" (romacs-mcp--object "id" (format "m%d" n) "role" "assistant"
                                                             "content" (vector (romacs-mcp--object "type" "text"
                                                                                                   "text" (format "reply %d" n))))))
          "\n"))

(ert-deftest romacs-agent-service-history-reads-native-transcript-and-earlier ()
  ;; A Claude session with no journal.jsonl and no SQLite rows serves its
  ;; native transcript and supports stateless `earlier' paging via negative seqs.
  (let* ((root (romacs-test-socket-directory "rsv-transcript"))
         (socket (expand-file-name "s.sock" root))
         (process-environment (append (list (concat "XDG_STATE_HOME=" root "/state")
                                            (concat "XDG_RUNTIME_DIR=" root "/run"))
                                      process-environment))
         (romacs-agent--sessions (make-hash-table :test #'equal))
         (romacs-agent--launched (make-hash-table :test #'equal))
         (romacs-agent--held-notes (make-hash-table :test #'equal))
         (romacs-agent-store--db nil)
         (romacs-agent-event-functions nil)
         (id "e7e70000-2222-4333-8444-555566667791")
         (dir (expand-file-name id (romacs-agent--state-root)))
         (log-file (expand-file-name "native.jsonl" root)))
    (unwind-protect
        (progn
          (make-directory dir t)
          (romacs-agent--write-json (expand-file-name "manifest.json" dir)
                                    (romacs-mcp--object "id" id "harness" "claude" "provider" "claude" "cwd" root
                                                        "title" "transcript" "titleAuto" :false "argv" []
                                                        "options" (romacs-mcp--object)))
          (romacs-agent--write-json (expand-file-name "status.json" dir)
                                    (romacs-mcp--object "seq" 500 "state" "idle" "hostRun" "run-t"))
          (let ((coding-system-for-write 'utf-8-unix))
            (write-region (concat (romacs-agent-service-tests--claude-log-turn 1)
                                  (romacs-agent-service-tests--claude-log-turn 2)
                                  (romacs-agent-service-tests--claude-log-turn 3))
                          nil log-file nil 'silent))
          (romacs-agent--load dir)
          (let ((session (romacs-agent-get id)))
            (should-not (romacs-agent-events-p session))
            (should (= (romacs-agent-service--last-seq session) 500))
            (cl-letf (((symbol-function 'romacs-agent-history-segment-plan)
                       (lambda (_s &optional _live) (list (list :kind 'paged :harness 'claude :paths (list log-file))))))
              (let ((romacs-agent-history-page '(2 262144 4194304)))
                (romacs-agent-service-start socket)
                (cl-macrolet ((wait (form) `(let ((deadline (+ (float-time) 5)))
                                              (while (and (not ,form) (< (float-time) deadline))
                                                (accept-process-output nil 0.02))
                                              ,form)))
                  (let ((client (romacs-agent-client-connect socket))
                        (all-text "") (upto 500) (pages 0) (from t))
                    (should (wait (romacs-agent-client-revision client)))
                    (while (and from (< pages 5))
                      (let ((answer nil))
                        (romacs-agent-client-history client id (romacs-agent-rpc-object "upto" upto "turns" 3)
                                                     (lambda (r) (setq answer r)))
                        (should (wait answer))
                        (should-not (nth 2 answer))
                        (should (car answer))
                        (setq pages (1+ pages)
                              from (nth 3 answer)
                              all-text (concat (mapconcat (lambda (u) (json-serialize (gethash "events" u))) (car answer) "\n")
                                               "\n" all-text))
                        (when from
                          (should (< from 0))
                          (should (= (gethash "seq" (car (car answer))) from))
                          (setq upto (1- from)))))
                    (should (null from))
                    (should (>= pages 2))
                    (should (string-search "prompt 1" all-text))
                    (should (string-search "reply 3" all-text))
                    ;; Non-live transcript `after' triggers reset.
                    (should (cdr (romacs-agent-service-tests--history
                                  client id (romacs-agent-rpc-object "upto" 500 "after" 490))))))))))
      (romacs-agent-service-stop)
      (when (cdr romacs-agent-store--db) (ignore-errors (sqlite-close (cdr romacs-agent-store--db))))
      (delete-directory root t))))

(ert-deftest romacs-agent-service-history-reads-live-ring-and-bounded-transcript ()
  ;; A live ring host combines transcript bytes up to `logEnd' with in-flight
  ;; ring records without overlap, and catches up from the ring when covered.
  (let* ((root (romacs-test-socket-directory "rsv-ring"))
         (socket (expand-file-name "s.sock" root))
         (process-environment (append (list (concat "XDG_STATE_HOME=" root "/state")
                                            (concat "XDG_RUNTIME_DIR=" root "/run"))
                                      process-environment))
         (romacs-agent--sessions (make-hash-table :test #'equal))
         (romacs-agent--launched (make-hash-table :test #'equal))
         (romacs-agent--held-notes (make-hash-table :test #'equal))
         (romacs-agent-store--db nil)
         (romacs-agent-event-functions nil)
         (id "e7e70000-2222-4333-8444-555566667792")
         (dir (expand-file-name id (romacs-agent--state-root)))
         (log-file (expand-file-name "native.jsonl" root))
         (turn1 (romacs-agent-service-tests--claude-log-turn 1))
         (turn2 (romacs-agent-service-tests--claude-log-turn 2))
         (ring-lines (split-string (romacs-agent-service-tests--turn 501 2) "\n" t))
         (ring-records (mapcar (lambda (l) (json-parse-string l :object-type 'hash-table :null-object :null :false-object :false))
                               ring-lines)))
    (unwind-protect
        (progn
          (make-directory dir t)
          (romacs-agent--write-json (expand-file-name "manifest.json" dir)
                                    (romacs-mcp--object "id" id "harness" "claude" "provider" "claude" "cwd" root
                                                        "title" "ring" "titleAuto" :false "argv" []
                                                        "options" (romacs-mcp--object)))
          (romacs-agent--write-json (expand-file-name "status.json" dir)
                                    (romacs-mcp--object "seq" 506 "state" "running" "hostRun" "run-r"))
          (let ((coding-system-for-write 'utf-8-unix))
            (write-region (concat turn1 turn2) nil log-file nil 'silent))
          (romacs-agent--load dir)
          (let ((session (romacs-agent-get id))
                (snap (list :meta (romacs-mcp--object "seq" 506 "state" "running"
                                                      "logPath" log-file "logEnd" (string-bytes turn1))
                            :records ring-records)))
            (cl-letf (((symbol-function 'romacs-agent--live-host-p) (lambda (_) t))
                      ((symbol-function 'romacs-agent--ring-host-p) (lambda (_) t))
                      ((symbol-function 'romacs-agent--fetch-ring) (lambda (_) snap))
                      ((symbol-function 'romacs-agent-history-segment-plan)
                       (lambda (_s &optional _live) (list (list :kind 'paged :harness 'claude :paths (list log-file))))))
              (romacs-agent-service-start socket)
              (cl-macrolet ((wait (form) `(let ((deadline (+ (float-time) 5)))
                                            (while (and (not ,form) (< (float-time) deadline))
                                              (accept-process-output nil 0.02))
                                            ,form)))
                (let ((client (romacs-agent-client-connect socket)))
                  (should (wait (romacs-agent-client-revision client)))
                  ;; Initial open: turn 1 from bounded transcript + turn 2 from ring (not duplicated from turn2).
                  (let* ((res (romacs-agent-service-tests--history client id (romacs-agent-rpc-object "upto" 506 "turns" 3)))
                         (joined (mapconcat #'cdr (car res) "\n")))
                    (should-not (cdr res))
                    (should (string-search "prompt 1" joined))
                    (should (string-search "question 2" joined))
                    (should-not (string-search "prompt 2" joined)))
                  ;; Catch-up covered by the ring replays only records > after.
                  (let ((res (romacs-agent-service-tests--history client id (romacs-agent-rpc-object "upto" 506 "after" 503))))
                    (should-not (cdr res))
                    (should (equal (mapcar #'car (car res)) '(504 505 506))))
                  ;; Catch-up before ring start resets.
                  (let ((res (romacs-agent-service-tests--history client id (romacs-agent-rpc-object "upto" 506 "after" 400))))
                    (should (cdr res))))))))
      (romacs-agent-service-stop)
      (when (cdr romacs-agent-store--db) (ignore-errors (sqlite-close (cdr romacs-agent-store--db))))
      (delete-directory root t))))

(ert-deftest romacs-agent-service-rename-updates-row-and-rejects-blank ()
  ;; `agents/rename' renames a known session, refreshes its row, answers
  ;; unknown for a missing id, and refuses blank titles with bad-params.
  (romacs-agent-service-tests--with-stored
    (romacs-agent-service-start socket)
    (let ((client (romacs-agent-client-connect socket)))
      (should (wait (romacs-agent-client-revision client)))
      (let ((reply nil) (err nil))
        (romacs-agent-client-request
         client "agents/rename" (romacs-agent-rpc-object "cid" "r1" "id" id "title" "  Clean Title  ")
         (lambda (r e) (setq reply r err e)))
        (should (wait (or reply err)))
        (should-not err)
        (should (equal (gethash "state" reply) "applied"))
        (should (equal (romacs-agent-title session) "Clean Title"))
        (should-not (romacs-agent-title-auto session))
        (should (wait (equal (gethash "title" (gethash id (romacs-agent-client-rows client))) "Clean Title"))))
      (let ((reply nil))
        (romacs-agent-client-request
         client "agents/rename" (romacs-agent-rpc-object "cid" "r2" "id" "missing-id" "title" "Nope")
         (lambda (r _e) (setq reply r)))
        (should (wait reply))
        (should (equal (gethash "state" reply) "unknown")))
      (let ((err nil))
        (romacs-agent-client-request
         client "agents/rename" (romacs-agent-rpc-object "cid" "r3" "id" id "title" "   ")
         (lambda (_r e) (setq err e)))
        (should (wait err))
        (should (equal (gethash "kind" (gethash "data" err)) "bad-params"))))))

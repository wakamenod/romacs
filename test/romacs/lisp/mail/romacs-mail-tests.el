;;; romacs-mail-tests.el --- Tests for built-in Romacs mail UI -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; Unit and integration tests for `romacs-mail*.el': pure account expansion,
;; defaults, SQLite list paging via `romacs-rows-sql', GNU message reply/forward,
;; CRLF/cached crypto decoding, reconnect resilience, and async spool send.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'romacs-agent-rpc)
(require 'romacs-defaults)
(require 'romacs-mail)
(require 'romacs-mail-home)
(require 'romacs-mail-search)
(require 'romacs-mail-show)
(require 'romacs-mail-html)
(require 'romacs-mail-tree)
(require 'romacs-mail-send)

(declare-function sqlite-open "sqlite.c")
(declare-function sqlite-execute "sqlite.c")
(declare-function sqlite-close "sqlite.c")

(defvar hl-line-overlay)

;;; Pure account expansion tests

(ert-deftest romacs-mail-account-expansion-defaults-and-tls ()
  (let* ((entry '("Work" :address "me@example.org" :name "Me"
                  :imap "imap.example.org" :smtp "smtp.example.org:587"
                  :maildir "~/Mail/Work" :sync two-way))
         (wire (romacs-mail--expand-account entry "~/Mail"))
         (smtp (gethash "smtp" wire))
         (imap (gethash "imap" wire)))
    (should (equal (gethash "name" wire) "Work"))
    (should (equal (gethash "address" wire) "me@example.org"))
    (should (equal (gethash "display" wire) "Me"))
    (should (equal (gethash "maildir" wire) "Work"))
    (should (equal (gethash "sent" wire) "Sent"))
    (should (equal (gethash "host" smtp) "smtp.example.org"))
    (should (eql (gethash "port" smtp) 587))
    (should (equal (gethash "tls" smtp) "starttls"))
    (should (equal (gethash "user" smtp) "me@example.org"))
    (should (eq (gethash "pass" smtp) :null))
    (should (equal (gethash "host" imap) "imap.example.org"))
    (should (eql (gethash "port" imap) 993))
    (should (equal (gethash "tls" imap) "tls"))
    (should (equal (gethash "user" imap) "me@example.org"))
    (should (eq (gethash "pass" imap) :null))
    (should (equal (gethash "sync" imap) "two-way"))
    (should (equal (gethash "folders" imap) [["*" :null]]))
    (should (equal (gethash "idle" imap) "INBOX"))))

(ert-deftest romacs-mail-account-expansion-gmail-and-folders ()
  (let* ((gmail (romacs-mail--expand-account
                 '("Gmail" :address "u@example.com" :name "User"
                   :provider gmail :pass "mail/gmail")
                 "~/Mail"))
         (g-imap (gethash "imap" gmail))
         (g-smtp (gethash "smtp" gmail))
         (domain (romacs-mail--expand-account
                  '("Domain" :address "u@example.org" :name "User"
                    :imap "imap.example.org:993" :smtp "smtp.example.org"
                    :sync pull :folders ("INBOX" ("Sent" . pull-push)))
                  "~/Mail"))
         (d-imap (gethash "imap" domain))
         (archive (romacs-mail--expand-account
                   '("Archive" :address "old@example.org")
                   "~/Mail")))
    (should (equal (gethash "maildir" gmail) "Gmail"))
    (should (equal (gethash "sent" gmail) "[Gmail]/Sent Mail"))
    (should (equal (gethash "host" g-imap) "imap.gmail.com"))
    (should (eql (gethash "port" g-imap) 993))
    (should (equal (gethash "tls" g-imap) "tls"))
    (should (equal (gethash "pass" g-imap) "mail/gmail"))
    (should (equal (gethash "host" g-smtp) "smtp.gmail.com"))
    (should (eql (gethash "port" g-smtp) 465))
    (should (equal (gethash "tls" g-smtp) "tls"))
    (should (equal (gethash "sync" d-imap) "pull"))
    (should (equal (gethash "folders" d-imap) [["INBOX" :null] ["Sent" "pull-push"]]))
    (should (eq (gethash "imap" archive) :null))
    (should (eq (gethash "smtp" archive) :null))))

(ert-deftest romacs-mail-account-replaces-by-name ()
  (let ((romacs-mail-accounts nil)
        (romacs-mail--conn nil))
    (romacs-mail-account "Work" :address "a@example.org" :name "A")
    (romacs-mail-account "Home" :address "b@example.org" :name "B")
    (romacs-mail-account "Work" :address "a2@example.org" :name "A2")
    (should (= (length romacs-mail-accounts) 2))
    (should (equal (mapcar #'car romacs-mail-accounts) '("Work" "Home")))
    (should (equal (plist-get (cdr (assoc "Work" romacs-mail-accounts)) :address)
                   "a2@example.org"))))

;;; Pure formatting, date context, and GNU message reply/forward tests

(ert-deftest romacs-mail-date-context-and-formatting ()
  (let* ((now 1764936000)
         (ctx (romacs-mail-date-context now)))
    (should (equal (romacs-mail-relative-date now ctx)
                   (format-time-string "%H:%M" (seconds-to-time now))))
    (should (equal (romacs-mail-relative-date (- now 86400) ctx) "Yesterday"))
    (should (equal (romacs-mail-relative-date (- now (* 400 86400)) ctx)
                   (format-time-string "%Y-%m-%d" (seconds-to-time (- now (* 400 86400))))))
    (should (eq (romacs-mail-tag-face "inbox") 'romacs-mail-tag-inbox))
    (should (eq (romacs-mail-tag-face "custom-x") (romacs-mail-tag-face "custom-x")))
    (should (string-match-p "A" (substring-no-properties (romacs-mail-sender-chip "Alice <alice@example.com>"))))
    (should (eq (lookup-key romacs-mail-home-mode-map "?") #'romacs-mail-home-help))
    (should (eq (lookup-key romacs-mail-search-mode-map "?") #'romacs-mail-search-help))
    (should (eq (lookup-key romacs-mail-show-mode-map "?") #'romacs-mail-show-help))))

(ert-deftest romacs-mail-reply-and-forward-via-message-el ()
  (let* ((tmp (make-temp-file "rmail-rf-" t))
         (eml (expand-file-name "orig.eml" tmp))
         (body-file (expand-file-name "big.txt" tmp))
         (romacs-mail-accounts '(("Work" :address "work@example.org" :name "Work User")
                                 ("Home" :address "home@example.net" :name "Home User"))))
    (unwind-protect
        (save-window-excursion
          (with-temp-file body-file
            (insert "Body from body_file with quote."))
          (with-temp-file eml
            (insert "Delivered-To: alias@example.org\r\n"
                    "Delivered-To: home@example.net\r\n"
                    "From: \"Doe, Alice\" <alice@example.com>\r\n"
                    "Reply-To: reply@example.com\r\n"
                    "To: Home User <home@example.net>, \"Smith, Bob\" <bob@example.com>\r\n"
                    "Cc: Carol <carol@example.com>\r\n"
                    "Subject: =?UTF-8?Q?Caf=C3=A9_Notes?=\r\n"
                    "Message-ID: <msg-1@example.com>\r\n"
                    "References: <root@example.com>\r\n\r\n"
                    "Raw undecoded body.\r\n"))
          (let ((msg (romacs-agent-rpc-object
                      "id" 42 "path" eml "body" :null "body_file" body-file
                      "encrypted" :false "signed" :false)))
            ;; Wide reply: picks Home account (2nd Delivered-To), obeys Reply-To,
            ;; keeps quoted comma name, decodes RFC 2047, cites body_file.
            (romacs-mail-reply msg t)
            (let ((reply-buf (current-buffer)))
              (unwind-protect
                  (progn
                    (should (eq message-send-mail-function #'romacs-mail-send-it))
                    (should (string-match-p "home@example\\.net" (message-fetch-field "from")))
                    (should (string-match-p "reply@example\\.com" (message-fetch-field "to")))
                    (should (string-match-p "bob@example\\.com" (or (message-fetch-field "cc") "")))
                    (should-not (string-match-p "home@example\\.net" (or (message-fetch-field "cc") "")))
                    (should (string-match-p "Café Notes" (message-fetch-field "subject")))
                    (should (string-match-p "Body from body_file with quote\\." (buffer-string))))
                (let ((kill-buffer-query-functions nil)) (kill-buffer reply-buf))))
            ;; Forward: decodes RFC 2047 subject and includes body_file text (never :null).
            (romacs-mail-forward msg)
            (let ((fwd-buf (current-buffer)))
              (unwind-protect
                  (progn
                    (should (string-match-p "Café Notes" (message-fetch-field "subject")))
                    (should (string-match-p "Body from body_file with quote\\." (buffer-string)))
                    (should-not (string-match-p ":null" (buffer-string))))
                (let ((kill-buffer-query-functions nil)) (kill-buffer fwd-buf))))))
      (delete-directory tmp t))))

(ert-deftest romacs-mail-defaults-bind-cx-m-and-agent ()
  (let ((was romacs-defaults-mode)
        (orig-key (lookup-key ctl-x-map "m")))
    (mapc #'custom-reevaluate-setting romacs-defaults--session-options)
    (unwind-protect
        (progn
          (define-key ctl-x-map "m" 'compose-mail)
          (romacs-defaults-mode 1)
          (should (eq (lookup-key ctl-x-map "m") #'romacs-mail))
          (should (eq read-mail-command 'romacs-mail))
          (should (eq mail-user-agent 'romacs-mail-user-agent))
          (romacs-defaults-mode -1)
          (should (eq (lookup-key ctl-x-map "m") 'compose-mail)))
      (define-key ctl-x-map "m" orig-key)
      (when was (romacs-defaults-mode 1)))))

;;; Crypto CRLF, HTML rendering, EPG badge status, and caching tests

(ert-deftest romacs-mail-show-crypto-crlf-cache-and-sig-badge ()
  (let* ((tmp (make-temp-file "rmail-crypto-" t))
         (eml (expand-file-name "signed.eml" tmp))
         (dissect-calls 0)
         (saw-cr nil))
    (unwind-protect
        (progn
          (with-temp-file eml
            (set-buffer-multibyte nil)
            (insert "From: Alice <alice@example.org>\r\n"
                    "Content-Type: multipart/signed; boundary=\"bnd\"\r\n\r\n"
                    "--bnd\r\nContent-Type: text/html\r\n\r\n"
                    "<p>Hello <b>crypto</b></p>\r\n--bnd--\r\n"))
          (cl-letf (((symbol-function 'mm-dissect-buffer)
                     (lambda (&rest _)
                       (setq dissect-calls (1+ dissect-calls))
                       (when (save-excursion (goto-char (point-min)) (search-forward "\r" nil t))
                         (setq saw-cr t))
                       (let ((b (generate-new-buffer " *part*"))
                             (ctl (propertize "multipart/signed" 'gnus-info "Good signature")))
                         (with-current-buffer b (insert "<p>Hello <b>crypto</b></p>"))
                         (list ctl (list b '("text/html") nil nil nil nil nil nil)))))
                    ((symbol-function 'mm-destroy-parts)
                     (lambda (h)
                       (when (and (listp h) (listp (cadr h)) (buffer-live-p (car (cadr h))))
                         (kill-buffer (car (cadr h)))))))
            (with-temp-buffer
              (romacs-mail-show-mode)
              (let* ((msg (romacs-agent-rpc-object
                           "id" 99 "from" "Alice <alice@example.org>" "to" "me@example.org"
                           "subject" "Signed" "date" 1764900100 "tags" ["inbox"]
                           "path" eml "body" "" "body_file" :null
                           "encrypted" :false "signed" t "attachments" [])))
                (setq romacs-mail-show--thread-id 9
                      romacs-mail-show--messages (list msg)
                      romacs-mail-show--expanded (romacs-mail-show--initial-expanded (list msg)))
                (romacs-mail-show--render)
                (should-not saw-cr)
                (should (= dissect-calls 1))
                (should (string-match-p "Hello crypto" (buffer-string)))
                (should-not (string-match-p "<b>" (buffer-string)))
                ;; T2: compact inline sig badge (no full-width diagnostic line), full info in help-echo.
                (should (string-match-p "signed" (buffer-string)))
                (should-not (string-match-p "Signature:" (buffer-string)))
                (let ((echo-pos (text-property-not-all (point-min) (point-max) 'help-echo nil)))
                  (should echo-pos)
                  (should (string-match-p "Good signature" (get-text-property echo-pos 'help-echo))))
                ;; Toggling TAB twice uses cache and never re-runs mm-dissect-buffer/gpg.
                (romacs-mail-show-toggle)
                (romacs-mail-show-toggle)
                (should (= dissect-calls 1)))))
          ;; Verify badge face classification: neutral when unknown, success on good, error on bad.
          (should (eq (romacs-mail-show--sig-face 'unknown) 'romacs-mail-muted))
          (should (eq (romacs-mail-show--sig-face 'good) 'success))
          (should (eq (romacs-mail-show--sig-face 'bad) 'error))
          (should (eq (romacs-mail-show--classify-sig t "Good") 'bad))
          (should (eq (romacs-mail-show--classify-sig nil "Bad signature") 'bad))
          (should (eq (romacs-mail-show--classify-sig nil "Good signature") 'good))
          (should (eq (romacs-mail-show--classify-sig nil nil) 'unknown)))
      (delete-directory tmp t))))

;;; Fake daemon + SQLite fixture harness

(defun romacs-mail-tests--make-db (path)
  "Create a fixture SQLite index at PATH matching doc/mail-protocol.org."
  (let ((db (sqlite-open path)))
    (unwind-protect
        (progn
          (sqlite-execute db "pragma journal_mode=WAL")
          (sqlite-execute
           db
           "create table threads (
              id integer primary key,
              newest integer not null,
              subject text not null,
              authors text not null,
              total integer not null,
              unread integer not null,
              tags text not null,
              attach integer not null)")
          (sqlite-execute db "create index threads_newest on threads (newest desc, id asc)")
          (sqlite-execute db "insert into threads values (1, 1764900300, 'Alpha Subject', 'Alice', 2, 1, 'inbox unread', 1)")
          (sqlite-execute db "insert into threads values (2, 1764900200, 'Beta Subject', 'Bob', 1, 0, 'inbox flagged', 0)")
          (sqlite-execute db "insert into threads values (3, 1764900100, 'Gamma Archive', 'Carol', 3, 0, 'archived', 0)"))
      (sqlite-close db))))

(defun romacs-mail-tests--wait (pred &optional timeout)
  "Pump process output until PRED returns non-nil or TIMEOUT seconds elapse."
  (let ((deadline (+ (float-time) (or timeout 3.0))))
    (while (and (not (funcall pred)) (< (float-time) deadline))
      (accept-process-output nil 0.02)))
  (funcall pred))

(defvar romacs-mail-tests--capabilities
  ["search" "count" "show" "part" "tag" "send" "sync" "status" "configure"]
  "What the fake daemon's hello says it serves.")

(defmacro romacs-mail-tests--with-daemon (handler &rest body)
  "Run BODY against a local fake daemon whose request handler is HANDLER.
Binds `fake-db', `fake-requests', `fake-peer', `fake-send-event',
and `fake-toasts'."
  (declare (indent 1) (debug t))
  `(let* ((runtime (make-temp-file "rmail" t))
          (svc-dir (expand-file-name "romacs/services" runtime))
          (sock (expand-file-name "mail.sock" svc-dir))
          (fake-db (expand-file-name "index.sqlite" runtime))
          (fake-requests nil)
          (fake-peer nil)
          (fake-toasts nil)
          (fake-server nil)
          (process-environment (cons (concat "XDG_RUNTIME_DIR=" runtime) process-environment))
          (romacs-mail-accounts '(("Work" :address "me@example.org" :name "Me"
                                   :imap "imap.example.org" :smtp "smtp.example.org:587")))
          (romacs-mail--status nil)
          (romacs-mail--conn nil)
          (romacs-mail--was-connected nil)
          (romacs-mail--reconnect-timer nil)
          (romacs-mail-send--last-failed nil))
     (make-directory svc-dir t)
     (romacs-mail-tests--make-db fake-db)
     (cl-letf (((symbol-function 'romacs-layer-notify)
                (lambda (text &optional kind) (push (cons text kind) fake-toasts))))
       (unwind-protect
           (progn
             (setq fake-server
                   (make-network-process
                    :name "fake-mail-daemon" :server t :family 'local :service sock
                    :noquery t :coding 'no-conversion
                    :log (lambda (_srv peer _msg)
                           (let ((rpc (romacs-agent-rpc-make peer)))
                             (process-put peer 'rpc rpc)
                             (setq fake-peer rpc)
                             (set-process-filter
                              peer
                              (lambda (p chunk)
                                (let* ((r (process-get p 'rpc))
                                       (lines (romacs-agent-rpc-lines r chunk)))
                                  (when (listp lines)
                                    (dolist (line lines)
                                      (when-let* ((msg (romacs-agent-rpc-parse line)))
                                        (let ((id (gethash "id" msg))
                                              (method (gethash "method" msg))
                                              (params (gethash "params" msg)))
                                          (push (list method params id) fake-requests)
                                          (let ((reply (funcall ,handler method params id)))
                                            (when reply (romacs-agent-rpc-send r reply))))))))))
                             (romacs-agent-rpc-send
                              rpc
                              (romacs-agent-rpc-object
                               "hello" "romacs-mail" "version" [1 1]
                               "capabilities" romacs-mail-tests--capabilities
                               "max_line" 1048576 "index" fake-db))))))
             (cl-flet ((fake-send-event (method params)
                         (romacs-agent-rpc-send fake-peer (romacs-agent-rpc-notification method params))))
               (ignore #'fake-send-event)
               ,@body))
         (romacs-mail-disconnect)
         (when (and fake-peer (romacs-agent-rpc-live-p fake-peer))
           (romacs-agent-rpc-close fake-peer))
         (when (and fake-server (process-live-p fake-server))
           (delete-process fake-server))
         (dolist (b (buffer-list))
           (when (or (string-prefix-p "*romacs-mail" (buffer-name b))
                     (string-prefix-p "*Mail: " (buffer-name b))
                     (string-prefix-p "*Message: " (buffer-name b))
                     (string-prefix-p "*Mail HTML: " (buffer-name b))
                     (string-prefix-p "*unsent mail" (buffer-name b)))
             (let ((kill-buffer-query-functions nil)) (kill-buffer b))))
         (delete-directory runtime t)))))

(defun romacs-mail-tests--default-handler (method params id)
  "Standard fake daemon responder for METHOD, PARAMS, and ID."
  (pcase method
    ("configure" (romacs-agent-rpc-result id (romacs-agent-rpc-object)))
    ("status"
     (romacs-agent-rpc-result
      id (romacs-agent-rpc-object
          "accounts" (vector (romacs-agent-rpc-object "name" "Work" "state" "idle" "error" :null "last" 1764900300))
          "index" (romacs-agent-rpc-object "messages" 6 "threads" 3 "indexing" :null))))
    ("count"
     (let ((q (gethash "query" params)))
       (romacs-agent-rpc-result
        id (romacs-agent-rpc-object
            "count" (cond ((equal q "tag:inbox") 2)
                          ((equal q "tag:unread") 1)
                          ((equal q "*") 3)
                          (t 0))))))
    ("search"
     (let ((q (gethash "query" params)))
       (if (equal q "tag:inbox")
           (romacs-agent-rpc-result
            id (romacs-agent-rpc-object "from" "threads" "where" "tags like ?" "args" ["%inbox%"]))
         (romacs-agent-rpc-result
          id (romacs-agent-rpc-object "from" "threads" "where" :null "args" [])))))
    ("tag" (romacs-agent-rpc-result id (romacs-agent-rpc-object "messages" 1)))
    (_ (romacs-agent-rpc-result id (romacs-agent-rpc-object)))))

;;; Integration tests

(ert-deftest romacs-mail-home-starts-on-first-search-updates-in-place-and-guards-visibility ()
  (romacs-mail-tests--with-daemon #'romacs-mail-tests--default-handler
    (save-window-excursion
      (romacs-mail)
      (should (romacs-mail-tests--wait
               (lambda ()
                 (and (romacs-mail-connected-p)
                      (cl-some (lambda (r) (equal (car r) "configure")) fake-requests)
                      (with-current-buffer romacs-mail-home-buffer-name
                        (eql (gethash "tag:inbox" romacs-mail-home--counts) 2))))))
      (with-current-buffer romacs-mail-home-buffer-name
        ;; Point starts on the first saved search (Inbox).
        (should (equal (get-text-property (pos-bol) 'romacs-mail-search-query) "tag:inbox"))
        (should (string-match-p "3 threads" (buffer-string)))
        ;; H2: idle account has NO `romacs-working' element (steady check + relative ago).
        (let ((wid (list 'romacs-mail-home (current-buffer) "Work")))
          (should-not (romacs-working--element wid))
          ;; Push a live syncing status event: creates col-0 working thread.
          (fake-send-event
           "status"
           (romacs-agent-rpc-object
            "accounts" (vector (romacs-agent-rpc-object "name" "Work" "state" "syncing" "error" :null "last" 1764900300))
            "index" (romacs-agent-rpc-object "messages" 6 "threads" 3 "indexing" :null)))
          (should (romacs-mail-tests--wait
                   (lambda () (string-match-p "syncing" (buffer-string)))))
          (let* ((el (romacs-working--element wid))
                 (m (plist-get el :start)))
            (should (eq (nth 1 (plist-get el :kind)) 'running))
            ;; B2: syncing indicator starts at column 0 of its line.
            (save-excursion
              (goto-char m)
              (should (= (current-column) 0)))
            ;; Second syncing status updates in place without replacing working marker.
            (fake-send-event
             "status"
             (romacs-agent-rpc-object
              "accounts" (vector (romacs-agent-rpc-object "name" "Work" "state" "syncing" "error" :null "last" 1764900300))
              "index" (romacs-agent-rpc-object "messages" 6 "threads" 3 "indexing" :null)))
            (accept-process-output nil 0.05)
            (should (eq (plist-get (romacs-working--element wid) :start) m))))
        ;; Hide home buffer and send `changed': must NOT fire count RPCs while hidden.
        (let ((other (get-buffer-create "*scratch*"))
              (before-counts (cl-count-if (lambda (r) (equal (car r) "count")) fake-requests)))
          (set-window-buffer (selected-window) other)
          (fake-send-event "changed" (romacs-agent-rpc-object "threads" [1]))
          (accept-process-output nil 0.05)
          (should (= (cl-count-if (lambda (r) (equal (car r) "count")) fake-requests)
                     before-counts)))))))

(ert-deftest romacs-mail-search-pages-sqlite-tags-events-and-reconnect ()
  (romacs-mail-tests--with-daemon #'romacs-mail-tests--default-handler
    (save-window-excursion
      (romacs-mail-search "tag:inbox")
      (let ((buf (get-buffer "*romacs-mail-search: tag:inbox*")))
        (should buf)
        (should (romacs-mail-tests--wait
                 (lambda ()
                   (with-current-buffer buf
                     (and romacs-mail-search--source
                          (= (length (romacs-list-shown-rows)) 2))))))
        (with-current-buffer buf
          (should (= (plist-get (romacs-list-row) :id) 1))
          (should (string-match-p "Alpha Subject" (buffer-string)))
          (should (string-match-p "(2)" (buffer-string)))
          ;; Archive key sends `-inbox -unread +archived' on `thread:1'.
          (call-interactively #'romacs-mail-archive)
          (should (romacs-mail-tests--wait
                   (lambda ()
                     (cl-some (lambda (r)
                                (and (equal (car r) "tag")
                                     (equal (gethash "query" (cadr r)) "thread:1")
                                     (equal (gethash "add" (cadr r)) ["archived"])
                                     (equal (gethash "remove" (cadr r)) ["inbox" "unread"])))
                              fake-requests))))
          ;; Mutate fixture DB and push `changed' event -> row list updates.
          (let ((wdb (sqlite-open fake-db)))
            (unwind-protect
                (sqlite-execute wdb "update threads set tags = 'archived', unread = 0 where id = 1")
              (sqlite-close wdb)))
          (fake-send-event "changed" (romacs-agent-rpc-object "threads" [1]))
          (should (romacs-mail-tests--wait
                   (lambda ()
                     (with-current-buffer buf
                       (romacs-list-rows-redraw)
                       (= (length (romacs-list-shown-rows)) 1)))))
          (should (= (plist-get (romacs-list-row) :id) 2))
          ;; Push `arrived' event -> icon-prefixed toast fired.
          (fake-send-event "arrived" (romacs-agent-rpc-object "account" "Work" "folder" "Inbox" "count" 3 "threads" [9]))
          (should (romacs-mail-tests--wait
                   (lambda () (cl-some (lambda (x) (string-match-p "3 new in Inbox" (car x))) fake-toasts))))
          ;; Simulate unexpected daemon drop: SQLite stays open for live search buffer,
          ;; and reconnect timer fires and re-searches cleanly.
          (let ((search-count-before (cl-count-if (lambda (r) (equal (car r) "search")) fake-requests)))
            (romacs-agent-rpc-close fake-peer)
            (should (romacs-mail-tests--wait (lambda () romacs-mail--reconnect-timer)))
            ;; Live search buffer can still redraw from its SQLite handle without error.
            (romacs-list-rows-redraw)
            (should (= (length (romacs-list-shown-rows)) 1))
            ;; Fire reconnect timer -> reconnects and refreshes open search buffer.
            (timer-event-handler romacs-mail--reconnect-timer)
            (should (romacs-mail-tests--wait
                     (lambda ()
                       (and (romacs-mail-connected-p)
                            (> (cl-count-if (lambda (r) (equal (car r) "search")) fake-requests)
                               search-count-before)))))))))))

(ert-deftest romacs-mail-show-collapse-unread-changed-and-part ()
  (let* ((tmp-dir (make-temp-file "rmail-show" t))
         (body-file (expand-file-name "big.txt" tmp-dir))
         (att-file (expand-file-name "doc.txt" tmp-dir))
         (flagged nil))
    (unwind-protect
        (progn
          (with-temp-file body-file (insert "Loaded from body_file successfully."))
          (with-temp-file att-file (insert "Attachment content."))
          (romacs-mail-tests--with-daemon
              (lambda (method params id)
                (pcase method
                  ("show"
                   (romacs-agent-rpc-result
                    id (romacs-agent-rpc-object
                        "messages"
                        (vector
                         (romacs-agent-rpc-object
                          "id" 10 "message_id" "m10@example.org" "date" 1764900100
                          "from" "Alice <alice@example.org>" "to" "me@example.org" "cc" ""
                          "subject" "Thread Topic" "tags" (if flagged ["inbox" "flagged"] ["inbox"]) "path" ""
                          "body" "First collapsed body." "body_file" :null
                          "encrypted" :false "signed" :false "attachments" [])
                         (romacs-agent-rpc-object
                          "id" 11 "message_id" "m11@example.org" "date" 1764900200
                          "from" "Bob <bob@example.org>" "to" "me@example.org" "cc" ""
                          "subject" "Re: Thread Topic" "tags" ["inbox" "unread"] "path" ""
                          "body" :null "body_file" body-file
                          "encrypted" :false "signed" :false
                          "attachments" (vector (romacs-agent-rpc-object
                                                 "part" 2 "name" "doc.txt"
                                                 "type" "text/plain" "size" 19)))))))
                  ("part"
                   (romacs-agent-rpc-result id (romacs-agent-rpc-object "path" att-file)))
                  (_ (romacs-mail-tests--default-handler method params id))))
            (save-window-excursion
              (let ((romacs-mail-thread-view 'flat))
                (romacs-mail-show 1))
              (let ((buf (get-buffer "*romacs-mail-thread: 1*")))
                (should (romacs-mail-tests--wait
                         (lambda ()
                           (with-current-buffer buf
                             (= (length romacs-mail-show--messages) 2)))))
                ;; Unread removed automatically on open.
                (should (romacs-mail-tests--wait
                         (lambda ()
                           (cl-some (lambda (r)
                                      (and (equal (car r) "tag")
                                           (equal (gethash "query" (cadr r)) "thread:1")
                                           (equal (gethash "remove" (cadr r)) ["unread"])))
                                    fake-requests))))
                (with-current-buffer buf
                  ;; Msg 10 (read, non-last) is collapsed; msg 11 (unread, last) expanded with body_file.
                  (should-not (string-match-p "First collapsed body" (buffer-string)))
                  (should (string-match-p "Loaded from body_file successfully" (buffer-string)))
                  ;; `changed' event refreshes tags on the open thread buffer!
                  (setq flagged t)
                  (fake-send-event "changed" (romacs-agent-rpc-object "threads" [1]))
                  (should (romacs-mail-tests--wait
                           (lambda ()
                             (with-current-buffer buf
                               (string-match-p "flagged" (buffer-string))))))
                  ;; Toggle msg 10 expands it.
                  (goto-char (point-min))
                  (romacs-mail-show-toggle)
                  (should (string-match-p "First collapsed body" (buffer-string)))
                  ;; RET on attachment asks `part' and visits returned path.
                  (let ((pos (text-property-not-all (point-min) (point-max) 'romacs-mail-attachment nil)))
                    (should pos)
                    (goto-char pos)
                    (romacs-mail-show-open-or-toggle)
                    (should (romacs-mail-tests--wait
                             (lambda () (get-file-buffer att-file))))
                    (kill-buffer (get-file-buffer att-file))))))))
      (delete-directory tmp-dir t))))

(ert-deftest romacs-mail-send-captures-pre-encode-draft-and-resends ()
  (let ((send-replies nil))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (if (equal method "send")
              (progn
                (push (list id params) send-replies)
                nil)
            (romacs-mail-tests--default-handler method params id)))
      (save-window-excursion
        (romacs-mail-connect)
        (should (romacs-mail-tests--wait #'romacs-mail-connected-p))
        ;; 1. Full message-send-and-exit with a simulated signing hook:
        ;; failure reopens pre-encoding draft without MIME/signed wire noise.
        (romacs-mail-compose "dest@example.org" "Signed Draft")
        (message-goto-body)
        (insert "Original editable body.")
        (let ((message-confirm-send nil)
              (message-bogus-addresses nil))
          (add-hook 'message-send-hook
                    (lambda ()
                      (save-excursion
                        (message-goto-body)
                        (insert "SIMULATED-SIGNED-MARKER\n")))
                    0 t)
          (message-send-and-exit))
        (should (equal (caar fake-toasts) "Sending..."))
        (should (romacs-mail-tests--wait (lambda () send-replies)))
        (let* ((req (pop send-replies))
               (req-id (car req))
               (spool (gethash "path" (cadr req))))
          (should (file-readable-p spool))
          (let ((wire (with-temp-buffer (insert-file-contents spool) (buffer-string))))
            (should (string-match-p "SIMULATED-SIGNED-MARKER" wire))
            (should-not (string-match-p (regexp-quote mail-header-separator) wire)))
          ;; Fail the send -> reopens clean pre-encoding draft (no SIMULATED-SIGNED-MARKER!).
          (romacs-agent-rpc-send
           fake-peer
           (romacs-agent-rpc-error req-id -32000 "smtp" "550 Rejected"))
          (should (romacs-mail-tests--wait
                   (lambda ()
                     (and (cl-some (lambda (x) (and (equal (car x) "Send failed · draft kept")
                                                    (eq (cdr x) 'error)))
                                   fake-toasts)
                          (cl-some (lambda (b)
                                     (string-prefix-p "*romacs-mail-failed-draft*" (buffer-name b)))
                                   (buffer-list))))))
          (let ((draft (cl-find-if (lambda (b)
                                     (string-prefix-p "*romacs-mail-failed-draft*" (buffer-name b)))
                                   (buffer-list))))
            (should draft)
            (with-current-buffer draft
              (should (derived-mode-p 'message-mode))
              (should (string-match-p "Send failed: 550 Rejected" (or header-line-format "")))
              (should (string-match-p "Original editable body\\." (buffer-string)))
              (should-not (string-match-p "SIMULATED-SIGNED-MARKER" (buffer-string)))))
          ;; 2. Plain `romacs-mail-resend' retries the exact spooled wire file and toasts Sent.
          (romacs-mail-resend)
          (should (romacs-mail-tests--wait (lambda () send-replies)))
          (let* ((retry (pop send-replies))
                 (retry-id (car retry))
                 (retry-path (gethash "path" (cadr retry))))
            (should (equal retry-path spool))
            (romacs-agent-rpc-send
             fake-peer
             (romacs-agent-rpc-result retry-id (romacs-agent-rpc-object "message_id" "<sent-1@example.org>")))
            (should (romacs-mail-tests--wait
                     (lambda () (cl-some (lambda (x) (string-match-p "Sent" (car x))) fake-toasts))))))))))

(ert-deftest romacs-mail-test-materialized-search-refreshes-on-changed ()
  "Materialized search buffers re-run `search' with `replace' on `changed'."
  (let ((search-calls nil))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (pcase method
            ("search"
             (push (list (gethash "query" params) (gethash "replace" params)) search-calls)
             (romacs-agent-rpc-result
              id (romacs-agent-rpc-object
                  "from" "threads" "where" :null "args" [] "search" 42)))
            (_ (romacs-mail-tests--default-handler method params id))))
      (save-window-excursion
        (romacs-mail-search "from:alice")
        (should (romacs-mail-tests--wait (lambda () (= (length search-calls) 1))))
        (should (equal (car search-calls) '("from:alice" nil)))
        (let ((buf (get-buffer "*romacs-mail-search: from:alice*")))
          (should (romacs-mail-tests--wait
                   (lambda () (with-current-buffer buf (eq romacs-mail-search--search-id 42))))))
        (fake-send-event "changed" (romacs-agent-rpc-object "threads" [1]))
        (should (romacs-mail-tests--wait (lambda () (= (length search-calls) 2))))
        (should (equal (car search-calls) '("from:alice" 42)))
        (with-current-buffer (get-buffer "*romacs-mail-search: from:alice*")
          (should (romacs-mail-tests--wait (lambda () (null romacs-mail-search--pending))))
          ;; Why a changed thread matched is asked anew; the others' stay.
          (setq romacs-mail-search--hits (make-hash-table :test #'eql))
          (puthash 1 'none romacs-mail-search--hits)
          (puthash 2 'none romacs-mail-search--hits)
          ;; A search typed and not yet answered is not asked again.
          (setq romacs-mail-search--pending "from:alice and")
          (romacs-mail-search--on-changed (romacs-agent-rpc-object "threads" [1]))
          (should-not (gethash 1 romacs-mail-search--hits))
          (should (eq (gethash 2 romacs-mail-search--hits) 'none))
          (should-not (romacs-mail-tests--wait (lambda () (= (length search-calls) 3)) 0.3))
          ;; ...until the asked one is answered: then once more.
          (romacs-mail-search--run "from:alice")
          (should (romacs-mail-tests--wait (lambda () (= (length search-calls) 4))))
          (should-not romacs-mail-search--changed)
          (should-not (romacs-mail-tests--wait (lambda () (= (length search-calls) 5)) 0.3))
          ;; A first search, no rows yet, waits the same way.
          (setq romacs-mail-search--source nil
                romacs-mail-search--pending "from:alice")
          (romacs-mail-search--on-changed (romacs-agent-rpc-object "threads" [1]))
          (should romacs-mail-search--changed))))))

(ert-deftest romacs-mail-autostart-schedules-on-startup-and-late-account ()
  (romacs-mail-tests--with-daemon #'romacs-mail-tests--default-handler
    (let ((romacs-mail-autostart t)
          (romacs-mail--autostart-timer nil)
          (noninteractive nil))
      ;; 1. Disabled when romacs-mail-autostart is nil or accounts are empty.
      (let ((romacs-mail-autostart nil))
        (romacs-mail--schedule-autostart)
        (should-not romacs-mail--autostart-timer))
      (let ((romacs-mail-accounts nil))
        (romacs-mail--schedule-autostart)
        (should-not romacs-mail--autostart-timer))
      ;; 2. Startup hook schedules idle timer; firing it connects without opening SQLite.
      (should (memq #'romacs-mail--schedule-autostart emacs-startup-hook))
      (romacs-mail--schedule-autostart)
      (should romacs-mail--autostart-timer)
      (timer-event-handler romacs-mail--autostart-timer)
      (should (romacs-mail-tests--wait #'romacs-mail-connected-p))
      (should-not (romacs-mail--conn-db romacs-mail--conn))
      ;; 3. Calling `romacs-mail-account' after startup schedules autostart when disconnected.
      (romacs-mail-disconnect)
      (let ((after-init-time (current-time)))
        (romacs-mail-account "Extra" :address "extra@example.org" :name "Extra")
        (should romacs-mail--autostart-timer)
        (timer-event-handler romacs-mail--autostart-timer)
        (should (romacs-mail-tests--wait #'romacs-mail-connected-p))
        (should-not (romacs-mail--conn-db romacs-mail--conn))))))

(ert-deftest romacs-mail-ui-review-r1-contracts ()
  "Verify B1, B2/H1/H2, L1/L2, T1/T2 and X1 UI review contracts."
  ;; L1: query tags + state tags hidden, remaining user tags sorted whole with +N overflow.
  (should (equal (romacs-mail-search--query-tags "tag:inbox and tag:work") '("inbox" "work")))
  (let* ((hidden (romacs-mail-search--hidden-tags "tag:inbox"))
         (tags-str (substring-no-properties
                    (romacs-mail-format-tags-bounded
                     '("inbox" "unread" "flagged" "replied" "zeta" "alpha" "beta") hidden 16))))
    (should-not (string-match-p "inbox\\|unread\\|flagged\\|replied" tags-str))
    (should (string-match-p " alpha " tags-str))
    ;; No room for zeta: beta gives way so the rest is counted, never lost.
    (should (string-match-p " alpha +\\+2 \\'" tags-str)))
  ;; Too narrow for a chip: a count, else nothing.
  (should (equal (substring-no-properties (romacs-mail-format-tags-bounded '("alpha" "beta") nil 6)) " +2 "))
  (should (equal (romacs-mail-format-tags-bounded '("alpha" "beta") nil 3) ""))
  ;; Round 2 #3: narrow thread header drops whole key+label pairs (no bare "r").
  (let ((hdr (with-temp-buffer
               (romacs-mail-show-mode)
               (substring-no-properties
                (romacs-mail-show--header-line
                 "[PATCH] Emacs hermes chat: open the command menu with /" 78)))))
    (should-not (string-match-p "· r\\'" hdr))
    ;; U4: a long subject gives up its end, with `…', so hints still show.
    (should (string-match-p "…   RET open or fold" hdr)))
  ;; One state glyph after a space, a compact date, authors truncated with
  ;; …, subject anchored via :align-to.
  (let* ((row (romacs-mail-search--format-row
               '(7 1764900300 "🎉 Huge celebration subject line that is quite long"
                   "TikTok For Business Marketing" 3 1 "inbox unread flagged replied work" 1)
               7 '("inbox" "unread" "flagged" "replied" "attachment") 90 nil))
         (state (aref row 1))
         (authors (substring-no-properties (aref row 3)))
         (subj (aref row 4))
         (meta (aref row 6)))
    (should (= (string-width state) 5))
    (should (equal (substring state 0 1) " "))
    (should (<= (string-width (aref row 2)) 6))
    (should (<= (string-width authors) 23))
    (should (string-suffix-p "…" authors))
    (should (eql (plist-get meta :id) 7))
    (should (string-match-p " work " (substring-no-properties subj)))
    (let ((disp-pos (text-property-not-all 0 (length subj) 'display nil subj)))
      (should disp-pos)
      (should (equal (get-text-property disp-pos 'display subj)
                     `(space :align-to ,romacs-mail-search--subject-col)))))
  ;; H1/H2 + Round 3 #2/#5: fixed line-1 Mail title, "files" unit, hl-line kept after indexing ends.
  (should (equal (romacs-mail-relative-ago 1000 1030) "now"))
  (should (equal (romacs-mail-relative-ago 1000 1120) "2m"))
  (should (equal (romacs-mail-relative-ago 1000 8200) "2h"))
  (should (equal (romacs-mail-relative-ago nil 1000) "idle"))
  (let ((romacs-mail--status
         (romacs-agent-rpc-object
          "accounts" (vector (romacs-agent-rpc-object "name" "Work" "state" "idle" "error" :null "last" 1764900000))
          "index" (romacs-agent-rpc-object "messages" 0 "threads" 0
                                           "indexing" (romacs-agent-rpc-object "done" 50 "total" 200)))))
    (with-temp-buffer
      (romacs-mail-home-mode)
      (romacs-mail-home--build)
      (should (string-match-p "indexing 50/200 files" (buffer-string)))
      (should (string-match-p "–" (buffer-string)))
      (should (string-match-p "✓  Work" (buffer-string)))
      (goto-char (point-min))
      (should (string-match-p "Mail" (buffer-substring-no-properties (pos-bol) (pos-eol))))
      (let* ((hdr-wid (list 'romacs-mail-home-header (current-buffer)))
             (el (romacs-working--element hdr-wid)))
        (should el)
        (save-excursion
          (goto-char (plist-get el :start))
          (should (= (line-number-at-pos) 2))
          (should (= (current-column) 0))))
      ;; Transition indexing -> done: hl-line stays active on the Inbox row.
      (setq romacs-mail--status
            (romacs-agent-rpc-object
             "accounts" (vector (romacs-agent-rpc-object "name" "Work" "state" "idle" "error" :null "last" 1764900000))
             "index" (romacs-agent-rpc-object "messages" 10 "threads" 5 "indexing" :null)))
      (cl-letf (((symbol-function 'romacs-mail-home--fetch-counts) #'ignore))
        (romacs-mail-home--update-status romacs-mail--status))
      (should (bound-and-true-p hl-line-overlay))
      (should (= (overlay-start hl-line-overlay) (pos-bol)))
      (should (> (overlay-end hl-line-overlay) (overlay-start hl-line-overlay)))
      (romacs-mail-home--stop-working)))
  ;; T1/T2: collapsed message is 1 line with no rule line, narrow header never wraps, att count 1 omitted.
  (with-temp-buffer
    (romacs-mail-show-mode)
    (let* ((m1 (romacs-agent-rpc-object
                "id" 1 "from" "Very Long Sender Display Name <verylong@example.org>"
                "to" "me@example.org" "subject" "Narrow" "date" 1764900100
                "tags" ["inbox" "urgent" "review"] "path" "" "body" "one" "body_file" :null
                "encrypted" :false "signed" :false
                "attachments" (vector (romacs-agent-rpc-object "part" 1 "name" "a.pdf" "type" "application/pdf" "size" 10))))
           (m2 (romacs-agent-rpc-object
                "id" 2 "from" "Bob <bob@example.org>" "to" "me@example.org"
                "subject" "Re: Narrow" "date" 1764900200 "tags" ["inbox"]
                "path" "" "body" "two" "body_file" :null
                "encrypted" :false "signed" :false "attachments" [])))
      (setq romacs-mail-show--messages (list m1 m2)
            romacs-mail-show--expanded (romacs-mail-show--initial-expanded (list m1 m2)))
      (let ((hdr (romacs-mail-show--build-header-line m1 nil nil nil 36)))
        (should (<= (string-width (string-trim-right hdr "\n")) 36))
        (should (string-match-p "…" hdr))
        (should-not (string-match-p " 1\\b" hdr)))
      (romacs-mail-show--render)
      (should-not (string-match-p "────" (buffer-string)))
      ;; Collapsed m1 occupies strictly line 1; expanded m2 starts on line 2 with ▾ + open strip.
      (goto-char (point-min))
      (should (eql (get-text-property (point) 'romacs-mail-message-id) 1))
      (should (string-match-p "▸" (buffer-substring-no-properties (pos-bol) (pos-eol))))
      (forward-line 1)
      (should (eql (get-text-property (point) 'romacs-mail-message-id) 2))
      (should (string-match-p "▾" (buffer-substring-no-properties (pos-bol) (pos-eol))))
      (should (memq 'romacs-mail-header-strip-open
                    (let ((f (get-text-property (point) 'face))) (if (listp f) f (list f)))))))
  ;; B1: reentrant `changed' during EPG decode is deferred; all messages render intact.
  (let* ((tmp (make-temp-file "rmail-b1-" t))
         (eml (expand-file-name "signed.eml" tmp))
         (deferred-called nil))
    (unwind-protect
        (progn
          (with-temp-file eml (insert "From: a@example.org\n\nBody\n"))
          (with-temp-buffer
            (romacs-mail-show-mode)
            (let* ((m1 (romacs-agent-rpc-object
                        "id" 1 "from" "Alice <a@example.org>" "to" "me@example.org"
                        "subject" "Reentry" "date" 1764900100 "tags" ["inbox"]
                        "path" "" "body" "First" "body_file" :null
                        "encrypted" :false "signed" :false "attachments" []))
                   (m2 (romacs-agent-rpc-object
                        "id" 2 "from" "Bob <b@example.org>" "to" "me@example.org"
                        "subject" "Re: Reentry" "date" 1764900200 "tags" ["inbox"]
                        "path" eml "body" "Second" "body_file" :null
                        "encrypted" :false "signed" t "attachments" [])))
              (setq romacs-mail-show--thread-id 77
                    romacs-mail-show--messages (list m1 m2)
                    romacs-mail-show--expanded (romacs-mail-show--initial-expanded (list m1 m2)))
              (cl-letf (((symbol-function 'romacs-mail-show--decode-crypto)
                         (lambda (_path)
                           ;; Simulate `changed' event firing mid-EPG accept-process-output.
                           (romacs-mail-show--on-changed (romacs-agent-rpc-object "threads" [77]))
                           (list :text "Signed body" :sig-status 'good :sig-info "Good sig")))
                        ((symbol-function 'romacs-mail-show--fetch)
                         (lambda (tid _mr) (push tid deferred-called))))
                (romacs-mail-show--render)
                ;; Both messages rendered cleanly without truncation!
                (should (string-match-p "Alice" (buffer-string)))
                (should (string-match-p "Bob" (buffer-string)))
                (should (string-match-p "Signed body" (buffer-string)))
                ;; Reentrant refresh was deferred (not run synchronously during render).
                (should-not deferred-called)
                (accept-process-output nil 0.05)
                (should (equal deferred-called '(77)))))))
      (delete-directory tmp t)))
  ;; X1: send failure toast leads with outcome cleanly.
  (should (equal (romacs-mail-send--format-error
                  "recipients refused by ROMACS_MAIL_ALLOW_RCPT: blocked@example.invalid")
                 "Send failed: blocked@example.invalid refused (allowlist)"))
  (should (equal (romacs-mail-send--format-error "550 Relay denied")
                 "Send failed: 550 Relay denied")))

;;; Thread tree

(defun romacs-mail-tests--tree-row (id parent depth from tags snippet subject changed)
  "A `tree' reply row hash table for ID under PARENT."
  (romacs-agent-rpc-object
   "id" id "message_id" (format "m%d@example.org" id) "parent" (or parent :null) "depth" depth
   "name" (car (split-string from " <")) "from" from "date" (+ 1764900000 id)
   "tags" (vconcat tags) "snippet" snippet "subject" subject
   "subject_changed" (if changed t :false)))

(defun romacs-mail-tests--tree-rows ()
  "A five-message thread: 1 ← (2 ← 4) (3 ← 5)."
  (vector
   (romacs-mail-tests--tree-row 1 nil 0 "Ann <ann@example.org>" '("inbox") "Start here." "Topic" t)
   (romacs-mail-tests--tree-row 2 1 1 "Bo <bo@example.org>" '("inbox") "First reply." "Re: Topic" nil)
   (romacs-mail-tests--tree-row 4 2 2 "Ann <ann@example.org>" '("inbox" "unread") "Deeper." "Re: Topic" nil)
   (romacs-mail-tests--tree-row 3 1 1 "Cy <cy@example.org>" '("inbox" "unread" "project") "Side." "Side topic" t)
   (romacs-mail-tests--tree-row 5 3 2 "Bo <bo@example.org>" '("inbox") "Last." "Re: Side topic" nil)))

(defun romacs-mail-tests--by-id (rows)
  "ROWS by id."
  (let ((by-id (make-hash-table)))
    (seq-doseq (row rows) (puthash (gethash "id" row) row by-id))
    by-id))

(defun romacs-mail-tests--graphs (rows)
  "The graph text of each of ROWS, every node a ring."
  (mapcar (lambda (place) (substring-no-properties (romacs-mail-tree--fallback place 'ring)))
          (romacs-mail-tree--topology rows)))

(defun romacs-mail-tests--shown (rows &optional collapsed filter only)
  "(IDS GRAPHS CONTEXT-IDS) of ROWS shown under COLLAPSED, FILTER and ONLY."
  (pcase-let ((`(,shown . ,context)
               (romacs-mail-tree--shown rows (romacs-mail-tests--by-id rows) collapsed
                                        (romacs-mail-tree--matcher filter only))))
    (list (mapcar (lambda (r) (gethash "id" r)) shown)
          (romacs-mail-tests--graphs shown)
          (sort (hash-table-keys context) #'<))))

(ert-deftest romacs-mail-tree-rows-navigation-and-summary ()
  (let* ((rows (romacs-mail-tests--tree-rows))
         (collapsed (make-hash-table)))
    (should (equal (romacs-mail-tests--shown rows)
                   '((1 2 4 3 5) ("○ " "├─○ " "│ ↳○ " "╰─○ " "  ↳○ ") nil)))
    (puthash 2 t collapsed)
    (should (equal (car (romacs-mail-tests--shown rows collapsed)) '(1 2 3 5)))
    ;; A filter keeps its matches' ancestors as context, and the graph
    ;; is drawn for what shows: no rail to a sibling that is gone, and a
    ;; single reply shows its spine under its parent.
    (should (equal (romacs-mail-tests--shown rows nil "deeper")
                   '((1 2 4) ("○ " "↳○ " "↳○ ") (1 2))))
    (should (equal (romacs-mail-tests--shown rows nil nil "Bo <bo@example.org>")
                   '((1 2 3 5) ("○ " "├─○ " "╰─○ " "  ↳○ ") (1 3))))
    (should (equal (romacs-mail-tests--shown rows nil "tag:project")
                   '((1 3) ("○ " "↳○ ") (1))))
    (should (equal (car (romacs-mail-tests--shown rows nil "SIDE tag:unread")) '(1 3)))
    ;; A chain of single replies is one spine: depth costs no lanes.
    (let ((deep (vconcat
                 (list (romacs-mail-tests--tree-row 1 nil 0 "A <a@x>" nil "r0" "T" t)
                       (romacs-mail-tests--tree-row 2 1 1 "B <b@x>" nil "r1" "T" nil)
                       (romacs-mail-tests--tree-row 3 2 2 "C <c@x>" nil "r2" "T" nil)
                       (romacs-mail-tests--tree-row 4 3 3 "D <d@x>" nil "r3" "T" nil)
                       (romacs-mail-tests--tree-row 5 4 4 "E <e@x>" nil "r4" "T" nil)
                       (romacs-mail-tests--tree-row 6 1 1 "F <f@x>" nil "r5" "T" nil)))))
      (should (equal (romacs-mail-tests--graphs deep)
                     '("○ " "├─○ " "│ ↳○ " "│ ↳○ " "│ ↳○ " "╰─○ "))))
    ;; A match deep in a long thread shows, however few rows were drawn.
    (let* ((long (vconcat (cl-loop for i from 1 to 300
                                   collect (romacs-mail-tests--tree-row
                                            i (and (> i 1) 1) (if (> i 1) 1 0) "Ann <ann@example.org>"
                                            nil (if (= i 250) "needle" "hay") "T" (= i 1))))))
      (should (equal (car (romacs-mail-tests--shown long nil "needle")) '(1 250))))
    (should (= (romacs-mail-tree--descendants rows 0) 4))
    (should (= (romacs-mail-tree--descendants rows 1) 1))
    (should (= (romacs-mail-tree--find-unread rows 0 1) 2))
    (should (= (romacs-mail-tree--find-unread rows 2 1) 3))
    (should-not (romacs-mail-tree--find-unread rows 3 1))
    (should (= (romacs-mail-tree--find-unread rows 4 -1) 3))
    (should (= (romacs-mail-tree--sibling rows 1 1) 3))
    (should (= (romacs-mail-tree--sibling rows 3 -1) 1))
    (should-not (romacs-mail-tree--sibling rows 2 1))
    (should (= (romacs-mail-tree--parent-index rows 2) 1))
    (should (= (romacs-mail-tree--parent-index rows 4) 3))
    (should-not (romacs-mail-tree--parent-index rows 0))
    (let* ((sum (romacs-mail-tree--summary rows))
           (parts (romacs-mail-tree--summary-parts sum)))
      (should (= (plist-get sum :count) 5))
      (should (= (plist-get sum :unread) 2))
      (should (equal (plist-get sum :authors) '("Ann" "Bo" "Cy")))
      (should (= (plist-get sum :others) 0))
      (should (equal (substring-no-properties (car parts)) "5 messages · 2 unread"))
      (should (string-prefix-p "Ann, Bo, Cy" (cdr parts))))
    (should (equal (substring-no-properties
                    (car (romacs-mail-tree--summary-parts (romacs-mail-tree--summary (vector (aref rows 0))))))
                   "1 message"))))

(ert-deftest romacs-mail-tree-topology-lanes-and-path ()
  "Forks take a lane right of their parent's, whose rail runs down to its
last reply; a selected row lights the rails and branches up to its root."
  (let* ((rows (romacs-mail-tests--tree-rows))
         (places (romacs-mail-tree--topology rows))
         (field (lambda (f) (mapcar f places))))
    (should (equal (funcall field #'romacs-mail-tree-place-lane) '(0 1 1 1 1)))
    (should (equal (funcall field #'romacs-mail-tree-place-parent) '(nil 0 1 0 1)))
    (should (equal (funcall field #'romacs-mail-tree-place-cont) '(nil t nil nil nil)))
    (should (equal (funcall field #'romacs-mail-tree-place-child) '(t t nil t nil)))
    (should (equal (funcall field #'romacs-mail-tree-place-rails) '(0 0 1 0 0)))
    ;; Message 5's path: up from 3, up from the root.
    (let ((path (romacs-mail-tree--path places 4)))
      (should (equal path '((0 . 3) (3 . 4))))
      (should (equal (mapcar (lambda (i) (romacs-mail-tree--lit places path i)) '(0 1 2 3 4))
                     '((1) (1) (1) (2 . t) (0 . t)))))
    (should-not (romacs-mail-tree--path places 0))
    ;; Lanes up to 16px apart, closer for a graph too deep for a quarter of the room,
    ;; always accounting for horizontal stretch padding within the budget.
    (should (= (romacs-mail-tree--step places 800) 16))
    (let* ((s8 (romacs-mail-tree--step (vector (romacs-mail-tree--place :lane 7)) 192))
           (w8 (plist-get (cdr (romacs-mail-tree--spec (romacs-mail-tree--place :lane 7) s8 'ring)) :width))
           (s32 (romacs-mail-tree--step (vector (romacs-mail-tree--place :lane 31)) 192))
           (w32 (plist-get (cdr (romacs-mail-tree--spec (romacs-mail-tree--place :lane 31) s32 'ring)) :width)))
      (should (<= w8 (romacs-mail-tree--graph-budget 192)))
      (should (= s32 3))
      (should (<= w32 (romacs-mail-tree--graph-budget 192))))
    (should (= (romacs-mail-tree--step (vector (romacs-mail-tree--place :lane 20)) 800) 9))
    (should-not (romacs-mail-tree--step (vector (romacs-mail-tree--place :lane 60)) 400))
    ;; Narrow 32-col split (77px left after fixed cols): graph stays within
    ;; budget and every lane's node center remains strictly inside stretch width;
    ;; an impossible lane count returns nil so the preview survives.
    (let* ((cap (romacs-mail-tree--graph-budget 77))
           (s6 (romacs-mail-tree--step (vector (romacs-mail-tree--place :lane 6)) 77))
           (spec6 (romacs-mail-tree--spec (romacs-mail-tree--place :lane 6) s6 'ring))
           (w6 (plist-get (cdr spec6) :width))
           (s10 (romacs-mail-tree--step (vector (romacs-mail-tree--place :lane 10)) 77))
           (spec10 (romacs-mail-tree--spec (romacs-mail-tree--place :lane 10) s10 'ring))
           (w10 (plist-get (cdr spec10) :width)))
      (should (<= w6 cap))
      (should (< (+ (* 6.5 s6) (* 0.36 s6)) w6))
      (should (<= w10 cap))
      (should (< (+ (* 10.5 s10) (* 0.36 s10)) w10))
      (should-not (romacs-mail-tree--step (vector (romacs-mail-tree--place :lane 15)) 77))
      (should (equal (romacs-mail-tree--graph-cell (romacs-mail-tree--place :lane 15) nil 'ring) ""))))
  ;; Every reply forking, ten deep: one lane each, never a depth count.
  (let* ((rows (vconcat (cl-loop for d from 0 to 10
                                 append (list (romacs-mail-tests--tree-row (* 2 d) nil d "A <a@x>" nil "r" "T" nil)
                                              (romacs-mail-tests--tree-row (1+ (* 2 d)) nil (1+ d) "B <b@x>" nil "s" "T" nil)))))
         (graphs (romacs-mail-tests--graphs rows)))
    (should-not (seq-some (lambda (g) (string-match-p "[+0-9]" g)) graphs))
    (should (= (seq-max (mapcar #'romacs-mail-tree-place-lane (romacs-mail-tree--topology rows))) 10))))

(ert-deftest romacs-mail-compact-dates ()
  (let ((now (float-time (encode-time 0 0 12 15 6 2026))))
    (should (equal (romacs-mail-compact-date (- now 30) now) "now"))
    (should (equal (romacs-mail-compact-date (- now 720) now) "12m"))
    (should (equal (romacs-mail-compact-date (- now (* 3 3600)) now) "3h"))
    (should (equal (romacs-mail-compact-date (- now (* 2 86400)) now) "2d"))
    (should (equal (romacs-mail-compact-date (float-time (encode-time 0 0 9 24 3 2026)) now) "Mar 24"))
    (should (equal (romacs-mail-compact-date (float-time (encode-time 0 0 9 24 3 2024)) now) "2024"))
    (should (<= (apply #'max (mapcar (lambda (d) (length (romacs-mail-compact-date d now)))
                                     (list (- now 3000) (- now 90000) (- now 9e6) 1e9)))
                6))))

(ert-deftest romacs-mail-tree-format-row-subject-only-where-it-changes ()
  (let* ((rows (romacs-mail-tests--tree-rows))
         (places (romacs-mail-tree--topology rows))
         (ctx (list :now 1764990000 :common '("inbox") :root 1 :room 80 :step 12))
         (root (romacs-mail-tree--format-row (aref rows 0) ctx (aref places 0)))
         (reply (romacs-mail-tree--format-row (aref rows 2) ctx (aref places 2)))
         (side (romacs-mail-tree--format-row (aref rows 3) (plist-put (copy-sequence ctx) :terms '("side")) (aref places 3) 1))
         (context (romacs-mail-tree--format-row (aref rows 1) ctx (aref places 1) nil t))
         (narrow (romacs-mail-tree--format-row (aref rows 2) (plist-put (copy-sequence ctx) :narrow t) nil)))
    (should (= (aref root 0) 1))
    ;; The root's subject is the header's: not repeated on its row.
    (should (equal (substring-no-properties (aref root 4)) "○ Start here."))
    (should (equal (substring-no-properties (aref root 3)) "Ann"))
    ;; Combined body cell anchors the reply graph at a fixed pixel column,
    ;; and pixel-fitting trims a wide-glyph or enlarged author in the tree buffer.
    (let* ((body (aref root 5))
           (anchor (seq-find (lambda (i) (eq (car-safe (get-text-property i 'display body)) 'space))
                             (number-sequence 0 (1- (length body))))))
      (should anchor)
      (should (equal (get-text-property anchor 'display body)
                     `(space :align-to ,romacs-mail-tree--graph-col))))
    (let ((seen-buf nil) (seen-x-limit nil)
          (wide-row (romacs-mail-tests--tree-row 99 nil 0 "GitHub — Actions Long <a@x>" nil "hi" "T" nil)))
      ;; "now" date (3 chars) right-aligns in a 6-col Date cell (+3 pad spaces).
      (puthash "date" 1764989990 wide-row)
      (cl-letf (((symbol-function 'work-buffer--prepare-pixelwise)
                 (lambda (str &optional buf) (setq seen-buf buf) (insert str)))
                ((symbol-function 'buffer-text-pixel-size)
                 (lambda (&optional _buf _win x-limit &rest _)
                   (setq seen-x-limit x-limit)
                   ;; Simulate 22px em-dash, 16px enlarged author glyphs, and 11px spaces/ASCII prefix.
                   (let ((s (buffer-string)))
                     (cons (cl-loop for i below (length s)
                                    for ch = (aref s i)
                                    for face = (get-text-property i 'face s)
                                    sum (cond ((eql ch ?—) 22)
                                              ((and face (not (eq face 'romacs-mail-date))) 16)
                                              (t 11)))
                           20)))))
        (let* ((px-ctx (list :now 1764990000 :common '("inbox") :root 1 :room 80 :step 12 :char-px 11 :terms '("GitHub")))
               (res (romacs-mail-tree--format-row wide-row px-ctx (aref places 0)))
               (auth (aref res 3))
               (romacs-list-rows--source (romacs-rows-sequence (list res) :id 0))
               (romacs-list-rows--printed (romacs-list-rows--spec romacs-mail-tree--columns 120))
               (line (romacs-list-rows--line res))
               (anchor-pos (seq-find (lambda (i) (equal (get-text-property i 'display line)
                                                        `(space :align-to ,romacs-mail-tree--graph-col)))
                                     (number-sequence 0 (1- (length line)))))
               (before-anchor (substring line 0 anchor-pos)))
          (should (eq seen-buf (current-buffer)))
          (should (and (integerp seen-x-limit) (>= seen-x-limit 10000)))
          (should (string-suffix-p "…" auth))
          (should (<= (+ (romacs-mail-tree--pixel-width before-anchor (current-buffer)) 11)
                      (* romacs-mail-tree--graph-col 11)))
          (should (memq 'romacs-mail-match (ensure-list (get-text-property 0 'face auth)))))))
    ;; S6: when a cramped split suppresses the graph (step nil), unread context
    ;; rows fall back to showing the unread dot in the gutter even if flagged/narrow.
    (let* ((cramped-ctx (list :now 1764990000 :common '("inbox") :root 1 :room 7 :step nil :narrow t))
           (flagged-unread (romacs-mail-tests--tree-row 88 1 1 "Bo <bo@x>" '("inbox" "unread" "flagged") "hi" "T" nil))
           (ctx-unread (romacs-mail-tree--format-row flagged-unread cramped-ctx (aref places 2) nil t)))
      (should (string-match-p (concat (romacs-mail-glyph 'unread)) (aref ctx-unread 1))))
    (should (string-match-p "\\`│ ↳● Deeper\\.\\'" (aref reply 4)))
    ;; On a window system the graph is drawn: rails, an unread dot.
    (should (equal (get-text-property 0 'display (aref reply 4))
                   '(tree :width 34 :step 12 :lane 1 :parent 1 :cont nil :child nil :rails 1 :node filled
                          :rail-face romacs-mail-rail :active-face romacs-mail-tree-active
                          :node-face romacs-mail-unread-mark)))
    (should (eq (get-text-property 0 'romacs-mail-graph (aref reply 4)) t))
    (should (= (romacs-mail-tree--graph-width (aref reply 4) 8) 5))
    (should (eq (get-text-property (- (length (aref reply 4)) 1) 'face (aref reply 4)) 'romacs-mail-snippet))
    ;; Unread is signalled by the filled tree node, not duplicated in the gutter.
    (should-not (string-match-p (concat (romacs-mail-glyph 'unread)) (aref reply 1)))
    ;; Tags not on every message chip at the right edge; state/common tags do not.
    (should (string-match-p "\\`╰─● ▸ 1 Side topic · Side\\. +project \\'" (substring-no-properties (aref side 4))))
    ;; The chips sit at the window's right edge, whatever the graph's width.
    (let* ((cell (aref side 4))
           (pad (seq-find (lambda (i) (eq (car-safe (get-text-property i 'display cell)) 'space))
                          (number-sequence 0 (1- (length cell)))))
           (chips (substring cell (next-single-property-change pad 'display cell))))
      (should (equal (get-text-property pad 'display cell) `(space :align-to (- right ,(1+ (string-width chips))))))
      (should (string-match-p "\\`project \\'" (string-trim-left chips))))
    (should-not (string-match-p "inbox\\|unread" (substring-no-properties (aref side 4))))
    (let ((at (string-search "Side topic" (aref side 4))))
      (should (memq 'romacs-mail-match (ensure-list (get-text-property at 'face (aref side 4))))))
    (should (eq (get-text-property (- (length (aref context 4)) 1) 'face (aref context 4)) 'romacs-mail-context))
    ;; Narrow: first name without redundant initial chip; fixed state slots.
    (should (equal (substring-no-properties (aref narrow 3)) "Ann"))
    (should (= (string-width (aref narrow 1)) 3))
    ;; The Thread cell fits itself to its room: the list never cuts it.
    (let ((cell (romacs-mail-tree--thread-cell "○ " nil (make-string 200 ?x) nil 40)))
      (should (= (string-width cell) 40))
      (should (string-suffix-p "…" cell)))
    (should-not (nth 2 (car (last romacs-mail-tree--columns))))
    (should-not (nth 2 (car (last romacs-mail-tree--narrow-columns))))
    (should (= (string-width (aref reply 1)) 5))
    (should (= (string-width (aref context 1)) 5))
    ;; Same sender, same colour, wherever it shows.
    (should (equal (romacs-mail-author-face "Ann <ann@example.org>")
                   (romacs-mail-author-face "Ann <ann@example.org>")))
    (should (memq (romacs-mail-author-face "Ann <ann@example.org>") (append romacs-mail-author-faces nil)))))

(ert-deftest romacs-mail-tag-chips-keep-their-order ()
  "Whole chips while they fit, the next cut with `…', the rest counted:
the same order at every width."
  (let ((chips (substring-no-properties
                (romacs-mail-format-tags-bounded '("a-very-long-list-tag-name" "short") nil 20))))
    (should (string-match-p "\\` a-very.*… +\\+1 \\'" chips))
    (should (<= (string-width chips) 20)))
  (let ((chips (substring-no-properties
                (romacs-mail-format-tags-bounded '("a-long-tag-name" "alpha") nil 16))))
    (should (string-match-p "\\` a-lo.*… +\\+1 \\'" chips))
    (should-not (string-match-p "alpha" chips))
    (should (<= (string-width chips) 16)))
  (let ((chips (substring-no-properties
                (romacs-mail-format-tags-bounded '("b-long-tag-name" "c-long-tag-name" "alpha") nil 22))))
    (should (string-match-p "\\` alpha +b-.*… +\\+1 \\'" chips))
    (should (<= (string-width chips) 22)))
  ;; Wide enough: all of them, in order.
  (let ((chips (substring-no-properties
                (romacs-mail-format-tags-bounded '("a-very-long-list-tag-name" "short") '("inbox") 40))))
    (should (string-match-p "a-very-long-lis….* short " chips))))

(ert-deftest romacs-mail-pane-strip-leaves-the-sender-to-the-header-line ()
  "Show strip displays bold sender name with muted address and compact date;
header line carries subject and hints without a redundant avatar letter."
  (let ((msg (make-hash-table :test #'equal)))
    (puthash "id" 7 msg)
    (puthash "from" "Grace Ito <grace@example.org>" msg)
    (puthash "date" (- (float-time) (* 3 86400)) msg)
    (with-temp-buffer
      (setq-local romacs-mail-show--message-id 7)
      (let ((strip (substring-no-properties
                    (romacs-mail-show--build-header-line msg t nil nil 80))))
        (should (string-match-p "Grace Ito" strip))
        (should (string-match-p "grace@example.org" strip))
        (should (string-match-p "[A-Z][a-z]+ [0-9]+, .*[0-9][0-9]:[0-9][0-9]" strip))))
    (with-temp-buffer
      (let ((strip (substring-no-properties
                    (romacs-mail-show--build-header-line msg t nil nil 80))))
        (should (string-match-p "Grace Ito" strip))))
    ;; S9: an older message in a narrow 24-col pane (with badges or flat-thread expanded) never wraps,
    ;; and a bad-signature warning takes priority over date/attachments so it survives.
    (puthash "date" (float-time (encode-time 0 32 14 27 11 2024)) msg)
    (puthash "encrypted" t msg)
    (puthash "signed" t msg)
    (puthash "attachments" [1 2] msg)
    (with-temp-buffer
      (setq-local romacs-mail-show--message-id 7)
      (let ((strip (string-trim-right (substring-no-properties
                                       (romacs-mail-show--build-header-line msg t 'good nil 24)) "\n"))
            (bad (string-trim-right (substring-no-properties
                                     (romacs-mail-show--build-header-line msg t 'bad nil 24)) "\n")))
        (should (<= (string-width strip) 24))
        (should (<= (string-width bad) 24))
        (should (string-match-p "bad sig" bad))))
    (with-temp-buffer
      (let ((strip (string-trim-right (substring-no-properties
                                       (romacs-mail-show--build-header-line msg t 'good nil 24)) "\n"))
            (bad (string-trim-right (substring-no-properties
                                     (romacs-mail-show--build-header-line msg t 'bad nil 24)) "\n")))
        (should (<= (string-width strip) 24))
        (should (<= (string-width bad) 24))
        (should (string-match-p "bad sig" bad)))))
  ;; A long subject in a narrow pane's header line still fits it.
  (let ((hdr (romacs-mail-show--header-line
              "Re: Benchmarks for the boundary cache" 40
              "Maximilian Alexander Featherstonehaugh <max@example.org>")))
    (should (<= (string-width hdr) 40))
    (should (string-match-p "Benchmarks" hdr))))

(ert-deftest romacs-mail-mode-menu-uses-compose-actions ()
  (require 'romacs-mode-menu)
  (with-temp-buffer
    (message-mode)
    (romacs-mail-compose-minor-mode 1)
    (let (menu)
      (cl-letf (((symbol-function 'keymap-popup) (lambda (map) (setq menu map))))
        (romacs-mode-menu)
        (should (eq menu romacs-mail-compose-minor-mode-map))))))

(ert-deftest romacs-mail-compose-ui-coherence ()
  "Reply buffers get Romacs Mail chrome, folded threading headers and nested quotes,
clean Cc, and point on a dedicated blank reply line."
  (let ((romacs-mail-accounts '(("Work" :address "me@example.org" :name "Me"))))
    (save-window-excursion
      (let ((msg (romacs-agent-rpc-object
                  "id" 18 "message_id" "m18@example.org"
                  "from" "Eli Zaretskii <eliz@gnu.org>"
                  "to" "emacs-devel@gnu.org"
                  "cc" "Alice <a@example.org>, Bob <b@example.org>"
                  "subject" "ELPA submission"
                  "path" :null
                  "body" "Hello.\n> q1\n> q2\n> q3\n> q4\n> q5\nEnd.\n"
                  "body_file" :null "encrypted" :false "signed" :false)))
        (romacs-mail-reply msg t)
        (let ((buf (current-buffer)))
          (unwind-protect
              (progn
                (should (bound-and-true-p romacs-mail-compose-minor-mode))
                (should-not (buffer-modified-p))
                (should (string-match-p "Reply all" (substring-no-properties (romacs-mail-send--header-line))))
                (should (string-match-p "C-c C-c" (substring-no-properties (romacs-mail-send--header-line))))
                (should (string-match-p "C-c \\? help"
                                        (substring-no-properties
                                         (romacs-key-hints romacs-mail-send--header-hints 'romacs-mail-muted))))
                ;; Printable ASCII keys (including `h') must self-insert, never open the popup.
                (dolist (ch (number-sequence 32 126))
                  (should (eq (key-binding (char-to-string ch)) #'self-insert-command)))
                (should (eq (key-binding (kbd "C-c ?")) #'romacs-mail-compose-minor-mode-map-popup))
                (should (overlayp romacs-mail-send--sep-overlay))
                (should (overlayp romacs-mail-send--folded-headers))
                (should-not romacs-mail-send--folded-quotes)
                (should-not (string-match-p ",  " (or (message-fetch-field "cc") "")))
                ;; Point opens on a dedicated empty reply line, not on a quote marker.
                (should (looking-at-p "^$"))
                ;; Toggle unfolds/refolds threading headers and folds/unfolds nested quotes on demand.
                (romacs-mail-send-toggle-headers)
                (should-not romacs-mail-send--folded-headers)
                (romacs-mail-send-toggle-headers)
                (should (overlayp romacs-mail-send--folded-headers))
                (romacs-mail-send-toggle-quotes)
                (should romacs-mail-send--folded-quotes)
                (romacs-mail-send-toggle-quotes)
                (should-not romacs-mail-send--folded-quotes))
            (let ((kill-buffer-query-functions nil)) (kill-buffer buf))))))))

(ert-deftest romacs-mail-author-palette-keeps-a-view-apart ()
  (let* ((msg (lambda (from date)
                (let ((m (make-hash-table :test #'equal)))
                  (puthash "from" from m) (puthash "date" date m) m)))
         (names '("alice" "bob" "carol" "dave" "erin" "frank" "grace" "heidi"))
         (msgs (cl-loop for n in names for d from 1
                        collect (funcall msg (format "%s <%s@example.org>" (capitalize n) n) d)))
         (palette (romacs-mail-author-palette (reverse msgs))))
    ;; Eight authors, eight colours; a sender is keyed by address.
    (should (= (length (delete-dups (hash-table-values palette))) 8))
    (let ((romacs-mail-author-palette palette))
      (should (eq (romacs-mail-author-face "A. <Alice@example.org>")
                  (gethash "alice@example.org" palette))))
    ;; A later author never moves an earlier one's colour.
    (let ((fewer (romacs-mail-author-palette (butlast msgs))))
      (dolist (n (butlast names))
        (let ((key (format "%s@example.org" n)))
          (should (eq (gethash key fewer) (gethash key palette))))))
    ;; With no palette, an author has the face they prefer.
    (should (eq (romacs-mail-author-face "x@example.org")
                (romacs-mail-author-face "X <x@example.org>")))))

(ert-deftest romacs-mail-show-folds-long-quotes ()
  (should (equal (romacs-mail-show--body-blocks "Hi\r\n> a\r\n> b\nok")
                 '((text . "Hi") (quote "> a" "> b") (text . "ok"))))
  (should (equal (romacs-mail-show--body-blocks "> l1\n>> l2\n>>> d1\n>>> d2\n> l1b")
                 '((quote "> l1" ">> l2") (deep-quote ">>> d1" ">>> d2") (quote "> l1b"))))
  ;; Level-1 and level-2 quotes stay inline with distinct faces and depth-coded rails.
  (let ((shallow "Ann writes:\n> 1\n> 2\n> 3\n> 4\n> 5\n>> a\n>> b\n>> c\n>> d\n>> e\nMine."))
    (with-temp-buffer
      (romacs-mail-show--insert-body shallow 7)
      (should-not (string-match-p "quoted lines" (buffer-string)))
      (should (string-match-p "> 5" (buffer-string)))
      (should (string-match-p ">> e" (buffer-string)))
      (goto-char (point-min))
      (search-forward "> 1")
      (should (eq (get-text-property (1- (point)) 'face) 'romacs-mail-quoted))
      (should (eq (get-text-property (- (point) 3) 'face) 'romacs-mail-quote-rail-1))
      (should (equal (substring-no-properties (get-text-property (- (point) 3) 'display)) "│"))
      (search-forward ">> a")
      (should (eq (get-text-property (1- (point)) 'face) 'romacs-mail-quoted-deep))
      (should (eq (get-text-property (- (point) 4) 'face) 'romacs-mail-quote-rail-1))
      (should (eq (get-text-property (- (point) 3) 'face) 'romacs-mail-quote-rail-2))))
  ;; Only depth >= `romacs-mail-show-fold-depth' (3+) folds when longer than `romacs-mail-show-fold-lines'.
  (let ((body "Ann writes:\n> ctx\n>>> 1\n>>> 2\n>>> 3\n>>> 4\n>>> 5\nMine.\n>>> short"))
    (with-temp-buffer
      (romacs-mail-show--insert-body body 7)
      (should (string-match-p "> ctx" (buffer-string)))
      (should (string-match-p "▸ 5 quoted lines" (buffer-string)))
      (should-not (string-match-p ">>> 3" (buffer-string)))
      (should (string-match-p ">>> short" (buffer-string)))
      ;; TAB lands on the fold line, whatever face it is drawn in.
      (goto-char (point-min))
      (romacs-mail-show-next-button)
      (should (looking-at-p "▸ 5 quoted lines"))
      (should (equal (get-text-property (text-property-not-all (point-min) (point-max) 'romacs-mail-fold nil)
                                        'romacs-mail-fold)
                     '(7 . 0))))
    ;; Open, it keeps a line that folds it again, and its lines fold it too.
    (with-temp-buffer
      (setq-local romacs-mail-show--open-folds (make-hash-table :test #'equal))
      (puthash '(7 . 0) t romacs-mail-show--open-folds)
      (romacs-mail-show--insert-body body 7)
      (should (string-match-p "▾ 5 quoted lines\n>>> 1" (buffer-string)))
      (goto-char (point-min))
      (search-forward ">>> 3")
      (should (eq (get-text-property (1- (point)) 'face) 'romacs-mail-quoted-3))
      (should (equal (get-text-property (1- (point)) 'romacs-mail-fold) '(7 . 0))))))

(ert-deftest romacs-mail-keys-follow-notmuch ()
  (pcase-dolist (`(,map . ,keys)
                 `((,romacs-mail-search-mode-map
                    ("RET" . romacs-mail-search-show-thread) ("*" . romacs-mail-tag-all)
                    ("=" . romacs-mail-search-refresh) ("u" . romacs-mail-search-refresh)
                    ("/" . romacs-mail-search-filter) ("l" . romacs-mail-search-filter)
                    ("L" . romacs-mail-search-clear-filter) ("t" . romacs-mail-search-filter-by-tag)
                    ("k" . romacs-mail-tag-jump) ("j" . romacs-mail-jump) ("z" . romacs-mail-search-tree)
                    ("G" . romacs-mail-sync) ("m" . romacs-mail-compose) ("S" . romacs-mail-search-save)
                    ("+" . romacs-mail-add-tag) ("-" . romacs-mail-remove-tag) ("a" . romacs-mail-archive))
                   (,romacs-mail-show-mode-map
                    ("a" . romacs-mail-show-archive-then-next) ("x" . romacs-mail-show-archive-then-next-or-exit)
                    ("A" . romacs-mail-show-archive-thread) ("X" . romacs-mail-show-archive-thread-then-exit)
                    ("+" . romacs-mail-add-tag) ("-" . romacs-mail-remove-tag) ("V" . romacs-mail-view-raw)
                    ("w" . romacs-mail-save-attachment) ("|" . romacs-mail-pipe-message)
                    ("r" . romacs-mail-show-reply) ("R" . romacs-mail-show-reply-all) ("f" . romacs-mail-show-forward)
                    ("H" . romacs-mail-html-open) ("T" . romacs-mail-show-toggle-view) ("TAB" . romacs-mail-show-next-button))
                   (,romacs-mail-tree-mode-map
                    ("RET" . romacs-mail-tree-show-message)
                    ("SPC" . scroll-up-command) ("DEL" . scroll-down-command)
                    ("n" . romacs-mail-tree-next-matching) ("N" . romacs-list-next)
                    ("/" . romacs-mail-tree-filter) ("l" . romacs-mail-tree-filter)
                    ("L" . romacs-mail-tree-clear-filter) ("t" . romacs-mail-tree-filter-by-tag)
                    ("*" . romacs-mail-tag-all) ("T" . romacs-mail-tree-toggle-view)
                    ("TAB" . romacs-mail-tree-toggle-subtree) ("}" . romacs-mail-tree-next-unread)
                    ("s" . romacs-mail-search) ("j" . romacs-mail-jump) ("q" . quit-window))
                   (,romacs-mail-home-mode-map
                    ("s" . romacs-mail-search) ("G" . romacs-mail-sync) ("U" . romacs-mail-sync)
                    ("=" . romacs-mail-home-refresh) ("j" . romacs-mail-jump) ("m" . romacs-mail-compose))))
    (pcase-dolist (`(,key . ,command) keys)
      (should (equal (list key (keymap-lookup map key)) (list key command)))))
  (should (commandp (keymap-lookup romacs-mail-tree-mode-map "c"))))

(ert-deftest romacs-mail-home-saved-search-keys-sit-under-jump ()
  (let ((romacs-mail-saved-searches '((:name "Sent" :query "tag:sent" :key "s")))
        (romacs-mail--status nil))
    (with-temp-buffer
      (romacs-mail-home-mode)
      (romacs-mail-home--build)
      (should (eq (key-binding "s") #'romacs-mail-search))
      (should (string-match-p "^s new search · j saved search · m compose"
                              (substring-no-properties (romacs-key-hints romacs-mail-home--hints))))
      (should (string-match-p "j s +.*Sent" (buffer-string)))
      (romacs-mail-home--stop-working)))
  (let* ((opened nil)
         (romacs-mail-saved-searches '((:name "Bad" :query "tag:x" :key "ab")
                                       (:name "Inbox" :query "tag:inbox" :key "i")
                                       (:name "Under" :query "tag:y" :key "i u")
                                       (:name "Sent" :query "tag:sent" :key "s")))
         (menu (romacs-mail--saved-search-menu (lambda (query) (setq opened query)))))
    (call-interactively (keymap-lookup menu "s"))
    (should (equal opened "tag:sent"))
    (should (string-suffix-p "Sent" (keymap-popup-command-description menu (keymap-lookup menu "s"))))))

(ert-deftest romacs-mail-home-tags-section ()
  (let ((text (romacs-mail-home--tags-section '(("alpha" . 3) ("beta" . 12500) ("empty" . 0)) 80)))
    (should (string-match-p "alpha +3" (substring-no-properties text)))
    (should (string-match-p "beta +12k" (substring-no-properties text)))
    (should-not (string-match-p "empty" text))
    (should (equal (get-text-property (string-search "beta" text) 'romacs-mail-search-query text) "tag:beta")))
  ;; Narrow: one chip a line.
  (should (= (length (split-string (romacs-mail-home--tags-section '(("alpha" . 3) ("beta" . 4)) 12) "\n" t)) 2)))

(ert-deftest romacs-mail-tree-opens-on-ret-without-auto-showing ()
  (let ((rows (romacs-mail-tests--tree-rows)))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (pcase method
            ("tree" (romacs-agent-rpc-result id (romacs-agent-rpc-object "rows" rows)))
            ("show"
             (let ((mid (gethash "message" params)))
               (romacs-agent-rpc-result
                id (romacs-agent-rpc-object
                    "messages"
                    (vector (romacs-agent-rpc-object
                             "id" mid "message_id" (format "m%d@example.org" mid) "date" 1764900000
                             "from" "Ann <ann@example.org>" "to" "me@example.org" "cc" ""
                             "subject" (pcase mid (3 "Side topic") (5 "") (_ "Topic")) "tags" ["inbox" "unread"] "path" ""
                             "body" (format "Body of %d.\n> ctx\n>>> q1\n>>> q2\n>>> q3\n>>> q4\n>>> q5" mid)
                             "body_file" :null "encrypted" :false "signed" :false "attachments" []))))))
            (_ (romacs-mail-tests--default-handler method params id))))
      (save-window-excursion
        (delete-other-windows)
        (let ((tree (romacs-mail-show 7)))
          (should (eq (current-buffer) tree))
          (should (derived-mode-p 'romacs-mail-tree-mode))
          ;; Opening the tree does not split a window, create a viewer, fetch a
          ;; message or mark anything read.
          (should (one-window-p))
          (should-not (get-buffer "*romacs-mail-message: 7*"))
          (should (romacs-mail-tests--wait (lambda () (eql (romacs-mail-tree--id-at-point) 4))))
          (romacs-mail-tests--wait (lambda () nil) 0.15)
          (should-not (assoc "show" fake-requests))
          (should (romacs-mail-tree--unread-p (gethash 4 romacs-mail-tree--by-id)))
          ;; Moving in the tree never opens or fetches a message.
          (romacs-mail-tree-next-unread)
          (should (eql (romacs-mail-tree--id-at-point) 3))
          (romacs-mail-tree-previous-unread)
          (should (eql (romacs-mail-tree--id-at-point) 4))
          (should-not (assoc "show" fake-requests))
          (should-not (get-buffer "*romacs-mail-message: 7*"))
          ;; RET opens the message in the same window and marks it read.
          (romacs-mail-tree-show-message)
          (let ((viewer (buffer-local-value 'romacs-mail-tree--viewer tree)))
            (should (one-window-p))
            (should (eq (current-buffer) viewer))
            (should (derived-mode-p 'romacs-mail-show-mode))
            (should (romacs-mail-tests--wait
                     (lambda () (with-current-buffer viewer
                                  (string-match-p "Body of 4\\." (buffer-string))))))
            (should (string-match-p "▸ 5 quoted lines" (buffer-string)))
            (should (string-match-p "Tags: " (buffer-string)))
            (should (romacs-mail-tests--wait
                     (lambda ()
                       (cl-some (lambda (r)
                                  (and (equal (car r) "tag")
                                       (equal (gethash "query" (cadr r)) "id:\"m4@example.org\"")
                                       (equal (gethash "remove" (cadr r)) ["unread"])))
                                fake-requests))))
            ;; Stepping with n in the viewer moves the hidden tree, loads the next message,
            ;; and updates the viewer's buffer name (including blank subjects -> (no subject)).
            (should (equal (buffer-name viewer) "*Message: Topic*"))
            (romacs-mail-show-next)
            (should (romacs-mail-tests--wait
                     (lambda () (with-current-buffer viewer
                                  (string-match-p "Body of 3\\." (buffer-string))))))
            (should (equal (buffer-name viewer) "*Message: Side topic*"))
            (romacs-mail-show-next)
            (should (romacs-mail-tests--wait
                     (lambda () (with-current-buffer viewer
                                  (string-match-p "Body of 5\\." (buffer-string))))))
            (should (equal (buffer-name viewer) "*Message: (no subject)*"))
            (romacs-mail-show-previous)
            (should (romacs-mail-tests--wait
                     (lambda () (with-current-buffer viewer
                                  (string-match-p "Body of 3\\." (buffer-string))))))
            (should (equal (buffer-name viewer) "*Message: Side topic*"))
            (romacs-mail-show-quit)
            (should (eq (current-buffer) tree))
            (should (eql (romacs-mail-tree--id-at-point) 3))
            ;; S10: resizing one window showing the tree keeps every window on its own row.
            (save-window-excursion
              (let ((left (selected-window))
                    (right (split-window-right)))
                (set-window-buffer right tree)
                (select-window left)
                (romacs-mail-tree--goto 4 t)
                (select-window right)
                (romacs-mail-tree--goto 5 t)
                (setq romacs-mail-tree--width (1+ (or romacs-mail-tree--width 80)))
                (romacs-mail-tree--resized right)
                (should (eql (save-excursion (goto-char (window-point left)) (romacs-mail-tree--id-at-point)) 4))
                (should (eql (save-excursion (goto-char (window-point right)) (romacs-mail-tree--id-at-point)) 5))))
            ;; S10 on a 200-row thread with romacs-list-rows-limit = 100: both windows keep their rows.
            (let ((romacs-list-rows-limit 100)
                  (big (vconcat (cl-loop for i from 1 to 200
                                         collect (romacs-mail-tests--tree-row i (and (> i 1) (1- i)) (if (= i 1) 0 1)
                                                                              "Ann <a@x>" '("inbox") (format "Row %d" i) "Big" nil)))))
              (with-temp-buffer
                (romacs-mail-tree-mode)
                (setq romacs-mail-tree--rows big
                      romacs-mail-tree--by-id (let ((h (make-hash-table :test #'eql)))
                                                (seq-doseq (r big) (puthash (gethash "id" r) r h)) h))
                (save-window-excursion
                  (delete-other-windows)
                  (let ((left (selected-window))
                        (right (split-window-right)))
                    (set-window-buffer left (current-buffer))
                    (set-window-buffer right (current-buffer))
                    (romacs-mail-tree--redisplay 4)
                    (select-window right)
                    (romacs-mail-tree--goto 80 t)
                    (forward-char 2)
                    (select-window left)
                    (romacs-mail-tree--goto 4 t)
                    (select-window right)
                    (setq romacs-mail-tree--width (1+ (or romacs-mail-tree--width 80)))
                    (romacs-mail-tree--resized right)
                    (should (eql (save-excursion (goto-char (window-point left)) (romacs-mail-tree--id-at-point)) 4))
                    (should (eql (save-excursion (goto-char (window-point right)) (romacs-mail-tree--id-at-point)) 80))))))
            (romacs-mail-tree--goto 3 t)
            ;; Shown read at once, without waiting for the daemon: the
            ;; `changed' that tag causes is not refetched, the next one is.
            (should-not (romacs-mail-tree--unread-p (gethash 4 romacs-mail-tree--by-id)))
            (should-not (romacs-mail-tree--unread-p (gethash 3 romacs-mail-tree--by-id)))
            (let ((trees (lambda () (cl-count "tree" fake-requests :key #'car :test #'equal))))
              (should (= (funcall trees) 1))
              (fake-send-event "changed" (romacs-agent-rpc-object "threads" [7]))
              (fake-send-event "changed" (romacs-agent-rpc-object "threads" [7]))
              (romacs-mail-tests--wait (lambda () nil) 0.2)
              (should (= (funcall trees) 1))
              (fake-send-event "changed" (romacs-agent-rpc-object "threads" [7]))
              (should (romacs-mail-tests--wait (lambda () (= (funcall trees) 2)))))
            (romacs-mail-tree-previous-sibling)
            (should (eql (romacs-mail-tree--id-at-point) 2))
            (romacs-mail-tree-toggle-subtree)
            (should (equal (mapcar (lambda (r) (gethash "id" r)) romacs-mail-tree--visible) '(1 2 3 5)))
            (should (eql (romacs-mail-tree--id-at-point) 2))
            ;; A refetch redraws in place with new row objects; the fold keeps its count.
            (let* ((trees (lambda () (cl-count "tree" fake-requests :key #'car :test #'equal)))
                   (before (funcall trees)))
              (romacs-mail-tree-refresh)
              (should (romacs-mail-tests--wait (lambda () (> (funcall trees) before))))
              (romacs-mail-tests--wait (lambda () nil) 0.1)
              (should (string-match-p "▸ 1 " (buffer-string)))
              (should (eq (aref romacs-mail-tree--visible 1) (gethash 2 romacs-mail-tree--by-id)))
              (should (string-match-p "▸ 1 " (aref (funcall romacs-mail-tree--format 1) 4)))
              (should (eql (romacs-mail-tree--id-at-point) 2)))
            (romacs-mail-tree-parent)
            (should (eql (romacs-mail-tree--id-at-point) 1))
            (romacs-mail-tree-only-author)
            ;; Ann's reply under the folded message stays folded; its parent is context.
            (should (equal (mapcar (lambda (r) (gethash "id" r)) romacs-mail-tree--visible) '(1 2)))
            (should (gethash 2 romacs-mail-tree--context))
            (romacs-mail-tree-only-author)
            ;; The filter keeps context and moves point to a match; n skips context.
            (romacs-mail-tree--set-filter "side")
            (should (equal (mapcar (lambda (r) (gethash "id" r)) romacs-mail-tree--visible) '(1 3 5)))
            (should (eql (romacs-mail-tree--id-at-point) 3))
            (romacs-mail-tree-next-matching)
            (should (eql (romacs-mail-tree--id-at-point) 5))
            (romacs-mail-tree-previous-matching)
            (romacs-mail-tree-previous-matching)
            (should (eql (romacs-mail-tree--id-at-point) 3))
            (should (string-match-p "/ side" (romacs-mail-tree--header-line)))
            (romacs-mail-tree--set-filter nil)
            (should (= (length romacs-mail-tree--visible) 4))
            ;; Tags at point go to the message, `*' to the thread.
            (romacs-mail-tree--goto 3)
            (romacs-mail-toggle-flag)
            (romacs-mail-tag-all '(("seen-all") . nil))
            (should (romacs-mail-tests--wait
                     (lambda ()
                       (and (cl-some (lambda (r) (and (equal (car r) "tag")
                                                      (equal (gethash "query" (cadr r)) "id:\"m3@example.org\"")
                                                      (equal (gethash "add" (cadr r)) ["flagged"])))
                                     fake-requests)
                            (cl-some (lambda (r) (and (equal (car r) "tag")
                                                      (equal (gethash "query" (cadr r)) "thread:7")
                                                      (equal (gethash "add" (cadr r)) ["seen-all"])))
                                     fake-requests)))))
            ;; A killed viewer comes back on the next RET; a leaf has nothing to fold.
            (kill-buffer viewer)
            (romacs-mail-tree--goto 5)
            (should-error (romacs-mail-tree-toggle-subtree) :type 'user-error)
            (romacs-mail-tree-show-message)
            (setq viewer (with-current-buffer tree romacs-mail-tree--viewer))
            (should (buffer-live-p viewer))
            (should (eq (current-buffer) viewer))
            (should (romacs-mail-tests--wait
                     (lambda () (string-match-p "Body of 5\\." (buffer-string)))))
            ;; `x' on the last matching message archives it and quits back to the tree.
            (romacs-mail-show-archive-then-next-or-exit)
            (should (eq (current-buffer) tree))
            ;; `T' shows the thread flat in the same window.
            (romacs-mail-tree-toggle-view)
            (should (derived-mode-p 'romacs-mail-show-mode))
            (should (one-window-p))))))))

(ert-deftest romacs-mail-tree-search-reads-query-before-leaving ()
  "`s' in a tree reads and `j' picks first: \\[keyboard-quit] keeps the tree."
  (let ((rows (romacs-mail-tests--tree-rows)))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (pcase method
            ("tree" (romacs-agent-rpc-result id (romacs-agent-rpc-object "rows" rows)))
            (_ (romacs-mail-tests--default-handler method params id))))
      (save-window-excursion
        (delete-other-windows)
        (let ((tree (romacs-mail-show 7))
              (searched nil))
          (should (one-window-p))
          (cl-letf (((symbol-function 'romacs-mail-read-query) (lambda (&rest _) (signal 'quit nil))))
            (should (condition-case nil (progn (call-interactively #'romacs-mail-search) nil) (quit t))))
          (should (eq (window-buffer (selected-window)) tree))
          (let ((menu nil))
            (cl-letf (((symbol-function 'keymap-popup) (lambda (map) (setq menu map))))
              (call-interactively #'romacs-mail-jump))
            (should (eq (window-buffer (selected-window)) tree))
            (cl-letf (((symbol-function 'romacs-mail-search) (lambda (q) (push q searched))))
              (call-interactively (keymap-lookup menu "i"))))
          (should (equal searched '("tag:inbox"))))))))

(ert-deftest romacs-mail-tree-acts-on-what-shows-and-what-is-selected ()
  "`*' tags only a filter's matches, a filter is worked out again when tags
change, and a message buffer acts on its stepped message before its body comes."
  (let ((rows (romacs-mail-tests--tree-rows)))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (pcase method
            ("tree" (romacs-agent-rpc-result id (romacs-agent-rpc-object "rows" rows)))
            ("show"
             (let ((mid (gethash "message" params)))
               (romacs-agent-rpc-result
                id (romacs-agent-rpc-object
                    "messages"
                    (vector (romacs-agent-rpc-object
                             "id" mid "message_id" (format "m%d@example.org" mid) "date" 1764900000
                             "from" "Ann <ann@example.org>" "to" "me@example.org" "cc" ""
                             "subject" "Topic" "tags" ["inbox"] "path" ""
                             "body" (format "Body of %d." mid)
                             "body_file" :null "encrypted" :false "signed" :false "attachments" []))))))
            (_ (romacs-mail-tests--default-handler method params id))))
      (save-window-excursion
        (delete-other-windows)
        (let ((tree (romacs-mail-show 7)))
          (should (romacs-mail-tests--wait (lambda () (eql (romacs-mail-tree--id-at-point) 4))))
          ;; C1: unfiltered, the thread; filtered, its matches only, not context rows.
          (should (equal (plist-get (romacs-mail-tree--target) :all) "thread:7"))
          (romacs-mail-tree--set-filter "deeper")
          (should (equal (plist-get (romacs-mail-tree--target) :all)
                         "(thread:7) and (id:\"m4@example.org\")"))
          ;; C6: a refetch where the match lost its tag reclassifies it.
          (romacs-mail-tree--set-filter "tag:project")
          (should (equal (mapcar (lambda (r) (gethash "id" r)) romacs-mail-tree--visible) '(1 3)))
          (setq rows (vconcat (mapcar (lambda (r)
                                        (let ((r (copy-hash-table r)))
                                          (when (eql (gethash "id" r) 3) (puthash "tags" ["inbox"] r))
                                          r))
                                      rows)))
          (fake-send-event "changed" (romacs-agent-rpc-object "threads" [7]))
          (should (romacs-mail-tests--wait (lambda () (= (length romacs-mail-tree--visible) 0))))
          (romacs-mail-tree--set-filter nil)
          (romacs-mail-tree--goto 4)
          (romacs-mail-tree-show-message)
          (let ((viewer (current-buffer)))
            (should (romacs-mail-tests--wait
                     (lambda () (with-current-buffer viewer (string-match-p "Body of 4\\." (buffer-string))))))
            ;; C3: a step in the viewer retargets at once, before the body comes.
            (should (equal (plist-get (romacs-mail--target) :query) "id:\"m4@example.org\""))
            (romacs-mail-show-next)
            (should (string-match-p "Loading message\\.\\.\\." (buffer-string)))
            (should (equal (plist-get (romacs-mail--target) :query) "id:\"m3@example.org\""))
            (romacs-mail-show-next)
            (should (romacs-mail-tests--wait
                     (lambda () (with-current-buffer viewer (string-match-p "Body of 5\\." (buffer-string))))))
            (should (eql romacs-mail-show--message-id 5))
            ;; Return to the tree: point stays on 5 across resize and late snippets.
            (romacs-mail-show-quit)
            (should (eq (current-buffer) tree))
            (should (eql (romacs-mail-tree--id-at-point) 5))
            (let* ((win (get-buffer-window tree))
                   (was (with-current-buffer tree
                          (setq romacs-list-rows-columns romacs-mail-tree--columns))))
              (should (romacs-mail-tree--narrow-p (window-body-width win)))
              (romacs-mail-tree--resized win)
              (with-current-buffer tree
                (should-not (eq romacs-list-rows-columns was))
                (should (eql (save-excursion (goto-char (window-point win))
                                             (romacs-mail-tree--id-at-point))
                             5))))
            ;; Snippets come after the rows: each fills its row in place,
            ;; the selection kept, and a refetch keeps them.
            (fake-send-event "snippets" (romacs-agent-rpc-object
                                         "thread" 7 "snippets" (romacs-agent-rpc-object "1" "Late snippet.")))
            (should (romacs-mail-tests--wait
                     (lambda () (with-current-buffer tree
                                  (romacs-list-rows-redraw)
                                  (string-match-p "Late snippet\\." (buffer-string))))))
            (with-current-buffer tree
              (should (eql (save-excursion (goto-char (window-point (get-buffer-window tree)))
                                           (romacs-mail-tree--id-at-point))
                           5)))
            (fake-send-event "changed" (romacs-agent-rpc-object "threads" [7]))
            (should (romacs-mail-tests--wait
                     (lambda () (with-current-buffer tree
                                  (romacs-list-rows-redraw)
                                  (and (string-match-p "Late snippet\\." (buffer-string))
                                       (cl-some (lambda (r) (equal (car r) "tree")) fake-requests))))))
            (should (with-current-buffer tree (string-match-p "Late snippet\\." (buffer-string))))))))))

(ert-deftest romacs-mail-search-in-place-filter-and-clear ()
  "`/' and `l' filter a search buffer in place over its base query, show
the active filter in the header line, clear cleanly on empty or `L', and
restore on \\[keyboard-quit]."
  (should (equal (romacs-mail-find-combine-query "tag:emacs-devel" nil) "tag:emacs-devel"))
  (should (equal (romacs-mail-find-combine-query "tag:emacs-devel" "") "tag:emacs-devel"))
  (should (equal (romacs-mail-find-combine-query "tag:emacs-devel" "   ") "tag:emacs-devel"))
  (should (equal (romacs-mail-find-combine-query "tag:emacs-devel" "vibe")
                 "(tag:emacs-devel) and (vibe)"))
  (should (equal (romacs-mail-find-combine-query "*" "vibe") "vibe"))
  (should (equal (romacs-mail-find-combine-query "*" "") "*"))
  (let ((romacs-mail-tests--capabilities ["search" "count" "tag" "status" "configure"]))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (pcase method
            ("search" (romacs-agent-rpc-result
                       id (apply #'romacs-agent-rpc-object
                                 "from" "threads" "where" :null "args" [] "terms" []
                                 (and (gethash "limit" params) (list "total" 3)))))
            (_ (romacs-mail-tests--default-handler method params id))))
      (romacs-mail-connect)
      (should (romacs-mail-tests--wait #'romacs-mail-connected-p))
      (save-window-excursion
        (delete-other-windows)
        (romacs-mail-search "tag:emacs-devel")
        (let ((buf (get-buffer "*romacs-mail-search: tag:emacs-devel*")))
          (should (eq (current-buffer) buf))
          (should (romacs-mail-tests--wait (lambda () (equal romacs-mail-search--query "tag:emacs-devel"))))
          (should-not (romacs-mail-search-filtered-p))
          (should-not (string-match-p "clear filter" (substring-no-properties (romacs-mail-search--header-line))))
          ;; Filter in place: stays in the same buffer, updates query, header line and `*' target.
          (romacs-mail-search-filter "vibe")
          (should (eq (current-buffer) buf))
          (should (romacs-mail-tests--wait
                   (lambda () (equal romacs-mail-search--query "(tag:emacs-devel) and (vibe)"))))
          (should (romacs-mail-search-filtered-p))
          (should (equal (plist-get (romacs-mail-search--target) :all) "(tag:emacs-devel) and (vibe)"))
          (let ((hdr (substring-no-properties (romacs-mail-search--header-line))))
            (should (string-match-p "tag:emacs-devel  / vibe" hdr))
            (should (string-match-p "L clear filter" hdr)))
          ;; Re-filtering replaces the filter over the base query (never stacks parentheses).
          (romacs-mail-search-filter "local")
          (should (eq (current-buffer) buf))
          (should (romacs-mail-tests--wait
                   (lambda () (equal romacs-mail-search--query "(tag:emacs-devel) and (local)"))))
          ;; Filter by tag in place; empty tag clears cleanly without broken `tag:' or `and ()'.
          (romacs-mail-search-filter-by-tag "patch")
          (should (romacs-mail-tests--wait
                   (lambda () (equal romacs-mail-search--query "(tag:emacs-devel) and (tag:patch)"))))
          (romacs-mail-search-filter-by-tag "")
          (should (romacs-mail-tests--wait (lambda () (equal romacs-mail-search--query "tag:emacs-devel"))))
          (should-not (romacs-mail-search-filtered-p))
          ;; Live filter preview followed by C-g restores the previous filter and selected thread (S23).
          (romacs-mail-search-filter "vibe")
          (should (romacs-mail-tests--wait
                   (lambda () (equal romacs-mail-search--query "(tag:emacs-devel) and (vibe)"))))
          (romacs-list-next 1)
          (should (eql (plist-get (romacs-mail-search--current-meta) :id) 2))
          (cl-letf (((symbol-function 'romacs-mail-read-query)
                     (lambda (_prompt initial on-change allow-empty)
                       (should (equal initial "vibe"))
                       (should allow-empty)
                       (funcall on-change "temp")
                       (should (romacs-mail-tests--wait
                                (lambda () (with-current-buffer buf
                                             (equal romacs-mail-search--query "(tag:emacs-devel) and (temp)")))))
                       (signal 'quit nil))))
            (should (condition-case nil (progn (call-interactively #'romacs-mail-search-filter) nil) (quit t))))
          (should (romacs-mail-tests--wait
                   (lambda () (equal romacs-mail-search--query "(tag:emacs-devel) and (vibe)"))))
          (should (eql (plist-get (romacs-mail-search--current-meta) :id) 2))
          ;; S22: `*` refuses bulk tagging while a legacy row-view filter is active.
          (setq romacs-list-rows--view (list :filter "stray" :cells '(1)))
          (should-error (romacs-mail-tag-all '(("flagged") . nil)) :type 'user-error)
          ;; `L' clears both the search filter and any stray row-view filter in one step.
          (romacs-mail-search-clear-filter)
          (should (romacs-mail-tests--wait (lambda () (equal romacs-mail-search--query "tag:emacs-devel"))))
          (should-not (romacs-mail-search-filtered-p))
          (should-not romacs-list-rows--view)
          (should-not (string-match-p "/ " (substring-no-properties (romacs-mail-search--header-line)))))))))

(ert-deftest romacs-mail-filter-races-errors-and-narrow-headers ()
  "Filter edge cases: C-g and rejected queries restore overwritten SQLite slots,
`L' supersedes a pending filter, `g' refreshes a pending clear, narrow headers
keep filters and `L clear filter', `romacs-list-rows-filter' delegates to mail
filters, and a delayed tree refresh does not resurrect cleared match dimming."
  (let* ((rows (romacs-mail-tests--tree-rows))
         (hold nil) (held-replies nil)
         (romacs-mail-tests--capabilities ["search" "count" "tag" "status" "configure" "tree"])
         (set-slot nil))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (pcase method
            ("search"
             (let ((q (gethash "query" params)))
               (if (string-match-p "bad\"" q)
                   (romacs-agent-rpc-error id -32602 "invalid-params" "unclosed quote")
                 (funcall set-slot (cond ((string-match-p "temp" q) 2)
                                         ((string-match-p "tag:patch" q) 3)
                                         (t 1)))
                 (let ((reply (romacs-agent-rpc-result
                               id (romacs-agent-rpc-object
                                   "from" "slot_threads" "where" "search = ?"
                                   "args" [4] "search" 4 "terms" []))))
                   (if hold (progn (push reply held-replies) nil) reply)))))
            ("tree"
             (let ((reply (romacs-agent-rpc-result
                           id (if (gethash "query" params)
                                  (romacs-agent-rpc-object "rows" rows "matches" [2 5] "terms" ["reply"])
                                (romacs-agent-rpc-object "rows" rows)))))
               (if hold (progn (push reply held-replies) nil) reply)))
            (_ (romacs-mail-tests--default-handler method params id))))
      (let ((wdb (sqlite-open fake-db)))
        (sqlite-execute
         wdb "create table slot_threads (search integer not null, id integer not null, newest integer not null, subject text not null, authors text not null, total integer not null, unread integer not null, tags text not null, attach integer not null)")
        (sqlite-close wdb))
      (setq set-slot
            (lambda (row-id)
              (let ((wdb (sqlite-open fake-db)))
                (unwind-protect
                    (progn
                      (sqlite-execute wdb "delete from slot_threads where search = 4")
                      (sqlite-execute wdb "insert into slot_threads select 4, id, newest, subject, authors, total, unread, tags, attach from threads where id = ?" (list row-id)))
                  (sqlite-close wdb)))))
      (romacs-mail-connect)
      (should (romacs-mail-tests--wait #'romacs-mail-connected-p))
      (save-window-excursion
        (delete-other-windows)
        (romacs-mail-search "tag:emacs-devel-very-long-mailing-list-name")
        (should (romacs-mail-tests--wait (lambda () (eql romacs-mail-search--search-id 4))))
        ;; S8: `L' while the first `t' filter is pending supersedes it instead of saying "No filter active".
        (setq hold t held-replies nil)
        (romacs-mail-search-filter-by-tag "patch")
        (should (romacs-mail-tests--wait (lambda () held-replies)))
        (should (romacs-mail-search-filtered-p))
        (setq hold nil)
        (romacs-mail-search-clear-filter)
        (dolist (r (nreverse held-replies)) (romacs-agent-rpc-send fake-peer r))
        (should (romacs-mail-tests--wait
                 (lambda () (and (null romacs-mail-search--pending)
                                 (null romacs-mail-search--filter)
                                 (equal romacs-mail-search--query "tag:emacs-devel-very-long-mailing-list-name")))))
        (romacs-list-rows-redraw)
        (should (equal (mapcar (lambda (row) (plist-get row :id)) (romacs-list-shown-rows)) '(1)))
        ;; S6 (search): `M-x romacs-list-rows-filter' delegates to `romacs-mail-search-filter'.
        (cl-letf (((symbol-function 'romacs-mail-read-query) (lambda (&rest _) "vibe-very-long-filter-term-here")))
          (call-interactively #'romacs-list-rows-filter))
        (should (romacs-mail-tests--wait
                 (lambda () (equal romacs-mail-search--filter "vibe-very-long-filter-term-here"))))
        (should-not romacs-list-rows--view)
        ;; S2 (search): narrow window still shows both filter badge and `L clear filter'.
        (cl-letf (((symbol-function 'window-body-width) (lambda (&rest _) 64)))
          (let ((hdr (substring-no-properties (romacs-mail-search--header-line))))
            (should (<= (string-width hdr) 64))
            (should (string-match-p "/ vibe" hdr))
            (should (string-match-p "L clear filter" hdr))))
        ;; S4: superseded valid preview overwrote SQLite slot 4 with row 2 before invalid RET failed;
        ;; error path restores the applied query so redrawing shows row 1 under `/ vibe'.
        (setq hold t held-replies nil)
        (romacs-mail-search--preview-filter (current-buffer) romacs-mail-search--base-query "temp" (current-buffer))
        (should (romacs-mail-tests--wait (lambda () held-replies)))
        (setq hold nil)
        (romacs-mail-search-filter "bad\"")
        (dolist (r (nreverse held-replies)) (romacs-agent-rpc-send fake-peer r))
        (should (romacs-mail-tests--wait
                 (lambda () (and (null romacs-mail-search--pending)
                                 (not romacs-mail-search--slot-dirty)
                                 (equal romacs-mail-search--filter "vibe-very-long-filter-term-here")))))
        (romacs-list-rows-redraw)
        (should (equal (mapcar (lambda (row) (plist-get row :id)) (romacs-list-shown-rows)) '(1)))
        (should (string-match-p "/ vibe" (substring-no-properties (romacs-mail-search--header-line))))
        ;; S1: C-g while a preview RPC overwrote slot 4 reissues the previous full query.
        (setq hold t held-replies nil fake-requests nil)
        (cl-letf (((symbol-function 'romacs-mail-read-query)
                   (lambda (_p _i on-change _a)
                     (funcall on-change "temp")
                     (should (romacs-mail-tests--wait (lambda () held-replies)))
                     (setq hold nil)
                     (signal 'quit nil))))
          (should (condition-case nil (progn (call-interactively #'romacs-mail-search-filter) nil) (quit t))))
        (dolist (r (nreverse held-replies)) (romacs-agent-rpc-send fake-peer r))
        (should (romacs-mail-tests--wait
                 (lambda () (and (null romacs-mail-search--pending)
                                 (not romacs-mail-search--slot-dirty)
                                 (equal romacs-mail-search--filter "vibe-very-long-filter-term-here")))))
        (romacs-list-rows-redraw)
        (should (equal (mapcar (lambda (row) (plist-get row :id)) (romacs-list-shown-rows)) '(1)))
        (should (= 2 (cl-count "search" fake-requests :key #'car :test #'equal)))
        ;; S5: `g' while `L' clear is in flight refreshes the pending clear, not the old filter.
        (setq hold t held-replies nil fake-requests nil)
        (romacs-mail-search-clear-filter)
        (should (equal romacs-mail-search--pending "tag:emacs-devel-very-long-mailing-list-name"))
        (setq hold nil)
        (romacs-mail-search-refresh)
        (should (romacs-mail-tests--wait
                 (lambda () (and (null romacs-mail-search--pending)
                                 (null romacs-mail-search--filter)
                                 (equal romacs-mail-search--query "tag:emacs-devel-very-long-mailing-list-name")))))
        (should (equal (gethash "query" (cadr (car fake-requests)))
                       "tag:emacs-devel-very-long-mailing-list-name"))
        ;; S2 (tree with long subject + `/` + `O`) + S3 + S6 (tree).
        (puthash "subject" "A very long mailing list thread subject line that must truncate cleanly" (aref rows 0))
        (romacs-mail-show 7 "reply or last")
        (should (romacs-mail-tests--wait (lambda () romacs-mail-tree--query-matches)))
        (cl-letf (((symbol-function 'romacs-mail-tree--read-filter)
                   (lambda () "very-long-filter-expression-for-narrow-tree")))
          (call-interactively #'romacs-list-rows-filter))
        (should (equal romacs-mail-tree--filter "very-long-filter-expression-for-narrow-tree"))
        (should-not romacs-list-rows--view)
        (setq romacs-mail-tree--only "Maximilian Alexander Featherstonehaugh <max@example.org>")
        (cl-letf (((symbol-function 'window-body-width) (lambda (&rest _) 64)))
          (let ((hdr (substring-no-properties (romacs-mail-tree--header-line))))
            (should (<= (string-width hdr) 64))
            (should (string-match-p "/ " hdr))
            (should (string-match-p "L clear filter" hdr))))
        (setq romacs-mail-tree--filter nil romacs-mail-tree--only nil
              romacs-list-rows--view (list :filter "stray" :cells '(1)))
        (should (romacs-mail-tree--clearable-p))
        (should (string-match-p "/ stray" (substring-no-properties (romacs-mail-tree--header-line))))
        (setq hold t held-replies nil)
        (romacs-mail-tree-refresh)
        (should (romacs-mail-tests--wait (lambda () held-replies)))
        (romacs-mail-tree-clear-filter)
        (should-not (romacs-mail-tree--searching-p))
        (should-not (romacs-mail-tree--clearable-p))
        (should-not romacs-list-rows--view)
        ;; S19: clearing a legacy row-view filter leaves no hit/match glyph on rebuilt rows.
        (should-not (string-match-p (regexp-quote (romacs-mail-glyph 'hit))
                                    (substring-no-properties (aref (funcall romacs-mail-tree--format 0) 1))))
        (setq hold nil)
        (dolist (r (nreverse held-replies)) (romacs-agent-rpc-send fake-peer r))
        (romacs-mail-tests--wait (lambda () nil) 0.15)
        (should-not (romacs-mail-tree--searching-p))
        (should-not romacs-mail-tree--query-matches)
        (should (= (hash-table-count romacs-mail-tree--context) 0))))))

(ert-deftest romacs-mail-filter-pending-and-narrow-edge-cases ()
  "Regression checks for S9-S19: narrow splits, `%` escaping, pending filters
and queries before first/reopen replies, `C-g' with pending `t', failed reopen
refresh, and legacy row-view clearing."
  (let* ((rows (romacs-mail-tests--tree-rows))
         (hold nil) (held-replies nil) (fail-base nil)
         (fmt-hdr (lambda ()
                    (let ((noninteractive nil))
                      (substring-no-properties
                       (format-mode-line header-line-format nil (get-buffer-window (current-buffer)) (current-buffer))))))
         (romacs-mail-tests--capabilities ["search" "count" "tag" "status" "configure" "tree" "filter"]))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (pcase method
            ("search"
             (let ((q (gethash "query" params)))
               (cond
                ((or (string-match-p "bad\"" q) (and fail-base (equal q fail-base)))
                 (romacs-agent-rpc-error id -32602 "invalid-params" "query failed"))
                (t
                 (let ((reply (romacs-agent-rpc-result
                               id (romacs-agent-rpc-object
                                   "from" "threads"
                                   "where" (cond ((string-match-p "temp" q) "id = 2")
                                                 ((string-match-p "tag:patch" q) "id = 3")
                                                 (t "id = 1"))
                                   "args" [] "search" 4 "terms" []))))
                   (if hold (progn (push reply held-replies) nil) reply))))))
            ("tree"
             (let ((reply (romacs-agent-rpc-result
                           id (if (gethash "query" params)
                                  (romacs-agent-rpc-object "rows" rows "matches" [2 5] "terms" ["reply"])
                                (romacs-agent-rpc-object "rows" rows)))))
               (if hold (progn (push reply held-replies) nil) reply)))
            ("filter"
             (let ((reply (romacs-agent-rpc-result
                           id (romacs-agent-rpc-object
                               "thread" 7
                               "matches" (vector (romacs-agent-rpc-object "id" 4 "snippet" "build ok" "spans" [[0 5]]))))))
               (if hold (progn (push reply held-replies) nil) reply)))
            (_ (romacs-mail-tests--default-handler method params id))))
      (romacs-mail-connect)
      (should (romacs-mail-tests--wait #'romacs-mail-connected-p))
      (save-window-excursion
        (delete-other-windows)
        ;; S11: invalid `/` submitted before a new search's base reply retries base once;
        ;; if base also failed with no source, `g' falls back to `--base-query'.
        (setq hold t held-replies nil)
        (romacs-mail-search "tag:fresh")
        (should (romacs-mail-tests--wait (lambda () held-replies)))
        (setq hold nil)
        (romacs-mail-search-filter "bad\"")
        (dolist (r (nreverse held-replies)) (romacs-agent-rpc-send fake-peer r))
        (should (romacs-mail-tests--wait
                 (lambda () (and (null romacs-mail-search--pending)
                                 romacs-mail-search--source
                                 (equal romacs-mail-search--query "tag:fresh")))))
        (should (equal (mapcar (lambda (row) (plist-get row :id)) (romacs-list-shown-rows)) '(1)))
        (setq fail-base "tag:fresh-fail")
        (romacs-mail-search "tag:fresh-fail")
        (should (romacs-mail-tests--wait (lambda () (null romacs-mail-search--pending))))
        (should-not romacs-mail-search--source)
        (setq fail-base nil)
        (romacs-mail-search-refresh)
        (should (romacs-mail-tests--wait (lambda () romacs-mail-search--source)))
        ;; S14 + S16 + S12 (no preview): pending first `t' keeps badge and `L clear filter'
        ;; even in a 29-col split while busy; opening `/` and quitting with `C-g' leaves `t' intact.
        (setq hold t held-replies nil fake-requests nil)
        (let ((romacs-mail-search--source nil))
          (romacs-mail-search-filter-by-tag "patch")
          (should (romacs-mail-tests--wait (lambda () held-replies)))
          (cl-letf (((symbol-function 'window-body-width) (lambda (&rest _) 29)))
            (let ((hdr (funcall fmt-hdr)))
              (should (<= (string-width hdr) 29))
              (should (string-match-p "/" hdr))
              (should (string-match-p "L clear filter" hdr)))))
        (let ((hdr (funcall fmt-hdr)))
          (should (string-match-p "/ tag:patch" hdr))
          (should (string-match-p "L clear filter" hdr)))
        (cl-letf (((symbol-function 'romacs-mail-read-query)
                   (lambda (_p initial _on-change _a)
                     (should (equal initial "tag:patch"))
                     (signal 'quit nil))))
          (should (condition-case nil (progn (call-interactively #'romacs-mail-search-filter) nil) (quit t))))
        (should (= 1 (cl-count "search" fake-requests :key #'car :test #'equal)))
        (setq hold nil)
        (dolist (r (nreverse held-replies)) (romacs-agent-rpc-send fake-peer r))
        (should (romacs-mail-tests--wait
                 (lambda () (and (null romacs-mail-search--pending)
                                 (equal romacs-mail-search--filter "tag:patch")))))
        (should (equal (mapcar (lambda (row) (plist-get row :id)) (romacs-list-shown-rows)) '(3)))
        ;; S12 (with preview): pending `t' -> `/` preview `"temp"` -> `C-g' restores `"tag:patch"`.
        (romacs-mail-search-clear-filter)
        (should (romacs-mail-tests--wait (lambda () (null romacs-mail-search--filter))))
        (setq hold t held-replies nil)
        (romacs-mail-search-filter-by-tag "patch")
        (should (romacs-mail-tests--wait (lambda () held-replies)))
        (setq hold nil)
        (cl-letf (((symbol-function 'romacs-mail-read-query)
                   (lambda (_p _i on-change _a)
                     (funcall on-change "temp")
                     (should (romacs-mail-tests--wait (lambda () (equal romacs-mail-search--filter "temp"))))
                     (signal 'quit nil))))
          (should (condition-case nil (progn (call-interactively #'romacs-mail-search-filter) nil) (quit t))))
        (dolist (r (nreverse held-replies)) (romacs-agent-rpc-send fake-peer r))
        (should (romacs-mail-tests--wait
                 (lambda () (and (null romacs-mail-search--pending)
                                 (equal romacs-mail-search--filter "tag:patch")))))
        ;; S13: reopening named search while filtered; when base refresh fails, filter stays intact.
        (setq fail-base "tag:fresh-fail")
        (romacs-mail-search "tag:fresh-fail")
        (should (romacs-mail-tests--wait (lambda () (null romacs-mail-search--pending))))
        (setq fail-base nil)
        (should (equal romacs-mail-search--filter "tag:patch"))
        (should (romacs-mail-search-filtered-p))
        (let ((hdr (substring-no-properties (romacs-mail-search--header-line))))
          (should (string-match-p "/ tag:patch" hdr))
          (should (string-match-p "L clear filter" hdr)))
        ;; S15: literal `%80b' in filter text is escaped so `format-mode-line' keeps width <= 80.
        (romacs-mail-search-filter "subject:\"Build uses %80b\"")
        (should (romacs-mail-tests--wait
                 (lambda () (equal romacs-mail-search--filter "subject:\"Build uses %80b\""))))
        (cl-letf (((symbol-function 'window-body-width) (lambda (&rest _) 80)))
          (let ((hdr (funcall fmt-hdr)))
            (should (<= (string-width hdr) 80))
            (should (string-match-p "%80b" hdr))
            (should (string-match-p "L clear filter" hdr))))
        ;; S10 + S17: open tree from search; hold first reply, submit `/ build' (no crash on nil
        ;; context), verify badge renders, then `L' clears before first reply arrives.
        (puthash "subject" "Topic %80b very long mailing list thread subject" (aref rows 0))
        (setq hold t held-replies nil)
        (romacs-mail-show 7 "reply or last")
        (should (romacs-mail-tests--wait (lambda () held-replies)))
        (romacs-mail-tree-filter "build")
        (let ((hdr (funcall fmt-hdr)))
          (should (string-match-p "/ build" hdr))
          (should (string-match-p "L clear filter" hdr)))
        (romacs-mail-tree-clear-filter)
        (setq hold nil)
        (dolist (r (nreverse held-replies)) (romacs-agent-rpc-send fake-peer r))
        (should (romacs-mail-tests--wait (lambda () (= (length romacs-mail-tree--visible) 5))))
        (should-not (romacs-mail-tree--searching-p))
        (should-not (romacs-mail-tree--clearable-p))
        (should-not romacs-mail-tree--query-matches)
        (should (= (hash-table-count romacs-mail-tree--context) 0))
        ;; S18: reopening an already-loaded tree from a search shows `L clear filter' while pending.
        (setq hold t held-replies nil)
        (romacs-mail-show 7 "reply or last")
        (should (romacs-mail-tests--wait (lambda () held-replies)))
        (should (romacs-mail-tree--clearable-p))
        (should (string-match-p "L clear filter" (funcall fmt-hdr)))
        (romacs-mail-tree-clear-filter)
        (setq hold nil)
        (dolist (r (nreverse held-replies)) (romacs-agent-rpc-send fake-peer r))
        (romacs-mail-tests--wait (lambda () nil) 0.15)
        (should-not romacs-mail-tree--query-matches)
        ;; S24: reopening `/` while a daemon tree filter reply is pending shows `...' instead of stale count.
        (setq hold t held-replies nil)
        (romacs-mail-tree-filter "build")
        (should (romacs-mail-tests--wait (lambda () held-replies)))
        (with-temp-buffer
          (let ((mb (current-buffer)))
            (with-current-buffer (romacs-mail-tree--find-buffer 7)
              (let ((romacs-mail-tree--reader mb))
                (romacs-mail-tree--tell-reader)))
            (should (equal (substring-no-properties (overlay-get romacs-mail-find--status 'before-string))
                           "...  "))))
        (setq hold nil)
        (dolist (r (nreverse held-replies)) (romacs-agent-rpc-send fake-peer r))
        (romacs-mail-tests--wait (lambda () romacs-mail-tree--found))
        ;; S15 (tree) + S9: `%80b' in subject stays literal; 39-col `/` + `O` and 34-col `O` fit.
        (cl-letf (((symbol-function 'window-body-width) (lambda (&rest _) 80)))
          (let ((hdr (funcall fmt-hdr)))
            (should (<= (string-width hdr) 80))
            (should (string-match-p "%80b" hdr))))
        (setq romacs-mail-tree--filter "very-long-filter-expression"
              romacs-mail-tree--only "Maximilian Alexander Featherstonehaugh <max@example.org>")
        (cl-letf (((symbol-function 'window-body-width) (lambda (&rest _) 39)))
          (let ((hdr (funcall fmt-hdr)))
            (should (<= (string-width hdr) 39))
            (should (string-match-p "/" hdr))
            (should (string-match-p "only \\|@" hdr))
            (should (string-match-p "L clear filter" hdr))))
        (setq romacs-mail-tree--filter nil)
        (cl-letf (((symbol-function 'window-body-width) (lambda (&rest _) 34)))
          (let ((hdr (funcall fmt-hdr)))
            (should (<= (string-width hdr) 34))
            (should (string-match-p "only \\|@" hdr))
            (should (string-match-p "L clear filter" hdr))))))))

;;; Finding mail

(ert-deftest romacs-mail-find-completes-the-last-term ()
  (should (= (romacs-mail-find--field-start "from:ann tag:in") 9))
  (should (= (romacs-mail-find--field-start "subject:\"a b") 0))
  ;; A quoted value ends at its closing quote, blanks inside it kept.
  (let ((table (romacs-mail-find--table)))
    (should (equal (completion-boundaries "is:unread folder:" table nil "\"Client Projects\" tag:inbox")
                   '(10 . 17)))
    (should (equal (completion-boundaries "folder:\"Client" table nil " Projects\" tag:inbox")
                   '(0 . 10)))
    (should (equal (completion-boundaries "from:ann" table nil " tag:inbox") '(0 . 0))))
  (should (equal (romacs-mail-find--people-text "from:stef") "stef"))
  (should-not (romacs-mail-find--people-text "from:"))
  (let ((people (list (romacs-agent-rpc-object "name" "Ann Example" "address" "ann@example.org"))))
    (should (equal (romacs-mail-find--candidates "-to:ann" people) '("-to:ann@example.org"))))
  (cl-letf (((symbol-function 'romacs-mail-known-tags) (lambda () '("inbox" "emacs-bugs" "unread"))))
    (should (equal (romacs-mail-find--candidates "tag:bug" nil) '("tag:emacs-bugs"))))
  (should (equal (romacs-mail-find--candidates "date:1" nil) '("date:1y..")))
  (should (equal (romacs-mail-find--candidates "fr" nil) '("from:")))
  (should-not (romacs-mail-find--candidates "subject:x" nil))
  ;; The table's own style shows people found by name, not by the typed text.
  (with-temp-buffer
    (let ((table (romacs-mail-find--table)))
      (setq romacs-mail-find--people (make-hash-table :test #'equal))
      (puthash "stef" (vector (romacs-agent-rpc-object "name" "Stefan Ex" "address" "sx@example.org"))
               romacs-mail-find--people)
      (let ((completion-styles '(romacs-mail-find--style)))
        (should (equal (completion-all-completions "tag:inbox from:stef" table nil 19)
                       (nconc (list "from:sx@example.org") 10))))
      ;; Names lead, padded so the addresses line up; the typed text is marked.
      (all-completions "from:stef" table nil)
      (let ((rows (funcall (completion-metadata-get (completion-metadata "from:stef" table nil)
                                                    'affixation-function)
                           '("from:sx@example.org"))))
        (should (equal (mapcar (lambda (r) (mapcar #'substring-no-properties r)) rows)
                       '(("from:sx@example.org" "Stefan Ex  " ""))))
        (should (memq (romacs-mail-find--match-face) (ensure-list (get-text-property 0 'face (nth 1 (car rows))))))
        (should (memq 'completions-annotations (ensure-list (get-text-property 0 'face (caar rows))))))))
  (let ((hit (romacs-agent-rpc-object "snippet" "use dash here" "spans" [[4 8]])))
    (let ((text (romacs-mail-find-hit-text hit 'romacs-mail-snippet)))
      (should (equal text "use dash here"))
      (should (memq 'romacs-mail-match (ensure-list (get-text-property 5 'face text))))
      (should-not (memq 'romacs-mail-match (ensure-list (get-text-property 1 'face text)))))))

(ert-deftest romacs-mail-search-live-hits-and-keep ()
  "A query typed shows its newest threads; rows show why they matched; RET keeps all."
  (let ((romacs-mail-tests--capabilities ["search" "count" "tag" "status" "configure" "hits" "tree" "filter"]))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (pcase method
            ("search" (romacs-agent-rpc-result
                       id (apply #'romacs-agent-rpc-object
                                 "from" "threads" "where" :null "args" [] "search" 4 "terms" ["alpha"]
                                 (and (gethash "limit" params) (list "total" 900)))))
            ("hits" (romacs-agent-rpc-result
                     id (romacs-agent-rpc-object
                         "hits" (vector (romacs-agent-rpc-object "thread" 1 "message" 11
                                                                 "snippet" "the alpha plan" "spans" [[4 9]])))))
            (_ (romacs-mail-tests--default-handler method params id))))
      (romacs-mail-connect)
      (should (romacs-mail-tests--wait #'romacs-mail-connected-p))
      (save-window-excursion
        (delete-other-windows)
        (let ((before (window-buffer (selected-window))) (preview nil))
          ;; Typing shows the newest threads in this window; C-g puts it back.
          (cl-letf (((symbol-function 'romacs-mail-read-query)
                     (lambda (_prompt _initial on-change)
                       (funcall on-change "alpha")
                       (setq preview (window-buffer (selected-window)))
                       (should (romacs-mail-tests--wait (lambda () (assoc "search" fake-requests))))
                       (signal 'quit nil))))
            (should (condition-case nil (progn (romacs-mail-search-read "Mail search: ") nil) (quit t))))
          (should (eq (window-buffer (selected-window)) before))
          (should-not (buffer-live-p preview))
          (should (equal (gethash "limit" (cadr (assoc "search" fake-requests))) romacs-mail-search-live-limit))
          ;; RET keeps the list, renamed, and asks for all of it.  Another
          ;; query: what the first list asked may still come in.
          (setq fake-requests nil)
          (cl-letf (((symbol-function 'romacs-mail-read-query)
                     (lambda (_prompt _initial on-change) (funcall on-change "alpha plan") "alpha plan")))
            (romacs-mail-search (romacs-mail-search-read "Mail search: ")))
          (let ((buf (get-buffer "*romacs-mail-search: alpha plan*"))
                (asked (lambda () (cl-remove-if-not (lambda (r) (and (equal (car r) "hits")
                                                                     (equal (gethash "query" (cadr r)) "alpha plan")))
                                                    fake-requests))))
            (should (eq (window-buffer (selected-window)) buf))
            (should (romacs-mail-tests--wait
                     (lambda () (cl-some (lambda (r) (and (equal (car r) "search")
                                                          (not (gethash "limit" (cadr r)))))
                                         fake-requests))))
            (with-current-buffer buf
              (should (romacs-mail-tests--wait (lambda () (not romacs-mail-search--partial))))
              (should (equal romacs-mail-search--terms '("alpha")))
              ;; The row's hit line is kept for drawing (its layout: the row test).
              (should (romacs-mail-tests--wait
                       (lambda () (hash-table-p (gethash 1 romacs-mail-search--hits)))))
              (should (equal (gethash "snippet" (gethash 1 romacs-mail-search--hits)) "the alpha plan"))
              ;; Only rows shown are asked about, each once.
              (should (= 1 (length (funcall asked))))
              (should (equal (sort (append (gethash "threads" (cadr (car (funcall asked)))) nil) #'<)
                             '(1 2 3))))))))))

(ert-deftest romacs-mail-search-row-fits-its-hit-or-gives-room-back ()
  "A wide row shows the subject and the hit line; a narrow one the subject whole."
  (let ((raw (list 1 1764900000 "Which library for lists" "Ann" 12 0 "inbox" 0))
        (hit (romacs-agent-rpc-object "snippet" "settle the dash question" "spans" [[11 15]]
                                      "author" "Carl Kamensky <carl@example.org>")))
    (let ((wide (aref (romacs-mail-search--format-row raw 1 nil 140 nil hit) 4)))
      (should (string-match-p "Which library for lists (12)  settle the dash question" wide))
      ;; The row names who wrote the line, not who began the thread.
      (should (string-prefix-p "Carl Kamensky" wide)))
    ;; Narrow, the hit line stays: the count and tags go first.
    (let ((narrow (aref (romacs-mail-search--format-row raw 1 nil 70 nil hit) 4)))
      (should (string-match-p "dash" narrow))
      (should (string-prefix-p "Carl" narrow))
      (should-not (string-match-p "(12)" narrow)))
    ;; Narrower still, a line too short to read gives its room back.
    (let ((tiny (aref (romacs-mail-search--format-row raw 1 nil 45 nil hit) 4)))
      (should (string-match-p "Which" tiny))
      (should-not (string-match-p "dash" tiny))))
  ;; An excerpt is cut around its first match, wherever that is.
  (let* ((text (concat (make-string 50 ?x) " the dash word " (make-string 30 ?y)))
         (text (progn (add-face-text-property 55 59 'romacs-mail-match nil text) text))
         (cut (romacs-mail-find-excerpt text 24)))
    (should (= (string-width cut) 24))
    (should (string-prefix-p "…" cut))
    (should (string-match-p "dash" cut))
    (should (memq 'romacs-mail-match (ensure-list (get-text-property (string-search "dash" cut) 'face cut))))))

(ert-deftest romacs-mail-tree-from-a-search-and-filtered-by-the-daemon ()
  "A tree opened from a search dims what it does not match; a filter's
words go to the daemon and its lines replace the snippets."
  (let ((rows (romacs-mail-tests--tree-rows))
        (romacs-mail-tests--capabilities ["search" "tag" "status" "configure" "tree" "filter" "hits" "show"]))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (pcase method
            ("tree" (romacs-agent-rpc-result
                     id (if (gethash "query" params)
                            (romacs-agent-rpc-object "rows" rows "matches" [2 5] "terms" ["reply"])
                          (romacs-agent-rpc-object "rows" rows))))
            ("filter" (romacs-agent-rpc-result
                       id (romacs-agent-rpc-object
                           "thread" 7
                           "matches" (if (equal (gethash "words" params) ["dee"])
                                         (vector (romacs-agent-rpc-object "id" 4 "snippet" "goes deeper" "spans" [[5 8]]))
                                       []))))
            ("show" (romacs-agent-rpc-result id (romacs-agent-rpc-object "messages" [])))
            (_ (romacs-mail-tests--default-handler method params id))))
      (save-window-excursion
        (delete-other-windows)
        (romacs-mail-show 7 "reply or last")
        (should (romacs-mail-tests--wait (lambda () romacs-mail-tree--query-matches)))
        (should (equal (gethash "query" (cadr (assoc "tree" fake-requests))) "reply or last"))
        ;; Every row shows, the unmatched dim; point on the first match; n to the next.
        (should (= (length romacs-mail-tree--visible) 5))
        (should (equal (sort (hash-table-keys romacs-mail-tree--context) #'<) '(1 3 4)))
        (should (eql (romacs-mail-tree--id-at-point) 2))
        (should-not romacs-mail-tree--viewer)
        ;; Pressing RET opens the message with the query's words marked.
        (let ((tree (current-buffer)))
          (romacs-mail-tree-show-message)
          (should (equal romacs-mail-show-terms '("reply")))
          (romacs-mail-show-quit)
          (should (eq (current-buffer) tree)))
        (romacs-mail-tree-next-matching)
        (should (eql (romacs-mail-tree--id-at-point) 5))
        (should (string-match-p "reply or last · 2 marked" (romacs-mail-tree--header-line)))
        (should (string-match-p "L unmark" (substring-no-properties (romacs-mail-tree--header-line))))
        (should (equal (romacs-mail-tree--marked-terms) '("reply")))
        ;; A filter asks the daemon and shows its line.
        (romacs-mail-tree--set-filter "dee")
        (should (romacs-mail-tests--wait (lambda () (eql (romacs-mail-tree--id-at-point) 4))))
        (should (equal (mapcar (lambda (r) (gethash "id" r)) romacs-mail-tree--visible) '(1 2 4)))
        (should (string-match-p "goes deeper" (aref (funcall romacs-mail-tree--format 2) 4)))
        (should (equal (romacs-mail-tree--marked-terms) '("dee")))
        ;; Empty tag filter clears cleanly without setting `tag:'.
        (romacs-mail-tree-filter-by-tag "")
        (should-not romacs-mail-tree--filter)
        (should (= (length romacs-mail-tree--visible) 5))
        (should (gethash 1 romacs-mail-tree--context))
        ;; `L' clears filter, only-author, and search-match dimming in one press.
        (setq romacs-mail-tree--only "Ann")
        (romacs-mail-tree-clear-filter)
        (should-not (romacs-mail-tree--searching-p))
        (should (= (length romacs-mail-tree--visible) 5))
        (should (= (hash-table-count romacs-mail-tree--context) 0))
        (should-not (string-match-p "L clear filter" (substring-no-properties (romacs-mail-tree--header-line))))
        ;; Reopen from search to check stepping over dim rows from the opened message.
        (romacs-mail-show 7 "reply or last")
        (should (romacs-mail-tests--wait (lambda () romacs-mail-tree--query-matches)))
        ;; From the opened message, n and p step over the dim rows, as in the tree.
        (romacs-mail-tree--goto 2)
        (let ((tree (current-buffer)))
          (romacs-mail-tree-show-message)
          (romacs-mail-show-next)
          (should (eql romacs-mail-show--message-id 5))
          (should (eql (with-current-buffer tree (romacs-mail-tree--id-at-point)) 5))
          (romacs-mail-show-previous)
          (should (eql romacs-mail-show--message-id 2))
          (should (eql (with-current-buffer tree (romacs-mail-tree--id-at-point)) 2))
          (romacs-mail-show-quit)
          (should (eq (current-buffer) tree)))
        ;; Filtered, left and opened again from another search: as new.
        (romacs-mail-tree--set-filter "dee")
        (should (romacs-mail-tests--wait (lambda () (eql (romacs-mail-tree--id-at-point) 4))))
        (setq romacs-mail-tree--only "Ann"
              romacs-mail-tree--collapsed (make-hash-table :test #'eql))
        (dotimes (id 10) (puthash id t romacs-mail-tree--collapsed))
        (let ((tree (current-buffer)))
          (setq fake-requests nil)
          (romacs-mail-show 7 "deeper")
          (should (eq (current-buffer) tree))
          (should (romacs-mail-tests--wait (lambda () (assoc "tree" fake-requests))))
          (should (romacs-mail-tests--wait (lambda () romacs-mail-tree--query-matches)))
          (should-not (or romacs-mail-tree--filter romacs-mail-tree--only romacs-mail-tree--found))
          (should (equal (romacs-mail-tree--marked-terms) '("reply")))
          (should (= (length romacs-mail-tree--visible) 5)))))))

(ert-deftest romacs-mail-search-same-rows-again-keep-the-row-at-point ()
  "A live list whole at its limit is kept on RET as it is; the same
search again, as for changed mail, keeps the row at point."
  (let ((romacs-mail-tests--capabilities ["search" "count" "tag" "status" "configure"]))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (pcase method
            ("search" (romacs-agent-rpc-result
                       id (apply #'romacs-agent-rpc-object
                                 "from" "threads" "where" :null "args" [] "search" 4 "terms" []
                                 (and (gethash "limit" params) (list "total" 3)))))
            (_ (romacs-mail-tests--default-handler method params id))))
      (romacs-mail-connect)
      (should (romacs-mail-tests--wait #'romacs-mail-connected-p))
      (save-window-excursion
        (delete-other-windows)
        (cl-letf (((symbol-function 'romacs-mail-read-query)
                   (lambda (_prompt _initial on-change)
                     (funcall on-change "subject")
                     (should (romacs-mail-tests--wait
                              (lambda () (with-current-buffer (window-buffer (selected-window))
                                           romacs-mail-search--source))))
                     "subject")))
          (romacs-mail-search (romacs-mail-search-read "Mail search: ")))
        (romacs-mail-tests--wait (lambda () nil) 0.2)
        ;; All three threads came with the live search: none asked again.
        (should (= 1 (cl-count "search" fake-requests :key #'car :test #'equal)))
        (should-not romacs-mail-search--partial)
        (should (romacs-mail-tests--wait (lambda () (eql (plist-get (romacs-mail-search--current-meta) :id) 1))))
        (romacs-list-next 1)
        (should (eql (plist-get (romacs-mail-search--current-meta) :id) 2))
        (fake-send-event "changed" (romacs-agent-rpc-object "threads" [3]))
        (should (romacs-mail-tests--wait
                 (lambda () (= 2 (cl-count "search" fake-requests :key #'car :test #'equal)))))
        (romacs-mail-tests--wait (lambda () nil) 0.3)
        (should (eql (plist-get (romacs-mail-search--current-meta) :id) 2))))))

(ert-deftest romacs-mail-home-quiet-zeros-and-empty-tags ()
  ;; Nothing waiting is quiet; a count of mail waiting stands out.
  (should (eq (get-text-property 0 'face (romacs-mail-home--format-count 0 nil)) 'romacs-ui-muted))
  (should (eq (get-text-property 0 'face (romacs-mail-home--format-count 3 nil)) 'romacs-mail-count))
  (should (eq (get-text-property 0 'face (romacs-mail-home--format-count 3 t)) 'romacs-ui-muted))
  ;; No tag with a thread: `No tags', or `...' while the index is built.
  (with-temp-buffer
    (let ((romacs-mail--tag-counts '(("inbox" . 0))))
      (romacs-mail-home--insert-tags)
      (should (string-search "  No tags\n" (buffer-string)))
      (erase-buffer)
      (setq-local romacs-mail-home--indexing t)
      (romacs-mail-home--insert-tags)
      (should (string-search "  ...\n" (buffer-string))))))

;;; HTML email rendering in romacs-browser tests

(ert-deftest romacs-mail-html-policy-csp-and-hardening ()
  (let ((romacs-mail-html-allow-scripts nil)
        (romacs-mail-html-allow-remote-media nil)
        (romacs-mail-html-block-forms t))
    (let* ((def (romacs-mail-html-policy))
           (rem (romacs-mail-html-policy t))
           (csp-def (romacs-mail-html-csp def))
           (csp-rem (romacs-mail-html-csp rem)))
      (should (equal def '(:allow-scripts nil :allow-remote-media nil :block-forms t)))
      (should (equal rem '(:allow-scripts nil :allow-remote-media t :block-forms t)))
      (should (string-match-p "default-src 'none'" csp-def))
      (should (string-match-p "object-src 'none'" csp-def))
      (should (string-match-p "frame-src 'none'" csp-def))
      (should (string-match-p "connect-src 'none'" csp-def))
      (should (string-match-p "base-uri 'none'" csp-def))
      (should (string-match-p "img-src data:;" csp-def))
      (should (string-match-p "style-src 'unsafe-inline' data:;" csp-def))
      (should (string-match-p "font-src data:;" csp-def))
      (should (string-match-p "media-src data:;" csp-def))
      (should (string-match-p "script-src 'none'" csp-def))
      (should (string-match-p "form-action 'none'" csp-def))
      (should (string-match-p "img-src data: https: http:" csp-rem))
      (should (string-match-p "style-src 'unsafe-inline' data: https: http:" csp-rem))
      (should (string-match-p "font-src data: https: http:" csp-rem))
      (should (string-match-p "media-src data: https: http:" csp-rem))
      (should (string-match-p "script-src 'none'" csp-rem)))
    (let ((csp-js-local (romacs-mail-html-csp '(:allow-scripts t :allow-remote-media nil :block-forms nil)))
          (csp-js-remote (romacs-mail-html-csp '(:allow-scripts t :allow-remote-media t :block-forms t))))
      (should (string-match-p "script-src 'unsafe-inline' data:\\'" csp-js-local))
      (should-not (string-match-p "form-action" csp-js-local))
      (should (string-match-p "script-src 'unsafe-inline' data: https: http:" csp-js-remote)))
    (let* ((hostile (concat "<!-- <head> --><html><HEAD>"
                            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src *\">"
                            "<META content=\"0;url=https://evil.test\" HTTP-EQUIV='refresh'>"
                            "<meta\fhttp-equiv=refresh content=\"0;url=https://evil.test\">"
                            "<meta a\"b=\"x>\" http-equiv=refresh content=0>"
                            "<meta a\"b><meta x=foo=bar\"baz>"
                            "<meta http-equiv=\"&#114;efresh\" content=\"0\">"
                            "<me<base href=\"https://evil.test/\">ta http-equiv=refresh content=0>"
                            "<link rel=\"preconnect\" href=\"https://track.test/\">"
                            "<li<base>nk rel=dns-prefetch href=\"//track.test\">"
                            "<meta name=\"viewport\" content=\"width=device-width\">"
                            "<base href=\"https://evil.test/\">"
                            "<script type=\"text/javascript\">\nalert(1);\n</script>"
                            "</HEAD><body><p>Safe</p><basefont size=\"3\"></body></html>"))
           (hardened (romacs-mail-html-harden hostile (romacs-mail-html-policy)))
           (with-rem (romacs-mail-html-harden hostile (romacs-mail-html-policy t)))
           (with-js (romacs-mail-html-harden hostile '(:allow-scripts t :allow-remote-media nil :block-forms t)))
           (frag (romacs-mail-html-harden "<p>Hello</p><script>x()</script>" (romacs-mail-html-policy))))
      (should-not (string-match-p "evil\\.test" hardened))
      (should-not (string-match-p "track\\.test" hardened))
      (should-not (string-match-p "<link" hardened))
      (should-not (string-match-p "refresh" hardened))
      (should-not (string-match-p "<script" hardened))
      (should-not (string-match-p "alert(1)" hardened))
      (should-not (string-match-p "default-src \\*" hardened))
      (should-not (string-match-p "name=\"viewport\"" hardened))
      (should (string-match-p "<p>Safe</p>" hardened))
      ;; Only our three preamble <meta tags survive, and body stays intact.
      (let ((pos 0) (metas 0))
        (while (setq pos (string-search "<meta" (downcase hardened) pos))
          (setq metas (1+ metas) pos (+ pos 5)))
        (should (= metas 3)))
      (should (string-match-p "track\\.test" with-rem))
      (should (string-match-p "<basefont size=\"3\">" hardened))
      (should (string-prefix-p "<meta charset=\"utf-8\">" hardened))
      (should (< (string-search "Content-Security-Policy" hardened) (string-search "<!--" hardened)))
      (should (string-match-p "<meta name=\"referrer\" content=\"no-referrer\">" hardened))
      (should (string-match-p "alert(1)" with-js))
      (should (string-prefix-p "<!doctype html><html><head>" frag))
      (should (string-match-p "<body><p>Hello</p></body></html>\\'" frag)))
    ;; Plain-text preview via shr must inhibit remote image fetching.
    (let ((inhibited nil))
      (cl-letf (((symbol-function 'shr-render-region)
                 (lambda (_beg _end &optional _buf) (setq inhibited shr-inhibit-images))))
        (romacs-mail-show--html-to-text "<img src=\"https://track.test/p.gif\">"))
      (should (eq inhibited t)))))

(ert-deftest romacs-mail-html-open-toggle-row-and-cleanup ()
  (let* ((romacs-mail-tests--capabilities
          ["search" "count" "show" "part" "html" "tag" "send" "sync" "status" "configure"])
         (romacs-mail-html-display 'on-demand)
         (romacs-mail-html-window 'same)
         (opened-urls nil)
         (other-urls nil)
         (seq 0))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (pcase method
            ("show"
             (romacs-agent-rpc-result
              id (romacs-agent-rpc-object
                  "messages"
                  (vector
                   (romacs-agent-rpc-object
                    "id" 20 "message_id" "m20@example.org" "date" 1764900100
                    "from" "Alice <alice@example.org>" "to" "me@example.org" "cc" ""
                    "subject" "Plain Only" "tags" ["inbox"] "path" ""
                    "body" "Just text." "body_file" :null
                    "has_html" :false "encrypted" :false "signed" :false "attachments" [])
                   (romacs-agent-rpc-object
                    "id" 21 "message_id" "m21@example.org" "date" 1764900200
                    "from" "Bob <bob@example.org>" "to" "me@example.org" "cc" ""
                    "subject" "Rich Newsletter" "tags" ["inbox" "unread"] "path" ""
                    "body" "Plain fallback." "body_file" :null
                    "has_html" t "encrypted" :false "signed" :false "attachments" [])))))
            ("html"
             (setq seq (1+ seq))
             (let* ((dir (expand-file-name "romacs/mail/tmp" (getenv "XDG_RUNTIME_DIR")))
                    (file (expand-file-name (format "html-%s-%d.html" (gethash "message" params) seq) dir)))
               (make-directory dir t)
               (with-temp-file file (insert "<html><body>Newsletter</body></html>"))
               (romacs-agent-rpc-result id (romacs-agent-rpc-object "path" file))))
            (_ (romacs-mail-tests--default-handler method params id))))
      (cl-letf (((symbol-function 'romacs-browser-cef-runtime) (lambda () "/fake/cef"))
                ((symbol-function 'romacs-browser-open-url)
                 (lambda (url &optional new-buffer)
                   (push (cons url new-buffer) opened-urls)
                   (if new-buffer (generate-new-buffer "*web*") (current-buffer))))
                ((symbol-function 'romacs-browser-other-window)
                 (lambda (url)
                   (push url other-urls)
                   (generate-new-buffer "*web*"))))
        (save-window-excursion
          (let ((romacs-mail-thread-view 'flat))
            (romacs-mail-show 5))
          (let ((show-buf (get-buffer "*romacs-mail-thread: 5*")))
            (should (romacs-mail-tests--wait
                     (lambda ()
                       (with-current-buffer show-buf (= (length romacs-mail-show--messages) 2)))))
            (with-current-buffer show-buf
              ;; Plain message (20) has no HTML row and errors on H.
              (goto-char (point-min))
              (should-error (romacs-mail-html-open) :type 'user-error)
              ;; TAB lands on the HTML row of message 21; it has mouse bindings and RET opens it.
              (romacs-mail-show-next-button)
              (should (get-text-property (point) 'romacs-mail-html))
              (let ((km (get-text-property (point) 'keymap)))
                (should (keymapp km))
                (should (eq (keymap-lookup km "<mouse-1>") #'romacs-mail-html--click))
                (should (eq (keymap-lookup km "<mouse-2>") #'romacs-mail-html--click)))
              (should (string-match-p "HTML view" (buffer-substring-no-properties (pos-bol) (pos-eol))))
              (romacs-mail-show-open-or-toggle)
              (should (romacs-mail-tests--wait (lambda () (= (length opened-urls) 1))))
              (let* ((html-req (cl-find "html" fake-requests :key #'car :test #'equal))
                     (params (cadr html-req))
                     (html-buf (get-buffer "*Mail HTML: Rich Newsletter*"))
                     (first-file (with-current-buffer html-buf romacs-mail-html--temp-file)))
                (should (eql (gethash "message" params) 21))
                (should (eq (gethash "allow_scripts" params) :false))
                (should (eq (gethash "allow_remote_media" params) :false))
                (should (eq (gethash "block_forms" params) t))
                (should (string-prefix-p "file://" (caar opened-urls)))
                (should html-buf)
                (should (buffer-local-value 'romacs-mail-html-view-mode html-buf))
                (should (file-exists-p first-file))
                ;; Toggle remote media flips allow_remote_media, reloads, and deletes old temp file.
                (with-current-buffer html-buf
                  (romacs-mail-html-toggle-remote-media))
                (should (romacs-mail-tests--wait (lambda () (= (length opened-urls) 2))))
                (let* ((toggle-req (car (cl-remove-if-not (lambda (r) (equal (car r) "html")) fake-requests)))
                       (tparams (cadr toggle-req))
                       (second-file (with-current-buffer html-buf romacs-mail-html--temp-file)))
                  (should (eq (gethash "allow_remote_media" tparams) t))
                  (should (eq (gethash "allow_scripts" tparams) :false))
                  (should (buffer-local-value 'romacs-mail-html--remote-media html-buf))
                  (should-not (file-exists-p first-file))
                  (should (file-exists-p second-file))
                  ;; Killing the browser buffer deletes its temp file.
                  (kill-buffer html-buf)
                  (should-not (file-exists-p second-file))))
              ;; Temp cleanup refuses to delete files outside the mail tmp dir.
              (let ((outside (make-temp-file "rmail-outside-" nil ".html")))
                (unwind-protect
                    (progn
                      (romacs-mail-html--delete-temp outside)
                      (should (file-exists-p outside)))
                  (ignore-errors (delete-file outside))))
              ;; Prefix arg C-u H allows remote media while keeping scripts disabled; window 'other works.
              (let ((romacs-mail-html-window 'other))
                (romacs-mail-html-open '(4)))
              (should (romacs-mail-tests--wait (lambda () (= (length other-urls) 1))))
              (let* ((pref-req (car (cl-remove-if-not (lambda (r) (equal (car r) "html")) fake-requests)))
                     (pparams (cadr pref-req)))
                (should (eq (gethash "allow_remote_media" pparams) t))
                (should (eq (gethash "allow_scripts" pparams) :false))))))))))

(ert-deftest romacs-mail-html-cleans-up-custom-daemon-files ()
  "Release custom daemon files on reload, kill and rejected replies."
  (let ((romacs-mail-tests--capabilities ["html" "configure"])
        (romacs-mail-html-window 'same)
        (msg (romacs-agent-rpc-object "id" 30 "subject" "Custom" "has_html" t))
        files browser)
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (if (equal method "html")
              (let* ((dir (expand-file-name "custom" runtime))
                     (file (expand-file-name (format "html-30-123-%d.html" id) dir)))
                (make-directory dir t)
                (with-temp-file file (insert "rendered"))
                (push file files)
                (romacs-agent-rpc-result id (romacs-agent-rpc-object "path" file "tmp_dir" dir)))
            (romacs-mail-tests--default-handler method params id)))
      (cl-letf (((symbol-function 'romacs-browser-cef-runtime) (lambda () "/fake/cef"))
                ((symbol-function 'romacs-browser-open-url)
                 (lambda (_url &optional fresh)
                   (if fresh (setq browser (generate-new-buffer "*web*")) (current-buffer)))))
        (romacs-mail-html-open-message msg)
        (should (romacs-mail-tests--wait (lambda () browser)))
        (let ((first (car files)) (other (expand-file-name "custom/other.html" runtime)))
          (with-temp-file other (insert "unrelated"))
          (should (file-exists-p first))
          (with-current-buffer browser (romacs-mail-html-toggle-remote-media))
          (should (romacs-mail-tests--wait
                   (lambda () (buffer-local-value 'romacs-mail-html--remote-media browser))))
          (should-not (file-exists-p first))
          (should (file-exists-p (car files)))
          (kill-buffer browser)
          (should-not (file-exists-p (car files)))
          (romacs-mail-html-open-message msg nil nil (list :buffer (current-buffer) :window nil))
          (should (romacs-mail-tests--wait
                   (lambda () (and (= (length files) 3) (not (file-exists-p (car files)))))))
          (romacs-mail-html--delete-temp other (file-name-directory other))
          (should (file-exists-p other)))))))

(ert-deftest romacs-mail-html-browser-failure-releases-only-the-unopened-file ()
  "Discard failed opens and reloads without losing the previous document."
  (let* ((romacs-mail-html-window 'same)
         (romacs-mail--conn nil)
         (msg (romacs-agent-rpc-object "id" 30 "subject" "Failure" "has_html" t))
         (dir (make-temp-file "rmail-failed" t))
         (old (expand-file-name "html-30-123-1.html" dir))
         (new (expand-file-name "html-30-123-2.html" dir))
         (browser (generate-new-buffer "*web*"))
         callback failure)
    (cl-letf (((symbol-function 'romacs-browser-cef-runtime) (lambda () "/fake/cef"))
              ((symbol-function 'romacs-mail-request)
               (lambda (_method _params cb) (setq callback cb)))
              ((symbol-function 'romacs-browser-open-url)
               (lambda (_url &optional _fresh)
                 (if failure (signal failure '("Browser stopped")) browser))))
      (unwind-protect
          (progn
            (with-temp-file old (insert "old"))
            (romacs-mail-html-open-message msg)
            (funcall callback (romacs-agent-rpc-object "path" old "tmp_dir" dir) nil)
            (dolist (action '(open reload))
              (dolist (reason '(error quit))
                (with-temp-file new (insert "new"))
                (if (eq action 'open)
                    (romacs-mail-html-open-message msg)
                  (with-current-buffer browser (romacs-mail-html-toggle-remote-media)))
                (setq failure reason)
                (should (eq reason
                            (condition-case err
                                (funcall callback (romacs-agent-rpc-object "path" new "tmp_dir" dir) nil)
                              ((error quit) (car err)))))
                (should-not (file-exists-p new))
                (should (file-exists-p old))
                (should (equal old (buffer-local-value 'romacs-mail-html--temp-file browser)))
                (should-not (buffer-local-value 'romacs-mail-html--remote-media browser))))
            (kill-buffer browser)
            (should-not (file-exists-p old)))
        (when (buffer-live-p browser) (kill-buffer browser))
        (delete-directory dir t)))))

(ert-deftest romacs-mail-html-reload-owns-the-buffer-returned-after-page-close ()
  "A replacement browser owns the new document and its remote-media setting."
  (require 'romacs-browser-mode)
  (let* ((romacs-mail-html-window 'same)
         (romacs-mail--conn nil)
         (msg (romacs-agent-rpc-object "id" 30 "subject" "Closed" "has_html" t))
         (dir (make-temp-file "rmail-closed" t))
         (old (expand-file-name "html-30-123-1.html" dir))
         (new (expand-file-name "html-30-123-2.html" dir))
         (original (generate-new-buffer "*web*"))
         (replacement (generate-new-buffer "*web*"))
         (browsers (list original replacement))
         callback)
    (cl-letf (((symbol-function 'romacs-browser-cef-runtime) (lambda () "/fake/cef"))
              ((symbol-function 'romacs-mail-request)
               (lambda (_method _params cb) (setq callback cb)))
              ((symbol-function 'romacs-browser-make-buffer) (lambda (_url) (pop browsers))))
      (unwind-protect
          (save-window-excursion
            (dolist (buf browsers) (with-current-buffer buf (romacs-browser-mode)))
            (with-temp-file old (insert "old"))
            (with-temp-file new (insert "new"))
            (romacs-mail-html-open-message msg)
            (funcall callback (romacs-agent-rpc-object "path" old "tmp_dir" dir) nil)
            (with-current-buffer original
              (should-not romacs-browser-page)
              (romacs-mail-html-toggle-remote-media))
            (funcall callback (romacs-agent-rpc-object "path" new "tmp_dir" dir) nil)
            (with-current-buffer replacement
              (should romacs-mail-html-view-mode)
              (should (eq romacs-mail-html--message msg))
              (should romacs-mail-html--remote-media)
              (should (equal romacs-mail-html--temp-file new)))
            (should-not (buffer-local-value 'romacs-mail-html--remote-media original))
            (kill-buffer original)
            (should-not (file-exists-p old))
            (should (file-exists-p new))
            (kill-buffer replacement)
            (should-not (file-exists-p new)))
        (dolist (buf (list original replacement))
          (when (buffer-live-p buf) (kill-buffer buf)))
        (delete-directory dir t)))))

(defun romacs-mail-tests--html-show-result (id)
  "Return a single HTML message for the show request for ID."
  (romacs-agent-rpc-object
   "messages"
   (vector (romacs-agent-rpc-object
            "id" id "message_id" (format "m%d@example.org" id) "date" 1764900300
            "from" "Carol <carol@example.org>" "to" "me@example.org" "cc" ""
            "subject" "Visit" "tags" ["inbox"] "path" ""
            "body" "Fallback" "body_file" :null
            "has_html" t "encrypted" :false "signed" :false "attachments" []))))

(ert-deftest romacs-mail-html-revisiting-a-message-invalidates-its-first-open ()
  "Only the latest visit may open HTML, even with an intervening tag refresh."
  (let* ((romacs-mail-html-display 'browser)
         (romacs-mail-html-window 'other)
         (romacs-mail--conn nil)
         (dir (make-temp-file "rmail-visits" t))
         (old (expand-file-name "html-1-1.html" dir))
         (new (expand-file-name "html-1-2.html" dir))
         (viewer (generate-new-buffer " *mail visits*"))
         opened shows html)
    (cl-letf (((symbol-function 'romacs-mail-html--tmp-dir) (lambda () dir))
              ((symbol-function 'romacs-browser-cef-runtime) (lambda () "/fake/cef"))
              ((symbol-function 'romacs-browser-other-window)
               (lambda (_) (car (push (generate-new-buffer "*web*") opened))))
              ((symbol-function 'romacs-mail-request)
               (lambda (method _params callback)
                 (pcase method ("show" (push callback shows)) ("html" (push callback html))))))
      (unwind-protect
          (save-window-excursion
            (switch-to-buffer viewer)
            (with-temp-file old (insert "first"))
            (with-temp-file new (insert "second"))
            (romacs-mail-show-message-in viewer 10 1 nil)
            (funcall (pop shows) (romacs-mail-tests--html-show-result 1) nil)
            (romacs-mail-show-message-in viewer 10 2 nil)
            (romacs-mail-show-message-in viewer 10 1 nil)
            (funcall (pop html) (romacs-agent-rpc-object "path" old) nil)
            (should-not opened)
            (should-not (file-exists-p old))
            (funcall (cadr shows) (romacs-mail-tests--html-show-result 2) nil)
            (funcall (pop shows) (romacs-mail-tests--html-show-result 1) nil)
            (with-current-buffer viewer (romacs-mail-show-refresh))
            (funcall (pop shows) (romacs-mail-tests--html-show-result 1) nil)
            (funcall (pop html) (romacs-agent-rpc-object "path" new) nil)
            (should (= (length opened) 1))
            (should (equal new (buffer-local-value 'romacs-mail-html--temp-file (car opened)))))
        (mapc #'kill-buffer opened)
        (kill-buffer viewer)
        (delete-directory dir t)))))

(ert-deftest romacs-mail-html-auto-open-policy-and-refresh ()
  (let* ((romacs-mail-tests--capabilities
          ["search" "count" "show" "part" "html" "tag" "send" "sync" "status" "configure"])
         (opened 0)
         (cef-available t))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (pcase method
            ("show"
             (romacs-agent-rpc-result
              id (romacs-agent-rpc-object
                  "messages"
                  (vector (romacs-agent-rpc-object
                           "id" 30 "message_id" "m30@example.org" "date" 1764900300
                           "from" "Carol <carol@example.org>" "to" "me@example.org" "cc" ""
                           "subject" "Auto Open" "tags" ["inbox" "unread"] "path" ""
                           "body" "Fallback" "body_file" :null
                           "has_html" t "encrypted" :false "signed" :false "attachments" [])))))
            ("html"
             (let* ((dir (expand-file-name "romacs/mail/tmp" (getenv "XDG_RUNTIME_DIR")))
                    (file (expand-file-name "html-30-1.html" dir)))
               (make-directory dir t)
               (with-temp-file file (insert "<html><body>Auto</body></html>"))
               (romacs-agent-rpc-result id (romacs-agent-rpc-object "path" file))))
            (_ (romacs-mail-tests--default-handler method params id))))
      (cl-letf (((symbol-function 'romacs-browser-cef-runtime) (lambda () (and cef-available "/fake/cef")))
                ((symbol-function 'romacs-browser-open-url)
                 (lambda (_url &optional _new) (setq opened (1+ opened)) (generate-new-buffer "*web*"))))
        (save-window-excursion
          (let ((romacs-mail-thread-view 'flat)
                (romacs-mail-html-display 'browser))
            (romacs-mail-show 8)
            (should (romacs-mail-tests--wait (lambda () (= opened 1))))
            ;; Live `changed' refresh must NOT re-open HTML automatically.
            (let ((show-before (cl-count "show" fake-requests :key #'car :test #'equal)))
              (fake-send-event "changed" (romacs-agent-rpc-object "threads" [8]))
              (should (romacs-mail-tests--wait
                       (lambda () (> (cl-count "show" fake-requests :key #'car :test #'equal) show-before))))
              (accept-process-output nil 0.05)
              (should (= opened 1)))
            ;; Without CEF runtime, auto-open stays in plain text without calling `html'.
            (setq cef-available nil)
            (let ((html-before (cl-count "html" fake-requests :key #'car :test #'equal)))
              (romacs-mail-show 9)
              (should (romacs-mail-tests--wait
                       (lambda ()
                         (when-let* ((b (get-buffer "*romacs-mail-thread: 9*")))
                           (with-current-buffer b (= (length romacs-mail-show--messages) 1))))))
              (accept-process-output nil 0.05)
              (should (= (cl-count "html" fake-requests :key #'car :test #'equal) html-before))
              (should (= opened 1)))
            ;; With `on-demand', auto-open never fires even when CEF is present.
            (setq cef-available t)
            (let ((romacs-mail-html-display 'on-demand)
                  (html-before (cl-count "html" fake-requests :key #'car :test #'equal)))
              (romacs-mail-show 10)
              (should (romacs-mail-tests--wait
                       (lambda ()
                         (when-let* ((b (get-buffer "*romacs-mail-thread: 10*")))
                           (with-current-buffer b (= (length romacs-mail-show--messages) 1))))))
              (accept-process-output nil 0.05)
              (should (= (cl-count "html" fake-requests :key #'car :test #'equal) html-before))
              (should (= opened 1)))))))))

(ert-deftest romacs-mail-html-crypto-local-hardening-and-permissions ()
  (let* ((runtime (make-temp-file "rmail-chtml-" t))
         (eml (expand-file-name "enc.eml" runtime))
         (process-environment (cons (concat "XDG_RUNTIME_DIR=" runtime) process-environment))
         (opened-urls nil)
         (rpc-called nil))
    (unwind-protect
        (progn
          (with-temp-file eml (insert "From: Alice <alice@example.org>\n\nencrypted"))
          (cl-letf (((symbol-function 'mm-dissect-buffer)
                     (lambda (&rest _)
                       (let ((b (generate-new-buffer " *html-part*"))
                             (ctl (propertize "multipart/encrypted" 'gnus-info "Good signature")))
                         (with-current-buffer b
                           (insert "<p>Secret</p><script>steal()</script><base href=\"https://x.test/\">"))
                         (list ctl (list b '("text/html") nil nil nil nil nil nil)))))
                    ((symbol-function 'mm-destroy-parts)
                     (lambda (h)
                       (when (and (listp h) (listp (cadr h)) (buffer-live-p (car (cadr h))))
                         (kill-buffer (car (cadr h))))))
                    ((symbol-function 'romacs-mail-request)
                     (lambda (&rest _) (setq rpc-called t)))
                    ((symbol-function 'romacs-browser-cef-runtime) (lambda () "/fake/cef"))
                    ((symbol-function 'romacs-browser-open-url)
                     (lambda (url &optional new-buffer)
                       (push url opened-urls)
                       (if new-buffer (generate-new-buffer "*web*") (current-buffer)))))
            (with-temp-buffer
              (romacs-mail-show-mode)
              (let ((msg (romacs-agent-rpc-object
                          "id" 77 "from" "Alice <alice@example.org>" "to" "me@example.org"
                          "subject" "PGP HTML" "date" 1764900100 "tags" ["inbox"]
                          "path" eml "body" "" "body_file" :null
                          "has_html" :false "encrypted" t "signed" t "attachments" [])))
                (setq romacs-mail-show--thread-id 77
                      romacs-mail-show--messages (list msg)
                      romacs-mail-show--expanded (romacs-mail-show--initial-expanded (list msg)))
                (romacs-mail-show--render)
                (should (text-property-not-all (point-min) (point-max) 'romacs-mail-html nil))
                (let ((buf (romacs-mail-html-open)))
                  (unwind-protect
                      (progn
                        (should-not rpc-called)
                        (should (= (length opened-urls) 1))
                        (should (buffer-live-p buf))
                        (let* ((file (buffer-local-value 'romacs-mail-html--temp-file buf))
                               (content (with-temp-buffer (insert-file-contents file) (buffer-string))))
                          (should (= (logand (file-modes file) #o777) #o600))
                          (should (string-match-p "Secret" content))
                          (should-not (string-match-p "steal()" content))
                          (should-not (string-match-p "x\\.test" content))
                          (should (string-match-p "Content-Security-Policy" content))
                          (with-current-buffer buf
                            (romacs-mail-html-toggle-remote-media))
                          (let* ((file2 (buffer-local-value 'romacs-mail-html--temp-file buf))
                                 (content2 (with-temp-buffer (insert-file-contents file2) (buffer-string))))
                            (should-not (file-exists-p file))
                            (should (string-match-p "img-src data: https: http:" content2))
                            (kill-buffer buf)
                            (should-not (file-exists-p file2)))))
                    (when (buffer-live-p buf) (kill-buffer buf))))))))
      (delete-directory runtime t))))

(ert-deftest romacs-mail-html-signed-exit-no-cef-and-stale-auto-open ()
  ;; Signed-only (non-encrypted) HTML with has_html=t uses daemon RPC for CID inlining.
  (let ((signed-msg (romacs-agent-rpc-object "id" 50 "has_html" t "encrypted" :false "signed" t))
        (enc-msg (romacs-agent-rpc-object "id" 51 "has_html" :false "encrypted" t "signed" t)))
    (should-not (romacs-mail-html--use-local-p signed-msg "<p>signed</p>"))
    (should (romacs-mail-html--use-local-p enc-msg "<p>secret</p>")))
  ;; Without CEF, explicit open stays in plain text without requesting daemon or leaking temp files.
  (let ((rpc-called nil)
        (toasts nil))
    (cl-letf (((symbol-function 'romacs-browser-cef-runtime) (lambda () nil))
              ((symbol-function 'romacs-mail-request) (lambda (&rest _) (setq rpc-called t)))
              ((symbol-function 'romacs-layer-notify) (lambda (text &optional kind) (push (cons text kind) toasts))))
      (romacs-mail-html-open-message (romacs-agent-rpc-object "id" 52 "has_html" t "encrypted" :false))
      (should-not rpc-called)
      (should (cl-some (lambda (x) (string-match-p "plain-text" (car x))) toasts))))
  ;; kill-emacs-hook cleanup deletes temp files owned by live buffers; stale auto-open discards temp file.
  (let* ((runtime (make-temp-file "rmail-exit-" t))
         (process-environment (cons (concat "XDG_RUNTIME_DIR=" runtime) process-environment))
         (dir (expand-file-name "romacs/mail/tmp" runtime)))
    (unwind-protect
        (progn
          (make-directory dir t)
          (should (memq #'romacs-mail-html--cleanup-all kill-emacs-hook))
          (let ((f1 (expand-file-name "html-exit-1.html" dir))
                (b (generate-new-buffer "*Mail HTML: Exit*")))
            (unwind-protect
                (progn
                  (with-temp-file f1 (insert "<p>x</p>"))
                  (with-current-buffer b
                    (romacs-mail-html-view-mode 1)
                    (setq romacs-mail-html--temp-file f1))
                  (romacs-mail-html--cleanup-all)
                  (should-not (file-exists-p f1)))
              (when (buffer-live-p b) (kill-buffer b))))
          ;; Stale auto-open origin (nil window or switched window) deletes temp file and never opens.
          (let ((f2 (expand-file-name "html-stale-2.html" dir))
                (f3 (expand-file-name "html-unread-3.html" dir))
                (opened nil)
                (show-buf (generate-new-buffer "*romacs-mail-thread: stale*")))
            (unwind-protect
                (save-window-excursion
                  (with-temp-file f2 (insert "<p>stale</p>"))
                  (with-temp-file f3 (insert "<p>unread</p>"))
                  (with-current-buffer show-buf
                    (romacs-mail-show-mode)
                    (setq romacs-mail-show--thread-id 60 romacs-mail-show--message-id nil
                          romacs-mail-show--generation 2))
                  (cl-letf (((symbol-function 'romacs-browser-cef-runtime) (lambda () "/fake/cef"))
                            ((symbol-function 'romacs-browser-open-url)
                             (lambda (_url &optional _new) (setq opened (1+ (or opened 0))) (generate-new-buffer "*web*"))))
                    ;; Nil window is rejected even when buffer is live.
                    (should-not
                     (romacs-mail-html--display-file
                      f2 (romacs-agent-rpc-object "id" 60 "subject" "Stale")
                      (romacs-mail-html-policy) nil 'same
                      (list :buffer show-buf :window nil :valid-p (lambda () t))))
                    (should-not opened)
                    (should-not (file-exists-p f2))
                    ;; Unread read-tag `changed' bumps generation while same thread stays shown -> still opens.
                    (pop-to-buffer-same-window show-buf)
                    (let ((win (selected-window)))
                      (with-current-buffer show-buf (setq romacs-mail-show--generation 3))
                      (let ((b3 (romacs-mail-html--display-file
                                 f3 (romacs-agent-rpc-object "id" 60 "subject" "Unread")
                                 (romacs-mail-html-policy) nil 'same
                                 (list :buffer show-buf :window win
                                       :valid-p (lambda ()
                                                  (and (eql (buffer-local-value 'romacs-mail-show--thread-id show-buf) 60)
                                                       (eql (buffer-local-value 'romacs-mail-show--message-id show-buf) nil)))))))
                        (should (eql opened 1))
                        (when (buffer-live-p b3) (kill-buffer b3))
                        (should-not (file-exists-p f3))))))
              (when (buffer-live-p show-buf) (kill-buffer show-buf)))))
      (delete-directory runtime t))))

(ert-deftest romacs-mail-search-single-message-opens-directly ()
  "Opening a one-message thread from search shows its body directly;
multi-message threads and explicit tree commands still open tree view."
  (let ((romacs-mail-thread-view 'tree))
    (romacs-mail-tests--with-daemon
        (lambda (method params id)
          (pcase method
            ("search"
             (let ((q (gethash "query" params)))
               (if (equal q "beta")
                   (romacs-agent-rpc-result
                    id (romacs-agent-rpc-object
                        "from" "threads" "where" "id = ?" "args" [2] "terms" ["beta"]))
                 (romacs-mail-tests--default-handler method params id))))
            ("show"
             (romacs-agent-rpc-result
              id (romacs-agent-rpc-object
                  "messages"
                  (vector (romacs-agent-rpc-object
                           "id" 20 "message_id" "m20@example.org" "date" 1764900200
                           "from" "Bob <bob@example.org>" "to" "me@example.org" "cc" ""
                           "subject" "Beta Subject" "tags" ["inbox" "unread"] "path" ""
                           "body" "Hello from Beta shop." "body_file" :null
                           "has_html" :false "encrypted" :false "signed" :false "attachments" [])))))
            ("tree"
             (romacs-agent-rpc-result
              id (romacs-agent-rpc-object
                  "rows" (vector (romacs-mail-tests--tree-row
                                  20 nil 0 "Bob <bob@example.org>" '("inbox") "Hello" "Beta Subject" nil)))))
            (_ (romacs-mail-tests--default-handler method params id))))
      (save-window-excursion
        (delete-other-windows)
        (romacs-mail-search "beta")
        (let ((search-buf (get-buffer "*romacs-mail-search: beta*")))
          (should (romacs-mail-tests--wait
                   (lambda ()
                     (with-current-buffer search-buf
                       (and romacs-mail-search--source
                            (eql (plist-get (romacs-mail-search--current-meta) :id) 2))))))
          (should (eq (current-buffer) search-buf))
          (romacs-mail-search-show-thread)
          (should (derived-mode-p 'romacs-mail-show-mode))
          (should (romacs-mail-tests--wait
                   (lambda () (string-match-p "Hello from Beta shop\\." (buffer-string)))))
          (should (equal romacs-mail-show-terms '("beta")))
          (should (cl-some (lambda (ov) (overlay-get ov 'romacs-mail-term))
                           (overlays-in (point-min) (point-max))))
          (should (romacs-mail-tests--wait
                   (lambda ()
                     (cl-some (lambda (r)
                                (and (equal (car r) "tag")
                                     (equal (gethash "query" (cadr r)) "thread:2")
                                     (equal (gethash "remove" (cadr r)) ["unread"])))
                              fake-requests))))
          (romacs-mail-show-quit)
          (should (eq (current-buffer) search-buf)))
        (romacs-mail-search "tag:inbox")
        (let ((inbox-buf (get-buffer "*romacs-mail-search: tag:inbox*")))
          (should (romacs-mail-tests--wait
                   (lambda ()
                     (with-current-buffer inbox-buf
                       (and romacs-mail-search--source
                            (= (length (romacs-list-shown-rows)) 2))))))
          ;; Multi-message thread 1 still opens in tree view.
          (should (eq (current-buffer) inbox-buf))
          (should (eql (plist-get (romacs-mail-search--current-meta) :id) 1))
          (romacs-mail-search-show-thread)
          (should (derived-mode-p 'romacs-mail-tree-mode))
          (quit-window)
          ;; Single-message thread 2 opens directly and clears stale search terms.
          (should (eq (current-buffer) inbox-buf))
          (romacs-list-next 1)
          (should (eql (plist-get (romacs-mail-search--current-meta) :id) 2))
          (romacs-mail-search-show-thread)
          (should (derived-mode-p 'romacs-mail-show-mode))
          (should (romacs-mail-tests--wait
                   (lambda () (string-match-p "Hello from Beta shop\\." (buffer-string)))))
          (should-not romacs-mail-show-terms)
          (should-not (cl-some (lambda (ov) (overlay-get ov 'romacs-mail-term))
                               (overlays-in (point-min) (point-max))))
          (romacs-mail-show-quit)
          ;; Explicit `z' still opens a single-message thread in tree view.
          (should (eq (current-buffer) inbox-buf))
          (romacs-mail-search-tree)
          (should (derived-mode-p 'romacs-mail-tree-mode)))))))

(ert-deftest romacs-mail-error-event-is-reported ()
  "A daemon `error' event reaches the user as an error notification."
  (let (seen)
    (cl-letf (((symbol-function 'romacs-mail--notify)
               (lambda (text &optional kind &rest _) (push (list text kind) seen))))
      (let ((params (make-hash-table :test 'equal)))
        (puthash "op" "spam-train" params)
        (puthash "message" "busy" params)
        (romacs-mail--handle-event "error" params)))
    (should (equal seen '(("Mail spam-train failed: busy" error))))))

(provide 'romacs-mail-tests)
;;; romacs-mail-tests.el ends here

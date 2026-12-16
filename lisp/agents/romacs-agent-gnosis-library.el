;;; romacs-agent-gnosis-library.el --- Gnosis document library as an MCP tool -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; `gnosis_library': the Gnosis document library (gnosis-library.el,
;; with its index and citation peers) as one action-dispatched MCP tool.
;; Agents list and filter sources, inspect one with its index status
;; and backlinks, queue background indexing, and search indexed text.
;; Each hit carries the document file and physical page to read with
;; `document_read', its printed page label and an Org citation.
;;
;; The catalog stays read-only here: nothing adds, relocates or opens a
;; source, and nothing changes windows or focus.  Each action loads only
;; the Gnosis libraries it needs, on its first call.

;;; Code:
(require 'cl-lib)
(require 'romacs-agent-gnosis-mcp)

(declare-function gnosis-library-sources "gnosis-library" ())
(declare-function gnosis-library-source "gnosis-library" (id))
(declare-function gnosis-library-index "gnosis-library-index" (id))
(declare-function gnosis-library-index-status "gnosis-library-index" (id))
(declare-function gnosis-library-index-statuses "gnosis-library-index" (sources))
(declare-function gnosis-library-index-error "gnosis-library-index" (id))
(declare-function gnosis-library-search "gnosis-library-index" (text &optional ids limit))
(declare-function gnosis-library-citation "gnosis-library-cite" (id page))
(declare-function gnosis-library-backlinks "gnosis-library-cite" (id))

(defconst romacs-agent-gnosis-library--fields
  '(:id :title :author :year :edition :identifier :tags :file :node-file)
  "Catalog keys a source answers with, in this order.")

(defconst romacs-agent-gnosis-library--list-limit 50 "Sources `list' answers by default.")
(defconst romacs-agent-gnosis-library--search-limit 20 "Hits `search' answers by default.")

(defun romacs-agent-gnosis-library--need (&rest libraries)
  "Load each feature of LIBRARIES, or signal `user-error' naming a missing one."
  (dolist (feature libraries)
    (unless (require feature nil t)
      (user-error "%s is not available in this Romacs" feature))))

(defun romacs-agent-gnosis-library--source-json (source)
  "Return SOURCE's catalog fields as a JSON-ready plist.
Fields keep `romacs-agent-gnosis-library--fields' order, absent ones are
left out, and the tag list becomes an array."
  (cl-loop for key in romacs-agent-gnosis-library--fields
           for value = (plist-get source key)
           when value
           append (list key (if (eq key :tags) (vconcat value) value))))

(defun romacs-agent-gnosis-library--status (id &optional status)
  "Return the JSON plist of source ID's index STATUS, asked for when nil.
A failed source's plist also gives the failure's reason."
  (let ((status (or status (gnosis-library-index-status id))))
    (append (list :status (symbol-name status))
            (when (eq status 'failed)
              (list :error (gnosis-library-index-error id))))))

(defun romacs-agent-gnosis-library--matches-p (source tag title)
  "Return non-nil when SOURCE carries TAG and its title contains TITLE.
A nil TAG or TITLE matches every source; both compare ignoring case."
  (and (or (null tag) (member-ignore-case tag (plist-get source :tags)))
       (or (null title)
           (let ((case-fold-search t))
             (string-match-p (regexp-quote title) (or (plist-get source :title) ""))))))

(defun romacs-agent-gnosis-library--listed (source statuses)
  "Return SOURCE's catalog fields and index status, read from hash table STATUSES."
  (let ((id (plist-get source :id)))
    (append (romacs-agent-gnosis-library--source-json source)
            (romacs-agent-gnosis-library--status id (gethash id statuses)))))

(defun romacs-agent-gnosis-library--id (arguments)
  "Return ARGUMENTS' required source id, refusing an empty one."
  (let ((id (romacs-agent-gnosis--req-string arguments "id")))
    (when (string-empty-p (string-trim id)) (user-error "id must not be empty"))
    id))

(defun romacs-agent-gnosis-library--known (id)
  "Return the catalog plist of source ID, or signal `user-error'."
  (romacs-agent-gnosis-library--need 'gnosis-library)
  (or (gnosis-library-source id)
      (user-error "Unknown library source %s: find it with action list" id)))

(defun romacs-agent-gnosis-library--list (arguments)
  "Answer the sources matching ARGUMENTS' optional tag and title, up to limit.
Each answers its index status, asked for the page of sources at once."
  (romacs-agent-gnosis-library--need 'gnosis-library 'gnosis-library-index)
  (let* ((tag (romacs-mcp-arg arguments "tag"))
         (title (romacs-mcp-arg arguments "title"))
         (limit (or (romacs-agent-gnosis--pos-limit arguments) romacs-agent-gnosis-library--list-limit))
         (found (seq-filter (lambda (source) (romacs-agent-gnosis-library--matches-p source tag title))
                            (gnosis-library-sources)))
         (page (seq-take found limit))
         (statuses (gnosis-library-index-statuses page)))
    (list :total (length found)
          :sources (vconcat (mapcar (lambda (source) (romacs-agent-gnosis-library--listed source statuses))
                                    page)))))

(defun romacs-agent-gnosis-library--source (arguments)
  "Answer ARGUMENTS' source id: its catalog fields, index status and backlinks."
  (let* ((id (romacs-agent-gnosis-library--id arguments))
         (source (romacs-agent-gnosis-library--known id)))
    (romacs-agent-gnosis-library--need 'gnosis-library-index 'gnosis-library-cite)
    (let ((links (gnosis-library-backlinks id)))
      (append (romacs-agent-gnosis-library--source-json source)
              (romacs-agent-gnosis-library--status id)
              (list :backlinks (list :nodes (vconcat (plist-get links :nodes))
                                     :themata (vconcat (mapcar #'number-to-string
                                                               (plist-get links :themata)))))))))

(defun romacs-agent-gnosis-library--index (arguments)
  "Queue background indexing of ARGUMENTS' source id and answer its status."
  (let ((id (romacs-agent-gnosis-library--id arguments)))
    (romacs-agent-gnosis-library--known id)
    (romacs-agent-gnosis-library--need 'gnosis-library-index)
    (gnosis-library-index id)
    (cl-list* :id id (romacs-agent-gnosis-library--status id))))

(defun romacs-agent-gnosis-library--file (id files)
  "Return the document file of source ID, memoized in hash table FILES."
  (with-memoization (gethash id files)
    (plist-get (gnosis-library-source id) :file)))

(defun romacs-agent-gnosis-library--hit (hit files)
  "Return search HIT with its source's file, looked up through FILES, and citation."
  (let ((id (plist-get hit :id))
        (page (plist-get hit :page)))
    (list :id id :page page :label (plist-get hit :label)
          :file (romacs-agent-gnosis-library--file id files)
          :citation (gnosis-library-citation id page)
          :snippet (plist-get hit :snippet))))

(defun romacs-agent-gnosis-library--search (arguments)
  "Answer hits of ARGUMENTS' literal text, scoped to optional ids, up to limit.
An explicit empty ids array scopes the search to no source: no hits."
  (let* ((text (romacs-agent-gnosis--req-string arguments "text"))
         (scope (gethash "ids" arguments))
         (ids (romacs-agent-gnosis--list scope #'stringp "ids"))
         (limit (or (romacs-agent-gnosis--pos-limit arguments) romacs-agent-gnosis-library--search-limit))
         (files (make-hash-table :test #'equal)))
    (when (string-empty-p (string-trim text)) (user-error "text must not be empty"))
    (romacs-agent-gnosis-library--need 'gnosis-library 'gnosis-library-index 'gnosis-library-cite)
    (let ((hits (unless (equal scope []) (gnosis-library-search text ids limit))))
      (list :total (length hits)
            :hits (vconcat (mapcar (lambda (hit) (romacs-agent-gnosis-library--hit hit files)) hits))))))

(defun romacs-agent-gnosis-library--dispatch (action arguments)
  "Dispatch `gnosis_library' ACTION with JSON ARGUMENTS."
  (pcase action
    ("list" (romacs-agent-gnosis-library--list arguments))
    ("source" (romacs-agent-gnosis-library--source arguments))
    ("index" (romacs-agent-gnosis-library--index arguments))
    ("search" (romacs-agent-gnosis-library--search arguments))))

(romacs-agent-gnosis--register
 "gnosis_library"
 "Browse and search the Gnosis document library (read-only catalog; never opens, shows or focuses \
anything). Actions: list (sources {id, title, author, year, edition, identifier, tags, file, node-file, \
status, error}; optional tag such as a course or exam, title substring, limit default 50), source (one \
source by id: its fields, status, error, and backlinks {nodes: Org node IDs, themata: thema IDs as \
decimal strings, for gnosis_content fetch}), index (queue background text indexing of source id; answers \
its status), search (literal phrase in indexed text; optional ids array scopes it to those sources, an \
empty one to none; limit default 20; each hit has id, page (physical, 1-based), label (printed page label \
or null), snippet, citation (Org link) and file). status is ready|pending|missing|stale|failed|unindexed; \
error is a failed source's reason. Search finds only ready sources: index the others first. Read a hit's \
page with document_read: file, pages \"PAGE\"."
 '(("list" "tag" "title" "limit") ("source" "id") ("index" "id") ("search" "text" "ids" "limit"))
 '(("tag" . "string") ("title" . "string") ("limit" . "integer") ("id" . "string")
   ("text" . "string") ("ids" . "array"))
 #'romacs-agent-gnosis-library--dispatch)

(provide 'romacs-agent-gnosis-library)
;;; romacs-agent-gnosis-library.el ends here

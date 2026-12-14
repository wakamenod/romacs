;;; romacs-browser-mode-tests.el --- The keyboard-driven page  -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; The pure parts (URLs, history, labels, key states) run anywhere.  The
;; page tests run the real helper on the system's CEF, headless: the
;; helper named by ROMACS_BROWSER_TEST_HELPER (else `romacs-browser'
;; beside Romacs) and a CEF at /usr/lib/cef; without them they skip.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'romacs-test-cef (expand-file-name "romacs-test-cef" (file-name-directory (or load-file-name buffer-file-name))))
(require 'seq)
(require 'romacs-browser-mode)

(declare-function romacs-browser--key "prims/browser.rs" (id event &optional editing))
(declare-function romacs-browser--text "prims/browser.rs" (id string))
(declare-function romacs-browser-page-state "prims/browser.rs" (id))
(declare-function romacs-browser--bind-surface "prims/browser.rs" (id))
(declare-function romacs-browser--unbind-surface "prims/browser.rs" (id surface))

;;;; URLs

(ert-deftest romacs-browser-url-input-becomes-a-url ()
  "Typed text is a URL, a host, an engine's search or the default's."
  (let ((romacs-browser-default-search-engine "ddg"))
    (should (equal (romacs-browser-url-from-input " https://gnu.org/x ") "https://gnu.org/x"))
    (should (equal (romacs-browser-url-from-input "about:blank") "about:blank"))
    (should (equal (romacs-browser-url-from-input "data:text/html,<p>hi there</p>") "data:text/html,<p>hi there</p>"))
    (should (equal (romacs-browser-url-from-input "DATA:text/plain,a b") "DATA:text/plain,a b"))
    (should (equal (romacs-browser-url-from-input "file:///tmp/a.html") "file:///tmp/a.html"))
    (should (equal (romacs-browser-url-from-input "gnu.org") "https://gnu.org"))
    (should (equal (romacs-browser-url-from-input "en.wikipedia.org/wiki/Emacs?a=1") "https://en.wikipedia.org/wiki/Emacs?a=1"))
    (should (equal (romacs-browser-url-from-input "localhost:8080/x") "http://localhost:8080/x"))
    (should (equal (romacs-browser-url-from-input "127.0.0.1") "http://127.0.0.1"))
    (should (equal (romacs-browser-url-from-input "w Emacs Lisp") "https://en.wikipedia.org/wiki/Special:Search?search=Emacs%20Lisp"))
    (should (equal (romacs-browser-url-from-input "gh romacs") "https://github.com/search?q=romacs"))
    (should (equal (romacs-browser-url-from-input "emacs lisp") "https://duckduckgo.com/?q=emacs%20lisp"))
    (should (equal (romacs-browser-url-from-input "emacs") "https://duckduckgo.com/?q=emacs"))
    (should (equal (romacs-browser-url-from-input "x.y z") "https://duckduckgo.com/?q=x.y%20z"))
    (dolist (query '("about: emacs" "javascript: closures" "node.js/express tutorial"
                     "https://foo.com review" "cargo.toml? how to specify features"))
      (should (equal (romacs-browser-url-from-input query)
                     (concat "https://duckduckgo.com/?q=" (url-hexify-string query)))))
    (should-error (romacs-browser-url-from-input "  ") :type 'user-error)
    (let ((romacs-browser-default-search-engine "none"))
      (should-error (romacs-browser-url-from-input "emacs") :type 'user-error))))

;;;; History

(defmacro romacs-browser-tests--with-history (&rest body)
  "Run BODY with a fresh, unread history in a temporary file `file'."
  (declare (indent 0))
  `(let* ((file (make-temp-file "romacs-browser-history"))
          (romacs-browser-history-file file)
          (romacs-browser--history nil)
          (romacs-browser--history-cells (make-hash-table :test #'equal))
          (romacs-browser--history-loaded nil)
          (romacs-browser--history-lines 0))
     (unwind-protect (progn ,@body) (delete-file file))))

(defun romacs-browser-tests--lines (file)
  "FILE's lines."
  (with-temp-buffer (insert-file-contents file) (split-string (buffer-string) "\n" t)))

(ert-deftest romacs-browser-history-appends-and-dedupes ()
  "Visits append sanitised lines; the history read is newest first, each
URL once, capped; about: and data: are not recorded."
  (romacs-browser-tests--with-history
    (romacs-browser-history-add "https://a.example/" "A\tone\ntwo\r")
    (romacs-browser-history-add "https://b.example/" "B")
    (romacs-browser-history-add "data:text/html,x" "D")
    (romacs-browser-history-add "about:blank" "")
    (romacs-browser-history-add "https://a.example/" "A again")
    (should (equal (romacs-browser-tests--lines file)
                   '("https://a.example/\tA one two " "https://b.example/\tB" "https://a.example/\tA again")))
    (should-not romacs-browser--history-loaded)
    (should (equal (romacs-browser-history) '(("https://a.example/" . "A again") ("https://b.example/" . "B"))))
    (romacs-browser-history-add "https://c.example/" "C")
    (should (equal (mapcar #'car (romacs-browser-history)) '("https://c.example/" "https://a.example/" "https://b.example/")))
    (let ((romacs-browser-history-max 1) (romacs-browser--history-loaded nil))
      (should (equal (romacs-browser-history) '(("https://c.example/" . "C")))))))

(ert-deftest romacs-browser-history-url-stays-one-line ()
  "A URL with a tab, newline or return is written as one line, those
percent-encoded."
  (romacs-browser-tests--with-history
    (romacs-browser-history-add "https://a.example/x\ty\nz\r" "A")
    (should (equal (romacs-browser-tests--lines file) '("https://a.example/x%09y%0Az%0D\tA")))))

(ert-deftest romacs-browser-exceptions-set-rebuilds-the-route-maps ()
  "Setting an exception list through Customize or `setopt' drops the
keymaps built from the old one; an event of a page the buffer no longer
shows is ignored."
  (let ((romacs-browser--route-maps '(insert . passthrough))
        (romacs-browser-insert-exceptions romacs-browser-insert-exceptions))
    (customize-set-variable 'romacs-browser-insert-exceptions '("C-x"))
    (should-not romacs-browser--route-maps))
  (with-temp-buffer
    (setq-local romacs-browser-page 2)
    (cl-letf (((symbol-function 'romacs-browser--retitle) (lambda (&rest _) (error "Retitled"))))
      (romacs-browser--on-event 1 'state '(:title "Old")))))

(ert-deftest romacs-browser-history-compacts-past-twice-the-cap ()
  "A file of more than twice the cap is rewritten with the kept entries,
oldest first; one within it is left as it is."
  (romacs-browser-tests--with-history
    (let ((romacs-browser-history-max 2))
      (with-temp-file file (dolist (n '(1 2 3 2 1)) (insert (format "https://%d.example/\tT%d\n" n n))))
      (should (equal (mapcar #'car (romacs-browser-history)) '("https://1.example/" "https://2.example/")))
      (should (equal (romacs-browser-tests--lines file) '("https://2.example/\tT2" "https://1.example/\tT1")))
      (should (= romacs-browser--history-lines 2))
      (romacs-browser-history-add "https://3.example/" "T3")
      (romacs-browser-history-add "https://4.example/" "T4")
      (should (= (length (romacs-browser-tests--lines file)) 4))
      (romacs-browser-history-add "https://5.example/" "T5")
      (should (equal (romacs-browser-tests--lines file) '("https://4.example/\tT4" "https://5.example/\tT5"))))))

(ert-deftest romacs-browser-history-compaction-keeps-other-sessions-visits ()
  "Compaction rewrites the file from a fresh read, so a visit another
session appended after this one read the file survives it, in the file
and in this session's history; the file is replaced, not written in place."
  (romacs-browser-tests--with-history
    (let ((romacs-browser-history-max 3))
      (romacs-browser-history-add "https://1.example/" "T1")
      (should (equal (mapcar #'car (romacs-browser-history)) '("https://1.example/")))
      (let ((inode (file-attribute-inode-number (file-attributes file))))
        (dolist (n '(2 3 4 5)) (romacs-browser-history-add (format "https://%d.example/" n) (format "T%d" n)))
        (write-region "https://other.example/\tOther\n" nil file 'append 'silent)
        (dolist (n '(6 7)) (romacs-browser-history-add (format "https://%d.example/" n) (format "T%d" n)))
        (should-not (equal inode (file-attribute-inode-number (file-attributes file)))))
      (should (equal (romacs-browser-tests--lines file)
                     '("https://other.example/\tOther" "https://6.example/\tT6" "https://7.example/\tT7")))
      (should (equal (mapcar #'car (romacs-browser-history))
                     '("https://7.example/" "https://6.example/" "https://other.example/"))))))

(ert-deftest romacs-browser-history-visit-keeps-the-built-candidates ()
  "A visit puts a new candidate in front and leaves the others as they
were built; a URL visited again is offered once, at its newest place."
  (romacs-browser-tests--with-history
    (romacs-browser-history-add "https://a.example/" "A")
    (romacs-browser-history-add "https://b.example/" "B")
    (let* ((before (romacs-browser--history-candidates))
           (b (car before)))
      (romacs-browser-history-add "https://c.example/" "C")
      (romacs-browser-history-add "https://a.example/" "A2")
      (should (memq b (romacs-browser--history-candidates)))
      (should (equal (romacs-browser-history)
                     '(("https://a.example/" . "A2") ("https://c.example/" . "C") ("https://b.example/" . "B"))))
      (should (equal (all-completions "" (romacs-browser--completion-table (romacs-browser--history-candidates)))
                     '("https://a.example/  A2" "https://c.example/  C" "https://b.example/  B"))))))

(ert-deftest romacs-browser-prompt-offers-bookmarks-then-history ()
  "The URL prompt's candidates are bookmarks then history, each with its
group and title, and choosing one returns its URL."
  (romacs-browser-tests--with-history
    (romacs-browser-history-add "https://h.example/" "Hist")
    (let* ((bookmark-alist '(("Mark" (location . "https://m.example/") (handler . romacs-browser-bookmark-jump))
                             ("File" (filename . "/tmp/x"))))
           (candidates (cl-letf (((symbol-function 'bookmark-maybe-load-default-file) #'ignore))
                         (romacs-browser--candidates))))
      (should (equal (mapcar #'substring-no-properties candidates) '("https://m.example/  Mark" "https://h.example/  Hist")))
      (should (equal (mapcar (lambda (c) (get-text-property 0 'romacs-browser-group c)) candidates) '("Bookmarks" "History")))
      (cl-letf (((symbol-function 'bookmark-maybe-load-default-file) #'ignore)
                ((symbol-function 'completing-read) (lambda (&rest _) "https://h.example/  Hist")))
        (should (equal (romacs-browser-read-url "Open: ") "https://h.example/")))
      (cl-letf (((symbol-function 'bookmark-maybe-load-default-file) #'ignore)
                ((symbol-function 'completing-read) (lambda (&rest _) "https://h.example/  An older title")))
        (should (equal (romacs-browser-read-url "Open: ") "https://h.example/")))
      (cl-letf (((symbol-function 'bookmark-maybe-load-default-file) #'ignore)
                ((symbol-function 'completing-read) (lambda (&rest _) "gh romacs")))
        (should (equal (romacs-browser-read-url "Open: ") "https://github.com/search?q=romacs"))))))

;; Romacs's completion UI, when loaded, reads this.
(defvar romacs-complete-preselect)
(defvar romacs-complete--locals)
(defvar romacs-complete--metadata)
(defvar romacs-complete--index)
(defvar romacs-complete--allow-prompt)
(declare-function romacs-complete--compute "romacs-complete" (input))

(ert-deftest romacs-browser-prompt-preselects-the-typed-text ()
  "The URL prompt reads with the prompt itself selected, so RET opens
the typed text, not the first bookmark or history entry."
  (romacs-browser-tests--with-history
    (romacs-browser-history-add "https://h.example/" "Hist")
    (let ((bookmark-alist '(("Mark" (location . "https://m.example/") (handler . romacs-browser-bookmark-jump))))
          (romacs-complete-preselect 'directory)
          (seen nil))
      (cl-letf (((symbol-function 'bookmark-maybe-load-default-file) #'ignore)
                ((symbol-function 'completing-read)
                 (lambda (&rest _) (setq seen romacs-complete-preselect) "h.example")))
        (should (equal (romacs-browser-read-url "Open: ") "https://h.example")))
      (should (eq seen 'prompt))
      (should (eq romacs-complete-preselect 'directory))
      (when (require 'romacs-complete nil t)
        (let ((table (cl-letf (((symbol-function 'bookmark-maybe-load-default-file) #'ignore))
                       (romacs-browser--completion-table (romacs-browser--candidates)))))
          (with-temp-buffer
            (dolist (var romacs-complete--locals)
              (set (make-local-variable (car var)) (cdr var)))
            (let ((minibuffer-completion-table table)
                  (minibuffer-completion-predicate nil)
                  (minibuffer-default nil)
                  (completion-styles '(substring basic))
                  (completion-category-defaults nil)
                  (completion-category-overrides nil)
                  (romacs-complete-preselect 'prompt))
              (dolist (input '("" "h.example"))
                (let ((state (let ((romacs-complete--metadata (completion-metadata input table nil)))
                               (romacs-complete--compute (cons input (length input))))))
                  (should (alist-get 'romacs-complete--candidates state))
                  (should (eql (alist-get 'romacs-complete--index state) -1))
                  (should (eq (alist-get 'romacs-complete--allow-prompt state) t)))))))))))

;;;; Hint labels and input

(ert-deftest romacs-browser-hint-labels-are-prefix-free ()
  "Labels are as many as asked, distinct, of one length, the shortest
that fits, so none is a prefix of another."
  (dolist (count '(0 1 9 10 81 82 700))
    (let ((labels (romacs-browser-hint-labels count "asdfghjkl")))
      (should (= (length labels) count))
      (should (= (length (delete-dups (copy-sequence labels))) count))
      (should (<= (length (delete-dups (mapcar #'length labels))) 1))
      (when labels
        (should (= (length (car labels)) (cond ((<= count 9) 1) ((<= count 81) 2) (t 3)))))))
  (should (equal (romacs-browser-hint-labels 3 "ab") '("aa" "ab" "ba")))
  (should (equal (romacs-browser-hint-labels 3 "aab") '("aa" "ab" "ba")))
  (should (equal (romacs-browser-hint-labels 1 "a") '("a")))
  (should-error (romacs-browser-hint-labels 2 "aa") :type 'user-error)
  (should-error (romacs-browser-hint-labels 1 "") :type 'user-error))

(ert-deftest romacs-browser-hint-step-reads-keys ()
  "A hint character extends the typed text, DEL drops one, C-g and ESC
cancel, and other keys change nothing."
  (should (equal (romacs-browser--hint-step "a" ?s "asdf") "as"))
  (should (equal (romacs-browser--hint-step "as" 127 "asdf") "a"))
  (should (equal (romacs-browser--hint-step "" 'backspace "asdf") ""))
  (should (eq (romacs-browser--hint-step "a" 7 "asdf") 'cancel))
  (should (eq (romacs-browser--hint-step "a" 'escape "asdf") 'cancel))
  (should-not (romacs-browser--hint-step "a" ?z "asdf"))
  (should-not (romacs-browser--hint-step "a" 'up "asdf")))

;;;; Key states

(ert-deftest romacs-browser-key-states-follow-focus-edges ()
  "A text field's focus enters Insert from Normal and its loss leaves it;
Passthrough ignores both; a load ends in the state its focus calls for.
Each state has its map."
  (with-temp-buffer
    (romacs-browser-mode)
    (setq romacs-browser-page 1)
    (cl-letf (((symbol-function 'romacs-browser-page-state) (lambda (_) '(:url "about:blank")))
              ((symbol-function 'romacs-browser-history-add) #'ignore))
      (should (eq romacs-browser-key-state 'normal))
      (romacs-browser--on-event 1 'state '(:title "T" :editable-focus t))
      (should (eq romacs-browser-key-state 'insert))
      (romacs-browser--on-event 1 'state '(:title "T" :editable-focus t))
      (should (eq romacs-browser-key-state 'insert))
      (romacs-browser--on-event 1 'state '(:title "T" :editable-focus nil))
      (should (eq romacs-browser-key-state 'normal))
      (romacs-browser--on-event 1 'state '(:title "T" :editable-focus t))
      (romacs-browser--on-event 1 'load-finished '(:status 200))
      (should (eq romacs-browser-key-state 'insert))
      (romacs-browser--on-event 1 'state '(:title "T" :editable-focus nil))
      (romacs-browser--on-event 1 'load-finished '(:status 200))
      (should (eq romacs-browser-key-state 'normal))
      (romacs-browser-passthrough)
      (romacs-browser--on-event 1 'state '(:title "T" :editable-focus nil))
      (romacs-browser--on-event 1 'state '(:title "T" :editable-focus t))
      (should (eq romacs-browser-key-state 'passthrough))
      (should (eq (current-local-map) (cdr (romacs-browser--route-maps))))
      (romacs-browser-passthrough)
      (should (eq (current-local-map) romacs-browser-mode-map))
      (should (equal (string-trim (substring-no-properties (romacs-browser--badge))) "Normal"))
      (should (equal (buffer-name) "*web: T*")))))

(ert-deftest romacs-browser-headless-page-shows-why ()
  "A page whose helper runs headless shows the reason, in its face, in
place of the page; the page comes back once it paints, and a gone
page's line stays."
  (with-temp-buffer
    (romacs-browser-mode)
    (setq romacs-browser--view '((640 . 480) (1.0 . 1.0) 1.0 nil t))
    (romacs-browser--draw)
    (should (eq (car (get-text-property (point-min) 'display)) 'surface))
    (romacs-browser-view-headless "No device imports its frames.")
    (should (equal (buffer-string) "No device imports its frames."))
    (should (eq (get-text-property (point-min) 'face) 'romacs-browser-headless))
    (romacs-browser-view-headless nil)
    (should (eq (car (get-text-property (point-min) 'display)) 'surface))
    (romacs-browser-view-gone "Gone.")
    (romacs-browser-view-headless "No device imports its frames.")
    (should (equal (buffer-string) "Gone."))))

;; The page fills the window; the buffer's cursor would sit on it.
(ert-deftest romacs-browser-mode-draws-no-cursor ()
  "A browser buffer draws no cursor over its page."
  (with-temp-buffer
    (romacs-browser-mode)
    (should-not cursor-type)))

(ert-deftest romacs-browser-keymaps-route-keys ()
  "Normal binds the command keys, C-q quotes one key and unbound keys go
to the page; Insert sends printing and editing keys and keeps C-x, M-x,
C-h, C-g, C-q and ESC; Passthrough sends ESC and keeps C-c C-j."
  (let ((insert (car (romacs-browser--route-maps)))
        (pass (cdr (romacs-browser--route-maps))))
    (should (eq (lookup-key romacs-browser-mode-map "f") 'romacs-browser-follow-hint))
    (should (eq (lookup-key romacs-browser-mode-map "o") 'romacs-browser-open))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "C-l")) 'romacs-browser-open))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "M-l")) 'romacs-browser-open-new-buffer))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "C-n")) 'romacs-browser-scroll-line-down))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "C-p")) 'romacs-browser-scroll-line-up))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "C-b")) 'romacs-browser-scroll-left))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "C-f")) 'romacs-browser-scroll-right))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "C-r")) 'romacs-browser-find-backward))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "C-c C-u")) 'romacs-browser-copy-url))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "C-c C-l")) 'romacs-browser-copy-hint-url))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "C-c C-i")) 'romacs-browser-insert))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "C-c C-r")) 'romacs-browser-reload))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "C-q")) 'romacs-browser-send-next-key))
    (should (eq (lookup-key romacs-browser-mode-map [tab]) 'romacs-browser-send-key))
    (should (eq (lookup-key romacs-browser-mode-map [down]) 'romacs-browser-send-key))
    (should (eq (lookup-key romacs-browser-mode-map [escape]) 'romacs-browser-send-key))
    (should (eq (lookup-key romacs-browser-mode-map "0") 'romacs-browser-send-key))
    (should (eq (lookup-key romacs-browser-mode-map [remap self-insert-command]) 'romacs-browser-send-key))
    (with-temp-buffer
      (romacs-browser-mode)
      (should (eq (key-binding "k") 'romacs-browser-send-key))
      (should (eq (key-binding "j") 'romacs-browser-send-key))
      (should (eq (key-binding "0") 'romacs-browser-send-key))
      (should (eq (key-binding "?") 'romacs-browser-send-key))
      (should (eq (key-binding "f") 'romacs-browser-follow-hint))
      (should (eq (key-binding (kbd "C-q")) 'romacs-browser-send-next-key)))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "C-y")) 'romacs-browser-yank))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "M-y")) 'romacs-browser-yank-from-kill-ring))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "M-w")) 'romacs-browser-kill-ring-save))
    (should (eq (lookup-key romacs-browser-mode-map (kbd "C-w")) 'romacs-browser-kill-region))
    (should (eq (lookup-key romacs-browser-mode-map [remap yank]) 'romacs-browser-yank))
    (should (eq (lookup-key romacs-browser-mode-map [remap yank-from-kill-ring]) 'romacs-browser-yank-from-kill-ring))
    (should (eq (lookup-key romacs-browser-mode-map [remap kill-ring-save]) 'romacs-browser-kill-ring-save))
    (should (eq (lookup-key romacs-browser-mode-map [remap kill-region]) 'romacs-browser-kill-region))
    (should (eq (lookup-key insert "z") 'romacs-browser-send-key))
    (should (eq (lookup-key insert [down]) 'romacs-browser-send-key))
    (should (eq (lookup-key insert (kbd "C-y")) 'romacs-browser-yank))
    (should (eq (lookup-key insert (kbd "M-y")) 'romacs-browser-yank-from-kill-ring))
    (should (eq (lookup-key insert (kbd "M-w")) 'romacs-browser-kill-ring-save))
    (should (eq (lookup-key insert (kbd "C-w")) 'romacs-browser-kill-region))
    (should (eq (lookup-key insert (kbd "C-k")) 'romacs-browser-kill-line))
    (should (eq (lookup-key insert [remap yank]) 'romacs-browser-yank))
    (should (eq (lookup-key insert [remap yank-from-kill-ring]) 'romacs-browser-yank-from-kill-ring))
    (should (eq (lookup-key insert [remap kill-ring-save]) 'romacs-browser-kill-ring-save))
    (should (eq (lookup-key insert [remap kill-region]) 'romacs-browser-kill-region))
    (should (eq (lookup-key insert [remap kill-line]) 'romacs-browser-kill-line))
    (should (eq (lookup-key insert (kbd "C-/")) 'romacs-browser-send-key))
    (should (eq (lookup-key insert (kbd "C-S-z")) 'romacs-browser-send-key))
    (should-not (lookup-key insert (kbd "C-x")))
    (should-not (lookup-key insert (kbd "M-x")))
    (should-not (lookup-key insert (kbd "C-h")))
    (should (eq (lookup-key insert (kbd "C-g")) 'romacs-browser-normal))
    (should (eq (lookup-key insert (kbd "C-q")) 'romacs-browser-send-next-key))
    (should (eq (lookup-key insert [escape]) 'romacs-browser-normal))
    (should (eq (lookup-key pass [escape]) 'romacs-browser-send-key))
    (should (eq (lookup-key pass (kbd "C-y")) 'romacs-browser-send-key))
    (should (eq (lookup-key pass (kbd "M-w")) 'romacs-browser-send-key))
    (should (eq (lookup-key pass (kbd "C-w")) 'romacs-browser-send-key))
    (should (eq (lookup-key pass (kbd "C-k")) 'romacs-browser-send-key))
    (should (eq (lookup-key pass (kbd "C-/")) 'romacs-browser-send-key))
    (should (eq (lookup-key pass (kbd "C-S-z")) 'romacs-browser-send-key))
    (should (eq (lookup-key pass (kbd "C-c C-j")) 'romacs-browser-passthrough))))

(ert-deftest romacs-browser-normal-exits-insert-before-blur ()
  "`romacs-browser-normal' switches state and keymap immediately, even if
blurring a hung page is interrupted with C-g, and bounds the blur wait."
  (with-temp-buffer
    (romacs-browser-mode)
    (romacs-browser--set-key-state 'insert)
    (romacs-browser--use-state-map)
    (let ((seen-timeout nil))
      (cl-letf (((symbol-function 'romacs-browser--eval)
                 (lambda (_expr &optional timeout)
                   (setq seen-timeout timeout)
                   (signal 'quit nil))))
        (romacs-browser-normal))
      (should (eq romacs-browser-key-state 'normal))
      (should (eq (current-local-map) romacs-browser-mode-map))
      (should (and (numberp seen-timeout) (<= seen-timeout 0.5))))))

(ert-deftest romacs-browser-find-forward-and-backward ()
  "`romacs-browser-find' and `romacs-browser-find-backward' pass the
expected direction flag to `window.find' and repeat the last query on
empty input."
  (with-temp-buffer
    (romacs-browser-mode)
    (let (calls)
      (cl-letf (((symbol-function 'romacs-browser--eval)
                 (lambda (expr &optional _timeout) (push expr calls) t)))
        (romacs-browser-find "romacs")
        (romacs-browser-find-backward "")
        (romacs-browser-find ""))
      (should (equal (nreverse calls)
                     '("window.find(\"romacs\", false, false, true)"
                       "window.find(\"romacs\", false, true, true)"
                       "window.find(\"romacs\", false, false, true)"))))))

(ert-deftest romacs-browser-buffer-naming-and-custom-format ()
  "New browser buffers start as `*web*' and retitle via `romacs-browser-buffer-name-format'."
  (let (buf)
    (cl-letf (((symbol-function 'romacs-browser-view-open) #'ignore))
      (setq buf (romacs-browser-make-buffer "https://example.com")))
    (unwind-protect
        (with-current-buffer buf
          (should (string-prefix-p "*web*" (buffer-name)))
          (romacs-browser--retitle "Foo")
          (should (equal (buffer-name) "*web: Foo*"))
          (let ((renamed nil))
            (cl-letf (((symbol-function 'rename-buffer)
                       (lambda (&rest _) (setq renamed t))))
              (romacs-browser--retitle "Foo"))
            (should-not renamed))
          (let ((romacs-browser-buffer-name-format "[%s]"))
            (romacs-browser--retitle "Bar")
            (should (equal (buffer-name) "[Bar]"))))
      (when (buffer-live-p buf) (kill-buffer buf)))))

(ert-deftest romacs-browser-header-line-default-and-toggle ()
  "`romacs-browser-show-header-line' defaults to nil and updates live browser buffers when toggled."
  (should-not romacs-browser-show-header-line)
  (let ((buf (generate-new-buffer " *browser-hl-test*")))
    (unwind-protect
        (progn
          (with-current-buffer buf
            (romacs-browser-mode)
            (should-not header-line-format))
          (customize-set-variable 'romacs-browser-show-header-line t)
          (should (equal (buffer-local-value 'header-line-format buf)
                         romacs-browser--header-line-format))
          (customize-set-variable 'romacs-browser-show-header-line nil)
          (should-not (buffer-local-value 'header-line-format buf)))
      (customize-set-variable 'romacs-browser-show-header-line nil)
      (when (buffer-live-p buf) (kill-buffer buf)))))

(ert-deftest romacs-browser-header-line-coordinates-with-float ()
  "A browser page floats its pane header while its URL header line is off,
and embeds the header line while it is on, by `romacs-pane-header--derived'
alone (`float', then `embed', whatever the frame's header line placement): a page's own `romacs-pane-header' is never written, whatever order
`romacs-pane-header-float-modes' and `romacs-browser-show-header-line' are
set in, and the ruler shows over a derived float and gives it back."
  (require 'romacs-pane-header)
  (let ((was-mode (bound-and-true-p romacs-pane-header-mode))
        (saved romacs-pane-header-float-modes)
        (auto (generate-new-buffer " *browser-float-auto*"))
        (manual (generate-new-buffer " *browser-float-manual*"))
        (late nil))
    (unwind-protect
        (progn
          (romacs-pane-header-mode 1)
          (customize-set-variable 'romacs-browser-show-header-line nil)
          (with-current-buffer auto (romacs-browser-mode))
          (with-current-buffer manual (romacs-browser-mode) (setq-local romacs-pane-header 'float))
          (should (eq (buffer-local-value 'romacs-pane-header--derived auto) 'float))
          ;; 1. The URL header line on: the page embeds it; off: floats again.
          (customize-set-variable 'romacs-browser-show-header-line t)
          (should (eq (buffer-local-value 'romacs-pane-header--derived auto) 'embed))
          (should-not (local-variable-p 'romacs-pane-header auto))
          ;; 3. A page's own `float' stands with the header line on.
          (should (eq (buffer-local-value 'romacs-pane-header manual) 'float))
          (customize-set-variable 'romacs-browser-show-header-line nil)
          (should (eq (buffer-local-value 'romacs-pane-header--derived auto) 'float))
          ;; 2. The browser dropped from the float modes, the header line
          ;; on, a page opened, the browser added back: it still embeds.
          (setopt romacs-pane-header-float-modes (remq 'romacs-browser-mode saved))
          (customize-set-variable 'romacs-browser-show-header-line t)
          (setq late (generate-new-buffer " *browser-float-late*"))
          (with-current-buffer late (romacs-browser-mode))
          (setopt romacs-pane-header-float-modes saved)
          (should (eq (buffer-local-value 'romacs-pane-header--derived late) 'embed))
          (should (equal (buffer-local-value 'header-line-format late) romacs-browser--header-line-format))
          (customize-set-variable 'romacs-browser-show-header-line nil)
          ;; 4. The ruler over a derived float, and back.
          (with-current-buffer auto
            (should (romacs-pane-header--automatic-p))
            (let ((romacs-pane-header-column-modes '(ruler-mode)) (ruler-mode t))
              (romacs-pane-header--ruler)
              (should (eq romacs-pane-header t))
              (setq ruler-mode nil)
              (romacs-pane-header--ruler))
            (should (eq romacs-pane-header 'auto))
            (should (eq romacs-pane-header--derived 'float))))
      (customize-set-variable 'romacs-browser-show-header-line nil)
      (setopt romacs-pane-header-float-modes saved)
      (romacs-pane-header-mode (if was-mode 1 -1))
      (dolist (b (list auto manual late))
        (when (buffer-live-p b) (kill-buffer b))))))

(defconst romacs-browser-tests--dir
  (file-name-directory (or load-file-name buffer-file-name))
  "Directory containing this test file.")

(ert-deftest romacs-browser-prefix-map-and-window-prefix ()
  "`C-x w' binds `romacs-browser-prefix-map' with all 8 commands and `C-x W' binds `window-prefix-map'."
  (let ((test-ctl-x (copy-keymap ctl-x-map)))
    (unless (eq (lookup-key test-ctl-x "W") window-prefix-map)
      (let ((win-el (expand-file-name "../../../lisp/window.el" romacs-browser-tests--dir))
            (ctl-x-map test-ctl-x))
        (load win-el nil t)))
    (should (eq (lookup-key test-ctl-x "W") window-prefix-map)))
  (should (eq (lookup-key ctl-x-map "w") romacs-browser-prefix-map))
  (dolist (pair '(("o" . romacs-browser)
                  ("w" . romacs-browser)
                  ("O" . romacs-browser-other-window)
                  ("b" . romacs-browser-switch-buffer)
                  ("s" . romacs-browser-search-words)
                  ("l" . romacs-browser-log)
                  ("u" . romacs-browser-adblock-update)
                  ("a" . romacs-browser-adblock-status)))
    (should (eq (lookup-key romacs-browser-prefix-map (car pair)) (cdr pair))))
  (require 'romacs-popup)
  (should (equal (alist-get 'romacs-browser-prefix-map romacs-popup-prefix-names) "web")))

(ert-deftest romacs-browser-other-window-and-switch-buffer ()
  "`romacs-browser-other-window' sizes to the target window; `romacs-browser-switch-buffer' switches or falls back."
  (save-window-excursion
    (delete-other-windows)
    (let* ((orig-win (selected-window))
           (other-win (split-window-right))
           (opened-win nil)
           (opened-url nil)
           (buf nil))
      (unwind-protect
          (progn
            (cl-letf (((symbol-function 'romacs-browser-view-open)
                       (lambda (u) (setq opened-win (selected-window) opened-url u))))
              (setq buf (romacs-browser-other-window "https://example.com")))
            (should (buffer-live-p buf))
            (should (eq opened-win other-win))
            (should-not (eq opened-win orig-win))
            (should (equal opened-url "https://example.com"))
            (should (eq (window-buffer other-win) buf)))
        (when (buffer-live-p buf) (kill-buffer buf)))))
  ;; Empty browser buffer list delegates interactively to `romacs-browser'.
  (let ((delegated nil))
    (cl-letf (((symbol-function 'buffer-list) (lambda (&rest _) nil))
              ((symbol-function 'romacs-browser)
               (lambda (url) (interactive (list "https://fallback.test")) (setq delegated url))))
      (romacs-browser-switch-buffer)
      (should (equal delegated "https://fallback.test"))))
  ;; Non-empty list reads browser buffers as `switch-to-buffer' does, the
  ;; most recently used first, and honors C-u other-window.
  (let ((b1 (generate-new-buffer "*web: Alpha*"))
        (b2 (generate-new-buffer "*web: Beta*"))
        (other (generate-new-buffer "*not web*"))
        (switched nil)
        (switched-other nil)
        (seen-cands nil)
        (seen-category nil))
    (unwind-protect
        (progn
          (dolist (b (list b1 b2))
            (with-current-buffer b (romacs-browser-mode)))
          (cl-letf (((symbol-function 'buffer-list) (lambda (&rest _) (list b1 other b2)))
                    ((symbol-function 'completing-read)
                     (lambda (_p cands &rest _)
                       (setq seen-cands cands
                             seen-category (completion-metadata-get (completion-metadata "" cands nil) 'category))
                       (cadr cands)))
                    ((symbol-function 'switch-to-buffer) (lambda (b &rest _) (setq switched b)))
                    ((symbol-function 'switch-to-buffer-other-window)
                     (lambda (b &rest _) (setq switched-other b))))
            (romacs-browser-switch-buffer nil)
            (should (equal seen-cands (list (buffer-name b1) (buffer-name b2))))
            (should (eq seen-category 'buffer))
            (should (eq switched b2))
            (should-not switched-other)
            (romacs-browser-switch-buffer '(4))
            (should (eq switched-other b2))))
      (dolist (b (list b1 b2 other))
        (when (buffer-live-p b) (kill-buffer b))))))

;;;; The page in its buffer, on the stand-in helper

(defconst romacs-browser-tests--stub
  (expand-file-name "romacs-browser-resources/stub-helper.py"
                    (file-name-directory (or load-file-name buffer-file-name)))
  "The stand-in helper, which logs the view requests it gets.")

(defmacro romacs-browser-tests--with-stub (&rest body)
  "Run BODY on a fresh stand-in helper whose view requests go to the file
`log'; `dir' is a temporary directory."
  (declare (indent 0))
  `(let* ((dir (make-temp-file "romacs-browser-view-tests" t))
          (log (expand-file-name "requests" dir))
          (cef (expand-file-name "cef" dir))
          (romacs-browser-helper-program romacs-browser-tests--stub)
          (romacs-browser-cef-path (list cef))
          (romacs-browser-history-file (expand-file-name "history" dir)))
     (romacs-test-cef-runtime cef)
     (write-region log nil (expand-file-name "STUB-LOG" (romacs-test-cef-home cef)) nil 'silent)
     (romacs-browser-shutdown)
     (unwind-protect (progn ,@body)
       (romacs-browser-shutdown)
       (romacs-browser--take-events)
       (delete-directory dir t))))

(defun romacs-browser-tests--logged (log line)
  "Whether the stand-in's LOG gets LINE within 10 seconds."
  (romacs-browser-tests--until
   (lambda () (and (file-exists-p log)
                   (member line (with-temp-buffer (insert-file-contents log) (split-string (buffer-string) "\n" t)))))))

(defun romacs-browser-tests--body-size (window)
  "WINDOW's body as the view sizes it, (WIDTH . HEIGHT)."
  (cons (max 32 (window-body-width window t)) (max 32 (window-body-height window t))))

(ert-deftest romacs-browser-view-follows-the-windows ()
  "The buffer's text is the page's display object at its window's size;
a window resize resizes the page; the page is hidden while no window
shows it and focused while the selected one does."
  (romacs-browser-tests--with-stub
    (save-window-excursion
      (delete-other-windows)
      (let* ((size (romacs-browser-tests--body-size (selected-window)))
             (buffer (romacs-browser-make-buffer (romacs-browser-tests--file dir "a.html" "<title>A</title>")))
             (page (buffer-local-value 'romacs-browser-page buffer)))
        (switch-to-buffer buffer)
        (should (equal (get-text-property (point-min) 'display buffer)
                       `(surface :id 0 :width ,(car size) :height ,(cdr size))))
        (should (romacs-browser-tests--logged log (format "open %d %d %d 1" page (* 8 (car size)) (* 16 (cdr size)))))
        (should (romacs-browser-tests--logged log (format "focus %d 1" page)))
        (split-window-horizontally)
        (romacs-browser--sync-views)
        (let ((half (romacs-browser-tests--body-size (selected-window))))
          (should-not (equal half size))
          (should (romacs-browser-tests--logged log (format "resize %d %d %d 1" page (* 8 (car half)) (* 16 (cdr half)))))
          (should (equal (plist-get (cdr (get-text-property (point-min) 'display buffer)) :width) (car half))))
        (other-window 1)
        (switch-to-buffer (get-buffer-create "*scratch*"))
        (romacs-browser--sync-views)
        (should (romacs-browser-tests--logged log (format "focus %d 0" page)))
        (other-window 1)
        (switch-to-buffer (get-buffer-create "*scratch*"))
        (romacs-browser--sync-views)
        (should (romacs-browser-tests--logged log (format "hidden %d 1" page)))
        (switch-to-buffer buffer)
        (romacs-browser--sync-views)
        (should (romacs-browser-tests--logged log (format "hidden %d 0" page)))
        (should (equal (cl-count-if (lambda (line) (string-prefix-p (format "focus %d 1" page) line))
                                    (with-temp-buffer (insert-file-contents log) (split-string (buffer-string) "\n" t)))
                       2))
        (kill-buffer buffer)))))

(defun romacs-browser-tests--in-real-prompt (body)
  "Enter a real `read-from-minibuffer' from the selected window, run BODY
inside its `minibuffer-setup-hook', and exit without waiting on stdin."
  (let ((executing-kbd-macro t)
        (minibuffer-setup-hook
         (cons (lambda ()
                 (throw 'romacs-browser-tests--prompt (funcall body)))
               minibuffer-setup-hook)))
    (catch 'romacs-browser-tests--prompt
      (read-from-minibuffer "Prompt: "))))

(defun romacs-browser-tests--count (log prefix)
  "How many lines of the stand-in's LOG start with PREFIX."
  (cl-count-if (lambda (line) (string-prefix-p prefix line))
               (with-temp-buffer (insert-file-contents log) (split-string (buffer-string) "\n" t))))

(defun romacs-browser-tests--counted (log prefix count)
  "Whether the stand-in's LOG gets COUNT lines starting with PREFIX within
10 seconds."
  (romacs-browser-tests--until (lambda () (= (romacs-browser-tests--count log prefix) count))))

(ert-deftest romacs-browser-view-keeps-its-split-through-a-prompt ()
  "After `C-x 1' then an uneven split, entering a real prompt from the
second split before any sync resizes to that split via
`minibuffer-selected-window' while dropping focus, and leaving the
prompt gives focus back with no further resize.  The splits are side by
side: batch's frame is too short for two heights the view tells apart."
  (romacs-browser-tests--with-stub
    (save-window-excursion
      (delete-other-windows)
      (let* ((buffer (romacs-browser-make-buffer (romacs-browser-tests--file dir "a.html" "<title>A</title>")))
             (page (buffer-local-value 'romacs-browser-page buffer))
             (resize (format "resize %d " page)))
        (switch-to-buffer buffer)
        (let* ((first (selected-window))
               (second (split-window-right 34))
               (size (romacs-browser-tests--body-size second)))
          (should-not (equal size (romacs-browser-tests--body-size first)))
          ;; Select SECOND without syncing first so the buffer's owner is
          ;; still FIRST; only `minibuffer-selected-window' names SECOND.
          (select-window second)
          (should (eq (buffer-local-value 'romacs-browser--owner buffer) first))
          (romacs-browser-tests--in-real-prompt
           (lambda ()
             (should (minibuffer-window-active-p (selected-window)))
             (should (eq (romacs-browser--active-window) second))
             (romacs-browser--sync-views)
             (should (equal (car (buffer-local-value 'romacs-browser--view buffer)) size))))
          (should (romacs-browser-tests--logged log (format "resize %d %d %d 1" page (* 8 (car size)) (* 16 (cdr size)))))
          (should (romacs-browser-tests--logged log (format "focus %d 0" page)))
          (let ((resizes (romacs-browser-tests--count log resize)))
            (romacs-browser--sync-views)
            (should (romacs-browser-tests--counted log (format "focus %d 1" page) 2))
            (should (= (romacs-browser-tests--count log resize) resizes))
            (should (equal (buffer-local-value 'romacs-browser--view buffer) (list size '(8 . 16) 1.0 nil t)))))
        (kill-buffer buffer)))))

(ert-deftest romacs-browser-view-keeps-the-split-that-had-it ()
  "With two uneven splits showing the page's buffer, selecting a third
window showing another buffer leaves the page at the size of the split
it had, not the first window showing it.  The splits are side by side,
as batch's frame is too short for heights the view tells apart."
  (romacs-browser-tests--with-stub
    (save-window-excursion
      (delete-other-windows)
      (let* ((buffer (romacs-browser-make-buffer (romacs-browser-tests--file dir "a.html" "<title>A</title>")))
             (page (buffer-local-value 'romacs-browser-page buffer)))
        (switch-to-buffer buffer)
        (let* ((first (selected-window))
               (second (split-window-right 34))
               (third (split-window-right 38 second))
               (size (romacs-browser-tests--body-size second)))
          (should-not (equal size (romacs-browser-tests--body-size first)))
          (set-window-buffer third (get-buffer-create "*scratch*"))
          (select-window second)
          (romacs-browser--sync-views)
          (should (romacs-browser-tests--logged log (format "resize %d %d %d 1" page (* 8 (car size)) (* 16 (cdr size)))))
          (let ((resizes (romacs-browser-tests--count log (format "resize %d " page))))
            (select-window third)
            (should (eq (get-buffer-window buffer t) first))
            (romacs-browser--sync-views)
            (should (romacs-browser-tests--logged log (format "focus %d 0" page)))
            (should (equal (car (buffer-local-value 'romacs-browser--view buffer)) size))
            (should (= (romacs-browser-tests--count log (format "resize %d " page)) resizes))))
        (kill-buffer buffer)))))

(defun romacs-browser-tests--surface-id ()
  "The surface id of the current buffer's display object, or nil."
  (plist-get (cdr (get-text-property (point-min) 'display)) :id))

(defun romacs-browser-tests--gone (line)
  "Whether the current buffer is the one line LINE, in `romacs-browser-gone',
with no surface."
  (and (null romacs-browser--surface)
       (equal (buffer-string) line)
       (memq 'romacs-browser-gone (ensure-list (get-text-property (point-min) 'face)))))

(ert-deftest romacs-browser-dead-page-frees-its-surface-and-reopens ()
  "A page that crashes, or whose helper ends, frees its surface, and its
buffer shows one line in `romacs-browser-gone' naming the key that opens
it again; that key opens the URL in a new page in the same buffer, with
a new surface.  A page whose start fails dies the same way, and the key
tries again."
  (romacs-browser-tests--with-stub
    (let* ((freed nil) (surfaces 6)
           (url (romacs-browser-tests--file dir "a.html" "<title>A</title>"))
           (bad (expand-file-name "bad-cef" dir)))
      (romacs-test-cef-runtime bad "STUB-ABI")
      (cl-letf (((symbol-function 'romacs-browser--bind-surface) (lambda (_page) (setq surfaces (1+ surfaces))))
                ((symbol-function 'romacs-browser--unbind-surface) (lambda (page surface) (push (cons page surface) freed))))
        (save-window-excursion
          (let* ((buffer (romacs-browser-make-buffer url))
                 (page (buffer-local-value 'romacs-browser-page buffer))
                 (size (romacs-browser-tests--body-size (selected-window))))
            (switch-to-buffer buffer)
            (romacs-browser-wait-load page 30)
            (should (equal (romacs-browser-tests--surface-id) 7))
            (ignore-errors (romacs-browser-call page "Stub.crash" nil 30))
            (should (romacs-browser-tests--until
                     (lambda () (romacs-browser-tests--gone "The page crashed.  g opens it again."))))
            (should (equal freed (list (cons page 7))))
            (should (eq (key-binding "g") 'romacs-browser-reload))
            (romacs-browser-reload)
            (let ((next romacs-browser-page))
              (should-not (eq next page))
              (should (eq (gethash next romacs-browser--buffers) buffer))
              (should-not (gethash page romacs-browser--buffers))
              (should (romacs-browser-tests--logged log (format "open %d %d %d 1" next (* 8 (car size)) (* 16 (cdr size)))))
              (should (equal (romacs-browser-tests--surface-id) 8))
              (should (equal (plist-get (romacs-browser-wait-load next 30) :url) url))
              (should-error (romacs-browser-call next "Stub.exit" nil 30))
              (should (romacs-browser-tests--until
                       (lambda () (romacs-browser-tests--gone "The page is gone: the browser ended.  g opens it again."))))
              (should (equal (car freed) (cons next 8)))
              (let ((romacs-browser-cef-path (list bad)))
                (romacs-browser-reload))
              (let ((failed romacs-browser-page))
                (should-not (eq failed next))
                (should (romacs-browser-tests--until
                         (lambda () (romacs-browser-tests--gone
                                     (concat (plist-get (romacs-browser-status) :error) "  g opens it again.")))))
                (should (string-match-p (concat "\\`The browser could not start\\.\n" (regexp-quote bad) ": ") (buffer-string)))
                (should (equal (car freed) (cons failed 9)))
                (romacs-browser-reload)
                (should-not (eq romacs-browser-page failed))
                (should (equal (plist-get (romacs-browser-wait-load romacs-browser-page 30) :url) url))
                (should (equal (romacs-browser-tests--surface-id) 10))))
            (kill-buffer buffer)
            (should (= (length freed) 4))))))))

(ert-deftest romacs-browser-views-skip-a-page-dead-before-its-death-is-handled ()
  "A window change after the browser was shut down, before the page's
death reached Lisp, tells the dead page nothing and signals nothing."
  (romacs-browser-tests--with-stub
    (save-window-excursion
      (delete-other-windows)
      (let* ((buffer (romacs-browser-make-buffer (romacs-browser-tests--file dir "a.html" "<title>A</title>")))
             (page (buffer-local-value 'romacs-browser-page buffer)))
        (switch-to-buffer buffer)
        (romacs-browser-wait-load page 30)
        (cl-letf (((symbol-function 'romacs-browser--gone) #'ignore))
          (romacs-browser-shutdown)
          (should (romacs-browser-tests--until (lambda () (plist-get (romacs-browser-page-state page) :dead))))
          (split-window-horizontally)
          (romacs-browser--sync-views)
          (should (car (with-current-buffer buffer romacs-browser--view))))
        (kill-buffer buffer)))))

(ert-deftest romacs-browser-reopen-before-the-death-is-handled-frees-the-surface ()
  "`g' on a page that died before its death event reached Lisp frees the
dead page's surface before the new page binds its own."
  (romacs-browser-tests--with-stub
    (let* ((freed nil) (surfaces 6)
           (url (romacs-browser-tests--file dir "a.html" "<title>A</title>")))
      (cl-letf (((symbol-function 'romacs-browser--bind-surface) (lambda (_page) (setq surfaces (1+ surfaces))))
                ((symbol-function 'romacs-browser--unbind-surface) (lambda (page surface) (push (cons page surface) freed))))
        (save-window-excursion
          (let* ((buffer (romacs-browser-make-buffer url))
                 (page (buffer-local-value 'romacs-browser-page buffer)))
            (switch-to-buffer buffer)
            (romacs-browser-wait-load page 30)
            (cl-letf (((symbol-function 'romacs-browser--gone) #'ignore))
              (ignore-errors (romacs-browser-call page "Stub.crash" nil 30))
              (should (romacs-browser-tests--until
                       (lambda () (plist-get (romacs-browser-page-state page) :dead)))))
            (should (equal romacs-browser--surface 7))
            (romacs-browser-reload)
            (should (equal freed (list (cons page 7))))
            (should (equal romacs-browser--surface 8))
            (let ((next romacs-browser-page))
              (kill-buffer buffer)
              (should (equal (car freed) (cons next 8))))))))))

(ert-deftest romacs-browser-pointer-goes-to-the-page-under-it ()
  "A wheel turn, press or drag over a window goes to the page that window
shows, whichever window is selected, at the CSS pixel under the pointer;
a press selects the window."
  (romacs-browser-tests--with-stub
    (save-window-excursion
      (delete-other-windows)
      (let* ((a (romacs-browser-make-buffer (romacs-browser-tests--file dir "a.html" "<title>A</title>")))
             (b (romacs-browser-make-buffer (romacs-browser-tests--file dir "b.html" "<title>B</title>")))
             (page (buffer-local-value 'romacs-browser-page b))
             (cell romacs-browser-text-cell))
        (switch-to-buffer a)
        (let* ((other (split-window-right))
               (at (lambda (x y) (list other 1 (cons x y) 0 nil 1 (cons 0 0) nil (cons 0 0) cell))))
          (set-window-buffer other b)
          (romacs-browser-mouse-wheel (list 'wheel-down (funcall at 3 2)))
          (should (romacs-browser-tests--logged log (format "mouse %d wheel 24 32" page)))
          (romacs-browser-mouse-down (list 'down-mouse-1 (funcall at 3 2)))
          (should (eq (selected-window) other))
          (should (romacs-browser-tests--logged log (format "mouse %d down 24 32" page)))
          (romacs-browser-mouse-up (list 'drag-mouse-1 (funcall at 3 2) (funcall at 5 4)))
          (should (romacs-browser-tests--logged log (format "mouse %d move 40 64" page)))
          (should (romacs-browser-tests--logged log (format "mouse %d up 40 64" page))))
        (kill-buffer a)
        (kill-buffer b)))))

(ert-deftest romacs-browser-mouse-goes-to-the-page-in-every-state ()
  "Every key state sends the mouse buttons, their double and triple
clicks and drags, and the wheel to the page."
  (dolist (state '(normal insert passthrough))
    (let ((map (romacs-browser--state-map state)))
      (dolist (event '(down-mouse-1 double-down-mouse-1 S-down-mouse-3 C-down-mouse-1 M-down-mouse-2))
        (should (eq (lookup-key map (vector event)) 'romacs-browser-mouse-down)))
      (dolist (event '(mouse-1 drag-mouse-1 double-mouse-1 triple-mouse-1 mouse-2 mouse-3))
        (should (eq (lookup-key map (vector event)) 'romacs-browser-mouse-up)))
      (dolist (event '(wheel-up wheel-down wheel-left wheel-right C-wheel-up M-wheel-down))
        (should (eq (lookup-key map (vector event)) 'romacs-browser-mouse-wheel))))))

(ert-deftest romacs-browser-drag-ends-in-its-own-window ()
  "A drag that ends in another window, or outside any, moves and releases
on the page it began on, in that page's window's coordinates, clamped to
its body."
  (romacs-browser-tests--with-stub
    (save-window-excursion
      (delete-other-windows)
      (let* ((buffer (romacs-browser-make-buffer (romacs-browser-tests--file dir "a.html" "<title>A</title>")))
             (page (buffer-local-value 'romacs-browser-page buffer))
             (cell romacs-browser-text-cell))
        (switch-to-buffer buffer)
        (let* ((left (selected-window))
               (right (split-window-right))
               (at (lambda (window x y) (list window 1 (cons x y) 0 nil 1 (cons 0 0) nil (cons 0 0) cell))))
          (set-window-buffer right (get-buffer-create "*scratch*"))
          (pcase-let ((`(,l ,top ,r ,bottom) (window-body-pixel-edges left))
                      (`(,rl ,rt) (window-body-pixel-edges right)))
            (romacs-browser-mouse-up (list 'drag-mouse-1 (funcall at left 3 2) (funcall at right 1 1)))
            (should (romacs-browser-tests--logged
                     log (format "mouse %d up %d %d" page (* 8 (min (- r l 1) (- (+ rl 1) l)))
                                 (* 16 (max 0 (min (- bottom top 1) (- (+ rt 1) top)))))))
            (romacs-browser-mouse-up (list 'drag-mouse-1 (funcall at left 3 2) (list (selected-frame) nil (cons 2 9999) 0)))
            (should (romacs-browser-tests--logged log (format "mouse %d up %d %d" page (* 8 (- 2 l)) (* 16 (- bottom top 1)))))))
        (kill-buffer buffer)))))

;;;; Pages on the real helper

(defun romacs-browser-tests--cef-helper ()
  "The real helper to test, or nil."
  (let* ((named (getenv "ROMACS_BROWSER_TEST_HELPER"))
         (helper (if (member named '(nil "")) (expand-file-name "romacs-browser" invocation-directory) named)))
    (and (file-regular-p helper) (file-executable-p helper) helper)))

(defmacro romacs-browser-tests--with-cef (&rest body)
  "Run BODY on a fresh real helper, with `dir' a temporary directory and
the history in it; skip without CEF."
  (declare (indent 0))
  `(let* ((dir (make-temp-file "romacs-browser-mode-tests" t))
          (romacs-browser-helper-program (romacs-browser-tests--cef-helper))
          (romacs-browser-cef-path '("/usr/lib/cef"))
          (romacs-browser-history-file (expand-file-name "history" dir))
          (romacs-browser--history nil)
          (romacs-browser--history-cells (make-hash-table :test #'equal))
          (romacs-browser--history-loaded nil))
     (unless (file-exists-p "/usr/lib/cef/libcef.so") (ert-skip "no CEF at /usr/lib/cef"))
     (unless romacs-browser-helper-program (ert-skip "no browser helper (ROMACS_BROWSER_TEST_HELPER)"))
     (romacs-browser-shutdown)
     (unwind-protect (progn ,@body)
       (romacs-browser-shutdown)
       (romacs-browser--take-events)
       (delete-directory dir t))))

(defun romacs-browser-tests--file (dir name html)
  "Write HTML as NAME in DIR; its file:// URL."
  (let ((file (expand-file-name name dir)))
    (write-region html nil file nil 'silent)
    (concat "file://" file)))

(defun romacs-browser-tests--until (predicate &optional seconds)
  "Call PREDICATE, delivering page events, until it is non-nil or SECONDS
\(10) pass; its last value."
  (let ((until (+ (float-time) (or seconds 10))) (value nil))
    (while (and (not (setq value (funcall predicate))) (< (float-time) until))
      (romacs--browser-dispatch)
      (sleep-for 0.05))
    value))

(defun romacs-browser-tests--js (expression)
  "EXPRESSION's value in the current buffer's page's main world."
  (romacs-browser--eval expression))

(defun romacs-browser-tests--open (url)
  "A browser buffer showing URL once it has loaded."
  (let ((buffer (romacs-browser-make-buffer url)))
    (with-current-buffer buffer (romacs-browser-wait-load romacs-browser-page 30))
    buffer))

(defconst romacs-browser-tests--links
  "<!doctype html><title>Links</title><style>body{margin:0}</style>
<p><a id=two href='%s'>Second page</a> <button onclick='document.title=\"clicked\"'>Press</button></p>
<p><input id=field></p><div style='height:5000px'></div>"
  "A page with a link to %s, a button, a text field and room to scroll.")

(ert-deftest romacs-browser-hint-follows-a-link-cef ()
  "Typing a link's label clicks it: the page navigates, the overlay is
gone, the visit is in the history, and back returns to the page it left:
the click is the user's, which Chromium's back does not skip."
  (romacs-browser-tests--with-cef
    (let* ((second (romacs-browser-tests--file dir "b.html" "<!doctype html><title>Second</title><p>2"))
           (buffer (romacs-browser-tests--open
                    (romacs-browser-tests--file dir "a.html" (format romacs-browser-tests--links second)))))
      (with-current-buffer buffer
        (let ((elements (romacs-browser-elements romacs-browser-page 'links)))
          (should (equal (mapcar (lambda (e) (plist-get e :name)) elements) '("Second page")))
          (should (equal (plist-get (car elements) :href) second)))
        (let ((unread-command-events (list ?a)))
          (should (romacs-browser-hint 'links 'follow)))
        (should (romacs-browser-tests--until
                 (lambda () (equal (plist-get (romacs-browser-page-state romacs-browser-page) :title) "Second"))))
        (should (romacs-browser-tests--until (lambda () (equal (buffer-name) "*web: Second*"))))
        (should (romacs-browser-tests--until (lambda () (assoc second (romacs-browser-history)))))
        (should (equal (romacs-browser-tests--js "document.querySelectorAll('[popover]').length") 0))
        (romacs-browser-back)
        (should (romacs-browser-tests--until
                 (lambda () (equal (plist-get (romacs-browser-page-state romacs-browser-page) :title) "Links")))))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-hint-overlay-goes-on-cancel-cef ()
  "The labels are drawn in a popover host, and C-g or ESC removes them
without acting; a two-key label narrows on its first key."
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open
                   (romacs-browser-tests--file dir "a.html" (format romacs-browser-tests--links "about:blank")))))
      (with-current-buffer buffer
        (let* ((page romacs-browser-page)
               (elements (romacs-browser-elements page 'all))
               (labels (romacs-browser-hint-labels (length elements) "ab")))
          (should (= (length elements) 3))
          (should (= (romacs-browser--hint-draw page elements labels) 3))
          (should (equal (romacs-browser-tests--js "document.querySelectorAll('[popover]').length") 1))
          (should (romacs-browser-tests--js "document.querySelector('[popover]').matches(':popover-open')"))
          (romacs-browser--hint-call page "remove"))
        (dolist (cancel (list ?\C-g ?\e))
          (let ((unread-command-events (list ?z cancel)))
            (should-not (romacs-browser-hint 'all 'follow)))
          (should (equal (romacs-browser-tests--js "document.querySelectorAll('[popover]').length") 0))
          (should (equal (romacs-browser-tests--js "document.title") "Links")))
        (let ((romacs-browser-hint-chars "ab") (unread-command-events (list ?a ?b)))
          (should (equal (plist-get (romacs-browser-hint 'all 'follow) :role) "button")))
        (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js "document.title") "clicked")))))
      (kill-buffer buffer))))

(defun romacs-browser-tests--hint-with (during key)
  "Run a `links' follow hint whose first key read calls DURING, then
reads KEY; the hint's result and the seconds it took: (RESULT . SECONDS)."
  (let ((start (float-time)))
    (cl-letf (((symbol-function 'read-key) (lambda (&rest _) (funcall during) key)))
      (cons (romacs-browser-hint 'links 'follow) (- (float-time) start)))))

(ert-deftest romacs-browser-hint-world-follows-the-document-cef ()
  "A fragment change under the labels keeps their world, so cancelling
removes them; a navigation under them ends the hint without acting; a
page that does not answer holds the cancel a fraction of a second, and
its labels go once it answers."
  (romacs-browser-tests--with-cef
    (let* ((second (romacs-browser-tests--file dir "b.html" "<!doctype html><title>Second</title><p>2"))
           (buffer (romacs-browser-tests--open
                    (romacs-browser-tests--file dir "a.html" (format romacs-browser-tests--links second))))
           (popovers "document.querySelectorAll('[popover]').length"))
      (with-current-buffer buffer
        (let ((page romacs-browser-page))
          (should-not (car (romacs-browser-tests--hint-with
                            (lambda ()
                              (romacs-browser-tests--js "location.hash = 'moved', true")
                              (should (romacs-browser-tests--until
                                       (lambda () (string-suffix-p "#moved" (plist-get (romacs-browser-page-state page) :url))))))
                            ?\C-g)))
          (should (equal (romacs-browser-tests--js popovers) 0))
          (let ((hung (romacs-browser-tests--hint-with
                       (lambda () (romacs-browser-tests--js "setTimeout(() => { const t = Date.now(); while (Date.now() - t < 3000); }, 0), true")
                         (sleep-for 0.2))
                       ?\C-g)))
            (should-not (car hung))
            (should (< (cdr hung) 1.5)))
          (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js popovers) 0)) 15))
          (should-not (car (romacs-browser-tests--hint-with
                            (lambda ()
                              (romacs-browser-tests--js (format "location.href = %S, true" second))
                              (should (romacs-browser-tests--until
                                       (lambda () (equal (plist-get (romacs-browser-page-state page) :title) "Second")))))
                            ?a)))
          (should (equal (romacs-browser-tests--js "document.title") "Second"))))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-hint-to-a-field-enters-insert-cef ()
  "Following a hint to a text field enters Insert, and C-g blurs the
field and returns to Normal."
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open
                   (romacs-browser-tests--file dir "a.html" (format romacs-browser-tests--links "about:blank")))))
      (with-current-buffer buffer
        (should (eq romacs-browser-key-state 'normal))
        (let ((unread-command-events (list ?a)))
          (should (romacs-browser-hint 'inputs 'follow)))
        (should (eq romacs-browser-key-state 'insert))
        (should (romacs-browser-tests--js "document.activeElement.id === 'field'"))
        (romacs-browser-normal)
        (should (eq romacs-browser-key-state 'normal))
        (should (romacs-browser-tests--js "document.activeElement === document.body"))
        (let ((unread-command-events (list ?s)))
          (should (romacs-browser-hint 'all 'follow)))
        (should (eq romacs-browser-key-state 'normal)))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-autofocus-enters-insert-cef ()
  "A page that focuses a text field as it loads (`autofocus') leaves its
buffer in Insert; the page's own script blurring it returns to Normal,
and its script focusing it enters Insert again: the helper reports
every focus, a script's too."
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open
                   (romacs-browser-tests--file dir "a.html" "<!doctype html><title>Auto</title><input id=field autofocus>"))))
      (with-current-buffer buffer
        (should (romacs-browser-tests--until (lambda () (eq romacs-browser-key-state 'insert))))
        (should (plist-get (romacs-browser-page-state romacs-browser-page) :editable-focus))
        (romacs-browser-tests--js "setTimeout(() => document.activeElement.blur(), 0), true")
        (should (romacs-browser-tests--until (lambda () (eq romacs-browser-key-state 'normal))))
        (romacs-browser-tests--js "setTimeout(() => document.getElementById('field').focus(), 0), true")
        (should (romacs-browser-tests--until (lambda () (eq romacs-browser-key-state 'insert)))))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-keys-have-dom-key-and-code-cef ()
  "A page reads each sent key's DOM `key' and `code' as a US keyboard
gives them, and a key with Super is not sent."
  (unless (fboundp 'romacs-browser--key) (ert-skip "no romacs-browser--key in this build"))
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open
                   (romacs-browser-tests--file dir "a.html" "<!doctype html><title>Keys</title><input id=field autofocus>
<script>window.seen=[];addEventListener('keydown',e=>seen.push(e.key+' '+e.code),true)</script>"))))
      (with-current-buffer buffer
        (dolist (event (list ?a ?Z ?7 ?! 'return 'backspace 'left 'down (logior #x800000 ?a)))
          (romacs-browser--key romacs-browser-page event))
        (let ((expected '("a KeyA" "Z KeyZ" "7 Digit7" "! Digit1" "Enter Enter" "Backspace Backspace"
                          "ArrowLeft ArrowLeft" "ArrowDown ArrowDown")))
          (should (romacs-browser-tests--until (lambda () (= (length (romacs-browser-tests--js "seen")) 8))))
          (should (equal (append (romacs-browser-tests--js "seen") nil) expected))))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-hidden-page-gets-its-keys-cef ()
  "A page loaded while hidden has not painted, and Chromium drops its
input: its keys are held, not lost, and reach it within 600 ms of its
being shown.  A page hidden after it painted gets keys at once."
  (unless (fboundp 'romacs-browser--key) (ert-skip "no romacs-browser--key in this build"))
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open (romacs-browser-tests--file dir "a.html" "<!doctype html><title>A</title>")))
          (seen (lambda (keys) (lambda () (equal (romacs-browser-tests--js "seen") keys)))))
      (with-current-buffer buffer
        (romacs-browser--hidden romacs-browser-page t)
        (romacs-browser-navigate romacs-browser-page
                                 (romacs-browser-tests--file dir "b.html" "<!doctype html><title>B</title><input autofocus>
<script>window.seen=[];addEventListener('keydown',e=>seen.push(e.key),true)</script>"))
        (romacs-browser-wait-load romacs-browser-page 30)
        (romacs-browser--key romacs-browser-page ?a)
        (should-not (romacs-browser-tests--until (funcall seen ["a"]) 0.8))
        (let ((start (float-time)))
          (romacs-browser--hidden romacs-browser-page nil)
          (should (romacs-browser-tests--until (funcall seen ["a"]) 2))
          (should (< (- (float-time) start) 0.6)))
        (romacs-browser--hidden romacs-browser-page t)
        (romacs-browser--key romacs-browser-page ?b)
        (should (romacs-browser-tests--until (funcall seen ["a" "b"]) 0.6)))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-insert-types-into-a-field-cef ()
  "Insert focuses the first text field, which the page's state reports;
keys and text sent there are typed into it, and C-g blurs it."
  (unless (fboundp 'romacs-browser--key) (ert-skip "no romacs-browser--key in this build"))
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open
                   (romacs-browser-tests--file dir "a.html" (format romacs-browser-tests--links "about:blank")))))
      (with-current-buffer buffer
        (romacs-browser-insert)
        (should (eq romacs-browser-key-state 'insert))
        (should (romacs-browser-tests--until (lambda () (romacs-browser-tests--js "document.activeElement.id === 'field'"))))
        (dolist (event (list ?h ?I 'left ?λ))
          (romacs-browser--key romacs-browser-page event))
        (romacs-browser--text romacs-browser-page "ünï")
        (should (romacs-browser-tests--until
                 (lambda () (equal (romacs-browser-tests--js "document.getElementById('field').value") "hλünïI"))))
        (romacs-browser-normal)
        (should (eq romacs-browser-key-state 'normal))
        (should (romacs-browser-tests--until (lambda () (romacs-browser-tests--js "document.activeElement === document.body")))))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-scroll-keys-scroll-the-page-cef ()
  "Scrolling sends the page its own keys: PageDown moves it, End takes it
to the bottom and Home back to the top."
  (unless (fboundp 'romacs-browser--key) (ert-skip "no romacs-browser--key in this build"))
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open
                   (romacs-browser-tests--file dir "a.html" (format romacs-browser-tests--links "about:blank")))))
      (with-current-buffer buffer
        (romacs-browser-scroll-page-down)
        (should (romacs-browser-tests--until (lambda () (> (romacs-browser-tests--js "scrollY") 100))))
        (romacs-browser-scroll-bottom)
        (should (romacs-browser-tests--until (lambda () (> (romacs-browser-tests--js "scrollY") 4000))))
        (romacs-browser-scroll-top)
        (should (romacs-browser-tests--until (lambda () (= (romacs-browser-tests--js "scrollY") 0)))))
      (kill-buffer buffer))))

(defun romacs-browser-tests--posn (x y)
  "A position in the selected window at CSS pixel X, Y of the page it
shows, in a frame with no display's cells (`romacs-browser-text-cell').
The page tests show their buffer there."
  (let ((cell romacs-browser-text-cell))
    (list (selected-window) 1 (cons (/ x (car cell)) (/ y (cdr cell))) 0 nil 1 (cons 0 0) nil (cons 0 0) cell)))

(ert-deftest romacs-browser-click-follows-a-link-cef ()
  "A press and release of mouse-1 inside a link's rectangle, as the
element index gives it, follows the link."
  (unless (fboundp 'romacs-browser--mouse) (ert-skip "no romacs-browser--mouse in this build"))
  (romacs-browser-tests--with-cef
    (let* ((second (romacs-browser-tests--file dir "b.html" "<!doctype html><title>Second</title><p>2"))
           (buffer (romacs-browser-tests--open
                    (romacs-browser-tests--file
                     dir "a.html"
                     (format "<!doctype html><title>First</title><style>body{margin:0}</style>
<a href='%s' style='display:block;margin:40px;width:400px;height:160px'>Second page</a>" second)))))
      (save-window-excursion
        (switch-to-buffer buffer)
        (let* ((rect (plist-get (car (romacs-browser-elements romacs-browser-page 'links)) :rect))
               (posn (romacs-browser-tests--posn (+ (aref rect 0) (/ (aref rect 2) 2)) (+ (aref rect 1) (/ (aref rect 3) 2)))))
          (should (equal rect [40 40 400 160]))
          (romacs-browser-mouse-down (list 'down-mouse-1 posn))
          (romacs-browser-mouse-up (list 'mouse-1 posn)))
        (should (romacs-browser-tests--until
                 (lambda () (equal (plist-get (romacs-browser-page-state romacs-browser-page) :title) "Second")))))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-held-input-keeps-its-order-cef ()
  "Keys, a click and a navigation sent before the page has painted reach
it in the order they were sent."
  (unless (fboundp 'romacs-browser--mouse) (ert-skip "no romacs-browser--mouse in this build"))
  (romacs-browser-tests--with-cef
    (let* ((url (romacs-browser-tests--file
                 dir "order.html"
                 "<!doctype html><title>Order</title><style>body{margin:0}</style>
<script>var log=[];addEventListener('keydown',e=>log.push(e.key),true);addEventListener('hashchange',()=>log.push('hash'));</script>
<input autofocus style='display:block;width:300px;height:40px'>
<button style='display:block;width:300px;height:100px' onclick='log.push(\"click\")'>B</button>"))
           (buffer (romacs-browser-make-buffer url)))
      (save-window-excursion
        (switch-to-buffer buffer)
        (let ((page romacs-browser-page) (posn (romacs-browser-tests--posn 100 100)))
          (romacs-browser--key page ?a)
          (romacs-browser--key page ?b)
          (romacs-browser-mouse-down (list 'down-mouse-1 posn))
          (romacs-browser-mouse-up (list 'mouse-1 posn))
          (romacs-browser-navigate page (concat url "#after"))
          (should (romacs-browser-tests--until
                   (lambda () (equal (ignore-errors (romacs-browser-tests--js "log.join(' ')")) "a b click hash"))))))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-wheel-scrolls-the-page-cef ()
  "A wheel turn down scrolls the page under the pointer down, and one
up scrolls it back."
  (unless (fboundp 'romacs-browser--mouse) (ert-skip "no romacs-browser--mouse in this build"))
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open
                   (romacs-browser-tests--file dir "a.html" (format romacs-browser-tests--links "about:blank")))))
      (save-window-excursion
        (switch-to-buffer buffer)
        (let ((posn (romacs-browser-tests--posn 200 200)))
          (romacs-browser-mouse-wheel (list 'wheel-down posn 1 3))
          (should (romacs-browser-tests--until (lambda () (>= (romacs-browser-tests--js "scrollY") 250))))
          (romacs-browser-mouse-wheel (list 'wheel-up posn 1 3))
          (should (romacs-browser-tests--until (lambda () (= (romacs-browser-tests--js "scrollY") 0))))))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-insert-line-and-char-motion-cef ()
  "In Insert, C-a, C-e, C-f, C-b, C-n and C-p move the caret in a focused
field by line, character and row."
  (unless (fboundp 'romacs-browser--key) (ert-skip "no romacs-browser--key in this build"))
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open
                   (romacs-browser-tests--file
                    dir "motion.html"
                    "<!doctype html><title>Motion</title><input id=i value='hello world'><textarea id=t>aa\nbb\ncc</textarea>"))))
      (with-current-buffer buffer
        (romacs-browser-tests--js "i.focus(); i.setSelectionRange(7,7)")
        (romacs-browser--key romacs-browser-page ?\C-a t)
        (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js "[i.value, i.selectionStart]") ["hello world" 0]))))
        (romacs-browser--key romacs-browser-page ?\C-f t)
        (should (romacs-browser-tests--until (lambda () (= (romacs-browser-tests--js "i.selectionStart") 1))))
        (romacs-browser--key romacs-browser-page ?\C-e t)
        (should (romacs-browser-tests--until (lambda () (= (romacs-browser-tests--js "i.selectionStart") 11))))
        (romacs-browser--key romacs-browser-page ?\C-b t)
        (should (romacs-browser-tests--until (lambda () (= (romacs-browser-tests--js "i.selectionStart") 10))))
        (romacs-browser-tests--js "t.focus(); t.setSelectionRange(1,1)")
        (romacs-browser--key romacs-browser-page ?\C-n t)
        (should (romacs-browser-tests--until (lambda () (= (romacs-browser-tests--js "t.selectionStart") 4))))
        (romacs-browser--key romacs-browser-page ?\C-p t)
        (should (romacs-browser-tests--until (lambda () (= (romacs-browser-tests--js "t.selectionStart") 1)))))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-insert-word-motion-cef ()
  "In Insert, M-f and M-b move the caret forward and backward by word."
  (unless (fboundp 'romacs-browser--key) (ert-skip "no romacs-browser--key in this build"))
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open
                   (romacs-browser-tests--file
                    dir "word.html"
                    "<!doctype html><title>Word</title><input id=i value='hello world' autofocus>"))))
      (with-current-buffer buffer
        (romacs-browser-tests--js "i.focus(); i.setSelectionRange(0,0)")
        (romacs-browser--key romacs-browser-page (aref (kbd "M-f") 0) t)
        (should (romacs-browser-tests--until (lambda () (= (romacs-browser-tests--js "i.selectionStart") 5))))
        (romacs-browser--key romacs-browser-page (aref (kbd "M-f") 0) t)
        (should (romacs-browser-tests--until (lambda () (= (romacs-browser-tests--js "i.selectionStart") 11))))
        (romacs-browser--key romacs-browser-page (aref (kbd "M-b") 0) t)
        (should (romacs-browser-tests--until (lambda () (= (romacs-browser-tests--js "i.selectionStart") 6)))))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-insert-deletion-chords-cef ()
  "In Insert, C-d, M-d, M-DEL and C-k delete by character, word and line."
  (unless (fboundp 'romacs-browser--key) (ert-skip "no romacs-browser--key in this build"))
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open
                   (romacs-browser-tests--file
                    dir "del.html"
                    "<!doctype html><title>Del</title><input id=i><textarea id=t></textarea>"))))
      (with-current-buffer buffer
        (romacs-browser-tests--js "i.focus(); i.value='hello'; i.setSelectionRange(1,1)")
        (romacs-browser--key romacs-browser-page ?\C-d t)
        (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js "[i.value, i.selectionStart]") ["hllo" 1]))))
        (romacs-browser-tests--js "i.value='hello world'; i.setSelectionRange(0,0)")
        (romacs-browser--key romacs-browser-page (aref (kbd "M-d") 0) t)
        (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js "[i.value, i.selectionStart]") [" world" 0]))))
        (romacs-browser-tests--js "i.value='hello world'; i.setSelectionRange(11,11)")
        (romacs-browser--key romacs-browser-page (aref (kbd "M-DEL") 0) t)
        (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js "[i.value, i.selectionStart]") ["hello " 6]))))
        (romacs-browser-tests--js "t.focus(); t.value='aa bb\\ncc'; t.setSelectionRange(2,2)")
        (romacs-browser--key romacs-browser-page ?\C-k t)
        (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js "[t.value, t.selectionStart]") ["aa\ncc" 2])))))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-insert-clipboard-and-undo-cef ()
  "In Insert, M-w copies, C-w cuts, C-y pastes and C-/ undoes."
  (unless (fboundp 'romacs-browser--key) (ert-skip "no romacs-browser--key in this build"))
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open
                   (romacs-browser-tests--file
                    dir "clip.html"
                    "<!doctype html><title>Clip</title><input id=i autofocus>"))))
      (with-current-buffer buffer
        (romacs-browser-tests--js "i.focus(); i.value='hello world'; i.setSelectionRange(0,5)")
        (romacs-browser--key romacs-browser-page (aref (kbd "M-w") 0) t)
        (romacs-browser--key romacs-browser-page ?\C-e t)
        (romacs-browser--key romacs-browser-page ?\C-y t)
        (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js "[i.value, i.selectionStart]") ["hello worldhello" 16]))))
        (romacs-browser-tests--js "i.value='hello world'; i.setSelectionRange(6,11)")
        (romacs-browser--key romacs-browser-page ?\C-w t)
        (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js "[i.value, i.selectionStart]") ["hello " 6]))))
        (romacs-browser--key romacs-browser-page ?\C-a t)
        (romacs-browser--key romacs-browser-page ?\C-y t)
        (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js "[i.value, i.selectionStart]") ["worldhello " 5]))))
        (romacs-browser-tests--js "i.value=''; i.setSelectionRange(0,0)")
        (dolist (ev (list ?a ?b)) (romacs-browser--key romacs-browser-page ev t))
        (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js "i.value") "ab"))))
        (romacs-browser--key romacs-browser-page (aref (kbd "C-/") 0) t)
        (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js "i.value") "")))))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-insert-order-and-blur-cef ()
  "Typing abc, C-a, X in Insert keeps order and reads Xabc; C-g leaves
Insert and blurs the field."
  (unless (fboundp 'romacs-browser--key) (ert-skip "no romacs-browser--key in this build"))
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open
                   (romacs-browser-tests--file
                    dir "order-edit.html"
                    "<!doctype html><title>Order</title><input id=i autofocus>"))))
      (with-current-buffer buffer
        (should (romacs-browser-tests--until (lambda () (eq romacs-browser-key-state 'insert))))
        (romacs-browser--use-state-map)
        (dolist (ev (list ?a ?b ?c ?\C-a ?X))
          (let ((last-command-event ev))
            (funcall (lookup-key (current-local-map) (vector ev)))))
        (should (romacs-browser-tests--until
                 (lambda () (equal (romacs-browser-tests--js "[i.value, i.selectionStart]") ["Xabc" 1]))))
        (funcall (lookup-key (current-local-map) (kbd "C-g")))
        (should (eq romacs-browser-key-state 'normal))
        (should (romacs-browser-tests--until
                 (lambda () (romacs-browser-tests--js "document.activeElement !== document.getElementById('i')")))))
      (kill-buffer buffer))))

(ert-deftest romacs-browser-normal-unbound-and-quote-cef ()
  "In Normal, unbound k reaches a page keydown listener, bound f starts
hints, and C-q f reaches the listener."
  (unless (fboundp 'romacs-browser--key) (ert-skip "no romacs-browser--key in this build"))
  (romacs-browser-tests--with-cef
    (let ((buffer (romacs-browser-tests--open
                   (romacs-browser-tests--file
                    dir "normal.html"
                    "<!doctype html><title>Normal</title>
<a href='#ok' style='display:block;width:120px;height:40px'>Link</a>
<script>window.seen=[];addEventListener('keydown',e=>seen.push(e.key),true)</script>"))))
      (with-current-buffer buffer
        (should (eq romacs-browser-key-state 'normal))
        (romacs-browser--use-state-map)
        (let ((last-command-event ?k))
          (funcall (key-binding "k")))
        (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js "seen") ["k"]))))
        (let ((saw-labels nil))
          (cl-letf (((symbol-function 'read-key)
                     (lambda (&rest _)
                       (setq saw-labels (romacs-browser-tests--js "!!document.querySelector('[data-romacs-hints]')"))
                       ?\C-g)))
            (funcall (key-binding "f")))
          (should saw-labels)
          (should (equal (romacs-browser-tests--js "seen") ["k"])))
        (cl-letf (((symbol-function 'read-event) (lambda (&rest _) ?f)))
          (funcall (key-binding (kbd "C-q"))))
        (should (romacs-browser-tests--until (lambda () (equal (romacs-browser-tests--js "seen") ["k" "f"])))))
      (kill-buffer buffer))))

;;;; Pages a page opens

(ert-deftest romacs-browser-popup-actions-by-disposition ()
  "Each place a page wants a page it opens shown has its action by
default, and one not named switches."
  (should (eq (romacs-browser-popup--action 'popup) 'other-window))
  (should (eq (romacs-browser-popup--action 'foreground-tab) 'switch))
  (should (eq (romacs-browser-popup--action 'background-tab) 'background))
  (should (eq (romacs-browser-popup--action 'new-window) 'other-window))
  (let ((romacs-browser-popup-action nil))
    (should (eq (romacs-browser-popup--action 'popup) 'switch))))

(defun romacs-browser-tests--popup (opener method)
  "The buffer of the page the stand-in's OPENER opens when called METHOD
\(`Stub.popup' or `Stub.popup-tab'), once it has one."
  (let ((id (plist-get (romacs-browser-call opener method nil 30) :page)))
    (romacs-browser-tests--until (lambda () (gethash id romacs-browser--buffers)))))

(defun romacs-browser-tests--opener (dir)
  "A browser buffer at a page in DIR, loaded and shown in the one window."
  (delete-other-windows)
  (let ((buffer (romacs-browser-make-buffer (romacs-browser-tests--file dir "a.html" "<title>A</title>"))))
    (switch-to-buffer buffer)
    (romacs-browser-wait-load romacs-browser-page 30)
    buffer))

(ert-deftest romacs-browser-popup-gets-a-buffer-and-closes-itself ()
  "A login popup gets a browser buffer of its own in another window, on
the helper's page id, a fixnum past the session's; its page takes that
window's size and is shown.  Once it closes itself, its buffer and the
window go, and the opener is where it was."
  (romacs-browser-tests--with-stub
    (save-window-excursion
      (let* ((opener (romacs-browser-tests--opener dir))
             (page (buffer-local-value 'romacs-browser-page opener))
             (popup (romacs-browser-tests--popup page "Stub.popup"))
             (id (buffer-local-value 'romacs-browser-page popup)))
        (should (and (fixnump id) (> id page)))
        (should (eq (buffer-local-value 'major-mode popup) 'romacs-browser-mode))
        (should (string-prefix-p "*web: A*" (buffer-name popup)))
        (should (= (length (window-list)) 2))
        (should (eq (window-buffer (selected-window)) popup))
        (let ((size (romacs-browser-tests--body-size (selected-window))))
          (should (romacs-browser-tests--logged log (format "resize %d %d %d 1" id (* 8 (car size)) (* 16 (cdr size))))))
        (should (romacs-browser-tests--logged log (format "hidden %d 0" id)))
        (let ((size (car (buffer-local-value 'romacs-browser--view popup))))
          (should (equal (with-current-buffer popup (get-text-property (point-min) 'display))
                         `(surface :id 0 :width ,(car size) :height ,(cdr size)))))
        (romacs-browser-call id "Stub.close-self" nil 30)
        (should (romacs-browser-tests--until (lambda () (not (buffer-live-p popup)))))
        (should-not (gethash id romacs-browser--buffers))
        (should (equal (window-list) (list (selected-window))))
        (should (eq (window-buffer (selected-window)) opener))
        (kill-buffer opener)))))

(ert-deftest romacs-browser-new-tab-takes-the-window-and-gives-it-back ()
  "A `target=\"_blank\"' link's page takes the selected window, and once
it closes itself the window shows the opener again."
  (romacs-browser-tests--with-stub
    (save-window-excursion
      (let* ((opener (romacs-browser-tests--opener dir))
             (tab (romacs-browser-tests--popup (buffer-local-value 'romacs-browser-page opener) "Stub.popup-tab")))
        (should (equal (window-list) (list (selected-window))))
        (should (eq (window-buffer (selected-window)) tab))
        (romacs-browser-call (buffer-local-value 'romacs-browser-page tab) "Stub.close-self" nil 30)
        (should (romacs-browser-tests--until (lambda () (not (buffer-live-p tab)))))
        (should (eq (window-buffer (selected-window)) opener))
        (kill-buffer opener)))))

(ert-deftest romacs-browser-background-popup-waits-hidden-and-a-kept-one-says-it-closed ()
  "A page opened in the background has a buffer no window shows, and its
page stays hidden; kept once it closes itself, its buffer says so and
shows no page."
  (romacs-browser-tests--with-stub
    (save-window-excursion
      (let* ((romacs-browser-popup-action '((popup . background)))
             (romacs-browser-popup-close-action 'keep)
             (opener (romacs-browser-tests--opener dir))
             (popup (romacs-browser-tests--popup (buffer-local-value 'romacs-browser-page opener) "Stub.popup"))
             (id (buffer-local-value 'romacs-browser-page popup)))
        (should-not (get-buffer-window popup t))
        (should (eq (window-buffer (selected-window)) opener))
        (romacs-browser-call id "Stub.close-self" nil 30)
        (should (romacs-browser-tests--until (lambda () (null (buffer-local-value 'romacs-browser-page popup)))))
        (should-not (member (format "hidden %d 0" id)
                            (with-temp-buffer (insert-file-contents log) (split-string (buffer-string) "\n" t))))
        (with-current-buffer popup
          (should (romacs-browser-tests--gone "The page closed itself."))
          (kill-buffer popup))
        (kill-buffer opener)))))

(ert-deftest romacs-browser-popup-gone-before-its-event-gets-no-buffer ()
  "A page that opens and closes itself before Lisp hears of it gets no
buffer, and the events after it are still delivered."
  (romacs-browser-tests--with-stub
    (save-window-excursion
      (let* ((opener (romacs-browser-tests--opener dir))
             (page (buffer-local-value 'romacs-browser-page opener))
             (buffers (length (buffer-list)))
             (id (plist-get (romacs-browser-call page "Stub.popup" nil 30) :page)))
        (romacs-browser-call id "Stub.close-self" nil 30)
        (romacs-browser-call page "Stub.popup-tab" nil 30)
        (let ((tab (romacs-browser-tests--until (lambda () (gethash (1+ id) romacs-browser--buffers)))))
          (should (buffer-live-p tab))
          (should-not (gethash id romacs-browser--buffers))
          (should (= (length (buffer-list)) (1+ buffers)))
          (kill-buffer tab))
        (kill-buffer opener)))))

(ert-deftest romacs-browser-only-a-popup-closing-itself-takes-its-buffer ()
  "The close action is for a page a page opened that closed itself: a
popup the session closed keeps its buffer, and so does a page the
session opened that closed itself."
  (romacs-browser-tests--with-stub
    (save-window-excursion
      (let* ((opener (romacs-browser-tests--opener dir))
             (page (buffer-local-value 'romacs-browser-page opener))
             (popup (romacs-browser-tests--popup page "Stub.popup"))
             (id (buffer-local-value 'romacs-browser-page popup)))
        (should (buffer-local-value 'romacs-browser-popup-p popup))
        (should-not (buffer-local-value 'romacs-browser-popup-p opener))
        (romacs-browser-close-page id)
        (romacs-browser-call page "Stub.close-self" nil 30)
        (should (romacs-browser-tests--until
                 (lambda () (not (or (gethash id romacs-browser--buffers) (gethash page romacs-browser--buffers))))))
        (should (buffer-live-p popup))
        (should-not (buffer-local-value 'romacs-browser-page popup))
        (should-not (buffer-local-value 'romacs-browser--surface popup))
        (should (buffer-live-p opener))
        (should-not (buffer-local-value 'romacs-browser-page opener))
        (should-not (buffer-local-value 'romacs-browser--surface opener))
        (kill-buffer popup)
        (kill-buffer opener)))))

(ert-deftest romacs-browser-dispatch-delivers-past-a-failing-event ()
  "An event whose handling signals is said, and the events after it in
the same batch are still delivered."
  (let* ((seen nil)
         (romacs-browser-event-handlers (list (cons 'boom (lambda (_page _plist) (error "Boom")))))
         (romacs-browser-page-functions (list (lambda (page type _plist) (push (cons page type) seen)))))
    (cl-letf (((symbol-function 'romacs-browser--take-events)
               (lambda () (list (list 1 'boom) (list 2 'state :title "T")))))
      (should (romacs--browser-dispatch)))
    (should (equal seen '((2 . state))))))

(ert-deftest romacs-browser-popup-login-posts-to-its-opener-cef ()
  "On the real helper a login popup runs linked to its opener: its
message reaches the opener, and its `window.close()' takes its buffer."
  (romacs-browser-tests--with-cef
    (save-window-excursion
      (delete-other-windows)
      (let* ((auth (romacs-browser-tests--file
                    dir "auth.html" "<!doctype html><title>Auth</title><script>opener.postMessage('oauth-ok', '*'); setTimeout(() => close(), 300)</script>"))
             (opener (romacs-browser-tests--open
                      (romacs-browser-tests--file
                       dir "a.html" "<!doctype html><title>Opener</title><script>window.got = []; addEventListener('message', e => got.push(e.data))</script>"))))
        (switch-to-buffer opener)
        (romacs-browser-call (buffer-local-value 'romacs-browser-page opener) "Runtime.evaluate"
                             (list :expression (format "open(%s, 'auth', 'width=400,height=300'), 1" (json-serialize auth)) :userGesture t) 10)
        (let ((popup (romacs-browser-tests--until
                      (lambda () (seq-find (lambda (b) (and (not (eq b opener)) (buffer-local-value 'romacs-browser-page b)))
                                           (romacs-mode-buffers 'romacs-browser-mode))))))
          (should popup)
          (should (eq (window-buffer (selected-window)) popup))
          (should (romacs-browser-tests--until
                   (lambda () (with-current-buffer opener (equal (romacs-browser-tests--js "got.join()") "oauth-ok")))))
          (should (romacs-browser-tests--until (lambda () (not (buffer-live-p popup))) 20))
          (should (eq (window-buffer (selected-window)) opener)))
        (kill-buffer opener)))))

(provide 'romacs-browser-mode-tests)
;;; romacs-browser-mode-tests.el ends here

;;; romacs-live-source.el --- Read and compare Live Update sources  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Code:

(require 'cl-lib)
(require 'subr-x)

(defun romacs-live--git (directory &rest args)
  "Git ARGS in DIRECTORY: its output as bytes; signal when it fails."
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (let* ((coding-system-for-read 'no-conversion)
           (default-directory (file-name-as-directory directory))
           (status (apply #'call-process "git" nil (list t nil) nil args)))
      (unless (eql status 0)
        (error "git %s failed in %s" (string-join args " ") directory))
      (buffer-string))))

(defun romacs-live--z (bytes)
  "BYTES, a NUL-separated git listing, as decoded strings."
  (mapcar (lambda (s) (decode-coding-string s 'utf-8)) (split-string bytes "\0" t)))

(defun romacs-live--blob (bytes)
  "The git blob id of BYTES, as `git hash-object' names them."
  (secure-hash 'sha1 (concat (string-to-unibyte (format "blob %d\0" (length bytes))) bytes)))

(defun romacs-live--read-file (file)
  "FILE's (BLOB . BYTES), read once, or nil when it is no regular file."
  (and (file-regular-p file)
       (let ((bytes (romacs-live--bytes file))) (cons (romacs-live--blob bytes) bytes))))

(defun romacs-live--bytes (file)
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (let ((coding-system-for-read 'no-conversion)) (insert-file-contents-literally file))
    (buffer-string)))

(defconst romacs-live--epoch-directory "etc/romacs-runtime-epoch.d")

(defun romacs-live--tree-p (directory)
  "Whether DIRECTORY holds a Romacs runtime generation."
  (or (file-directory-p (expand-file-name romacs-live--epoch-directory directory))
      (file-regular-p (expand-file-name "etc/romacs-runtime-epoch" directory))))

(defun romacs-live--tree-of (file)
  "The Romacs tree whose lisp/ contains FILE, or nil."
  (when-let* ((dir (locate-dominating-file file #'romacs-live--tree-p)))
    (and (string-prefix-p (expand-file-name "lisp/" dir) (expand-file-name file)) (expand-file-name dir))))

(defun romacs-live--epoch-digest (names)
  "The runtime generation recorded by fragment NAMES, or nil."
  (when names
    (secure-hash 'sha256 (mapconcat (lambda (name) (concat name "\0")) (sort names #'string<) ""))))

(defun romacs-live--tree-epoch (tree)
  "Read the fragment names from TREE and return their runtime generation."
  (let ((dir (expand-file-name romacs-live--epoch-directory tree)))
    (when (file-directory-p dir)
      (romacs-live--epoch-digest (directory-files dir nil directory-files-no-dot-files-regexp t)))))

(defun romacs-live--revision-epoch (repo sha)
  "Read the fragment names from SHA in REPO and return their generation."
  (let ((dir (concat romacs-live--epoch-directory "/")))
    (romacs-live--epoch-digest
     (mapcar (lambda (path) (substring path (length dir)))
             (romacs-live--z (romacs-live--git repo "ls-tree" "-rz" "--name-only" sha "--" dir))))))

(defun romacs-live--epoch-refusals (epochs expected)
  "Why the source EPOCHS cannot load in a build of generation EXPECTED."
  (cl-loop for epoch in (delete-dups epochs)
           unless (and expected (equal epoch expected))
           collect (format "The runtime epoch is %s and this executable was built for %s. It needs an install"
                           (or epoch "unavailable") (or expected "an unknown generation"))))

(defun romacs-live--short (rev) (substring rev 0 (min 9 (length rev))))

(defun romacs-live--candidates (source commit)
  "Candidates from SOURCE compared to COMMIT as (LABEL NAMES EPOCHS READ).
NAMES are changed paths.  EPOCHS are the source runtime generations.
READ returns (BLOB . BYTES) for a path, or nil if absent."
  (pcase (plist-get source :kind)
    ('rev
     (let* ((repo (plist-get source :repository))
            (sha (string-trim (romacs-live--git repo "rev-parse" "--verify" (concat (plist-get source :rev) "^{commit}")))))
       (list (format "%s@%s" (plist-get source :rev) (romacs-live--short sha))
             (romacs-live--z (romacs-live--git repo "diff" "--name-only" "-z" commit sha))
             (list (romacs-live--revision-epoch repo sha))
             (lambda (path)
               (let ((line (romacs-live--git repo "ls-tree" sha "--" path)))
                 (when (string-match "\\`[0-9]+ blob \\([0-9a-f]+\\)\t" line)
                   (let ((blob (match-string 1 line)))
                     (cons blob (romacs-live--git repo "cat-file" "blob" blob)))))))))
    ('worktree
     (let* ((tree (file-name-as-directory (expand-file-name (plist-get source :directory))))
            (head (string-trim (romacs-live--git tree "rev-parse" "HEAD")))
            (dirty (not (string-empty-p (romacs-live--git tree "status" "--porcelain" "--" "lisp")))))
       (list (format "%s@%s%s" (file-name-nondirectory (directory-file-name tree)) (romacs-live--short head)
                     (if dirty "+dirty" ""))
             (delete-dups (append (romacs-live--z (romacs-live--git tree "diff" "--name-only" "-z" commit))
                                  (romacs-live--z (romacs-live--git tree "ls-files" "-z" "--others" "--exclude-standard" "--" "lisp"))))
             (list (romacs-live--tree-epoch tree))
             (lambda (path) (romacs-live--read-file (expand-file-name path tree))))))))

(defun romacs-live--files-candidates (files)
  "Candidates from explicit FILES as (LABEL NAMES EPOCHS READ)."
  (let (paths epochs)
    (dolist (file files)
      (let* ((file (expand-file-name file)) (tree (romacs-live--tree-of file))
             (key (if tree (file-relative-name file tree) file)))
        (when tree (push (romacs-live--tree-epoch tree) epochs))
        (unless (assoc key paths) (push (cons key file) paths))))
    (setq paths (nreverse paths))
    (list (if (cdr paths) (format "%d files" (length paths)) (file-name-nondirectory (cdar paths)))
          (mapcar #'car paths) epochs
          (lambda (path) (romacs-live--read-file (cdr (assoc path paths)))))))

(defun romacs-live--text (bytes)
  (and bytes (decode-coding-string bytes 'utf-8)))

(defun romacs-live--survey-file (path read root request)
  "Compare PATH from READ with REQUEST's session and installed Lisp ROOT.
A partial load is retried.  A retired file loads again if it returns,
even when its text matches the build."
  (let* ((installed (and root (string-prefix-p "lisp/" path)
                         (romacs-live--read-file (expand-file-name (substring path 5) root))))
         (stored (cdr (assoc path (plist-get request :ledger))))
         (previous (and (not stored) (cdr (assoc path (plist-get request :retired)))))
         (base (or (car stored) (car installed)))
         (got (funcall read path)))
    (unless (if previous (null got)
              (and base (not (nth 2 stored)) (equal (car got) base)))
      (let ((file (or previous (nth 1 stored))))
        (list :path path :base base :new (car got) :build-blob (car installed)
              :bytes (cdr got) :text (romacs-live--text (cdr got))
              :old (romacs-live--text
                    (cond ((and file (file-regular-p file)) (romacs-live--bytes file))
                          (previous (error "%s: retired copy missing. Run romacs-restart before reloading" path))
                          (t (cdr installed))))
              :loaded (and (member path (plist-get request :loaded)) t))))))

(provide 'romacs-live-source)
;;; romacs-live-source.el ends here

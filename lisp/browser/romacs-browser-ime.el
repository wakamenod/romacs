;;; romacs-browser-ime.el --- The input method on a page in its buffer  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; While a browser buffer's keys go to its page (Insert and Passthrough),
;; the input method composes in the page, as in any browser: the preedit
;; shows inline at the page's caret, the page hears the composition
;; events, and the input method's candidate window stands where the page
;; shows the composition.  The buffer takes the display's composition
;; steps (`romacs-surface-ime-function') and hands them to the page; the
;; page's `ime' event says where it shows them, which becomes the
;; buffer's `romacs-surface-ime-anchor'.  A composition ends once: when
;; the keys leave the page, or the selected window stops showing its
;; buffer, the page keeps the text it shows, and the display drops the
;; input method's copy.  With
;; `romacs-browser-ime-in-page' nil, the display draws its own preedit
;; and the text committed is typed into the page.

;;; Code:

(require 'romacs-browser-view)

(declare-function romacs-browser--ime "prims/browser.rs" (id action &optional text start end))

(defcustom romacs-browser-ime-in-page (eq system-type 'darwin)
  "Non-nil composes the input method's text in the page while keys go to it.
The preedit then shows at the page's caret, the candidate window beside
it, and the page hears composition events.  Nil leaves the display's own
preedit, at the buffer's cursor, and types the text committed into the
page.  On by default on macOS."
  :type 'boolean
  :group 'romacs-browser)

(defvar romacs-browser-ime--composing nil
  "The browser buffer whose page holds a composition, or nil.")

(defun romacs-browser-ime--wanted (state)
  "Whether a browser buffer in key STATE composes in its page."
  (and romacs-browser-ime-in-page (memq state '(insert passthrough)) t))

(defun romacs-browser-ime--finish ()
  "End the composition this buffer's page holds, if any, keeping its text
in the page, and forget where it stood.  A page that cannot take that is
reported."
  (when (eq romacs-browser-ime--composing (current-buffer))
    (setq romacs-browser-ime--composing nil
          romacs-surface-ime-anchor nil)
    (when (romacs-browser--live-p)
      (with-demoted-errors "Browser input method: %S"
        (romacs-browser--ime romacs-browser-page 'finish)))))

(defun romacs-browser-ime-follow (state)
  "Make this browser buffer compose in its page as its new key STATE calls
for.  A composition the page holds as its keys leave it keeps its text
\(`romacs-browser-ime--finish'), and the state changes all the same."
  (let ((wanted (romacs-browser-ime--wanted state)))
    (unless wanted (romacs-browser-ime--finish))
    (setq romacs-surface-ime-function (and wanted #'romacs-browser-ime-step)
          romacs-surface-ime-anchor nil)))

(defun romacs-browser-ime--follow-selection (&rest _)
  "End the composition a page holds once the selected window no longer
shows its buffer (`romacs-browser-ime--finish'): the window hooks call it,
before the page hears it lost the focus."
  (let ((buffer romacs-browser-ime--composing))
    (cond ((not buffer))
          ((not (buffer-live-p buffer)) (setq romacs-browser-ime--composing nil))
          ((not (eq buffer (window-buffer (selected-window))))
           (with-current-buffer buffer (romacs-browser-ime--finish))))))

(defun romacs-browser-ime--end (action text)
  "End this buffer's page's composition with ACTION, `commit' with TEXT or
`cancel', and forget where it stood."
  (when (eq romacs-browser-ime--composing (current-buffer))
    (setq romacs-browser-ime--composing nil))
  (setq romacs-surface-ime-anchor nil)
  (if (eq action 'commit)
      (romacs-browser--ime romacs-browser-page 'commit text)
    (romacs-browser--ime romacs-browser-page 'cancel)))

(defun romacs-browser-ime-step (kind text start end)
  "Hand the display's composition step KIND, with TEXT, START and END, to
this buffer's page: `preedit' composes TEXT selected from START to END
\(an empty TEXT cancels the composition), and `commit' commits TEXT.
Once the page is gone, text committed goes to
`romacs-surface-ime-unrouted'."
  (cond ((not (romacs-browser--live-p))
         (when (eq romacs-browser-ime--composing (current-buffer))
           (setq romacs-browser-ime--composing nil))
         (romacs-surface-ime-unrouted kind text))
        ((eq kind 'commit) (romacs-browser-ime--end 'commit text))
        ((string-empty-p text) (romacs-browser-ime--end 'cancel nil))
        (t (romacs-browser--ime romacs-browser-page 'compose text start end)
           (setq romacs-browser-ime--composing (current-buffer)))))

(defun romacs-browser-ime--anchor (plist window)
  "Where an `ime' event's PLIST says the page shows its composition, as
\(X Y WIDTH HEIGHT) in WINDOW's frame's units from its top left: the
page's view pixels are its frame's, from WINDOW's body.  Nil without
bounds or WINDOW."
  (when (and (window-live-p window) (plist-get plist :x))
    (pcase-let ((`(,left ,top . ,_) (window-body-pixel-edges window)))
      (list (+ left (plist-get plist :x)) (+ top (plist-get plist :y))
            (plist-get plist :width) (plist-get plist :height)))))

(defun romacs-browser-ime--on-event (page type plist)
  "Put the input method's candidate window where this buffer's PAGE says,
in an event of TYPE `ime' with PLIST, it shows the composition."
  (when (and (eq type 'ime) (eq page romacs-browser-page))
    (setq romacs-surface-ime-anchor (romacs-browser-ime--anchor plist (romacs-browser--view-window (current-buffer))))
    (force-mode-line-update)))

(add-hook 'romacs-browser-page-functions #'romacs-browser-ime--on-event)
;; Before `romacs-browser--sync-views' tells the page it lost the focus.
(add-hook 'window-selection-change-functions #'romacs-browser-ime--follow-selection -50)
(add-hook 'window-buffer-change-functions #'romacs-browser-ime--follow-selection -50)

(provide 'romacs-browser-ime)
;;; romacs-browser-ime.el ends here

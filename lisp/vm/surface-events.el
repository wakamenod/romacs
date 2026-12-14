;;; surface-events.el --- VM2: key edges, surface pointers and stream ends  -*- lexical-binding: t -*-
(progn

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Evaluated once per VM, with its prelude (prims/mod.rs `PRELUDES'), or
;; with the command loop's Lisp half (prims/keyboard.rs `LISP_HALF') in a
;; VM that skipped it.  The special events a surface's buffer reads, which
;; `special-event-map' binds (keymap.rs): each key's edges
;; (display_host/key_edges.rs), the pointer over surfaces and its capture
;; (display_host/surface_pointer.rs), the input method's composition for a
;; buffer that composes itself (display_host/surface_ime.rs), and a
;; surface stream's end
;; (display_host/surface_streams.rs).  The Rust reads the variables below
;; by name.

;;; Code:

(defvar romacs-key-edge-events nil
  "Non-nil in a buffer that reads each key's press and release.
While the selected window shows it, every key edge comes as the special
event (romacs-key-edge CODE PRESSED REPEAT MODIFIERS), which
`special-event-map' binds: CODE is the key's W3C KeyboardEvent.code
string, such as \"KeyW\" or \"ControlLeft\"; PRESSED and REPEAT are t
or nil; MODIFIERS is the list of modifier symbols held.  As the frame
loses focus, (romacs-key-edge reset nil nil nil) lets every key go.  The
keys' ordinary events still come as before.")
(make-variable-buffer-local 'romacs-key-edge-events)

(defvar romacs-key-edge-function nil
  "Function the buffer reads each key's press and release with, or nil.
Non-nil asks for key edges as `romacs-key-edge-events' does.  While the
selected window shows the buffer, the global binding of `romacs-key-edge'
in `special-event-map' calls it with the buffer current, as
\(FUNCTION CODE PRESSED REPEAT MODIFIERS), with the event's fields.")
(make-variable-buffer-local 'romacs-key-edge-function)

(defvar romacs--key-edges-asked nil
  "Non-nil once a buffer set `romacs-key-edge-events' non-nil.
Or `romacs-key-edge-function'.  Until then a redisplay reads only this,
not the selected buffer's values.")

(defun romacs--note-key-edges-asked (_symbol value _operation _where)
  "Set `romacs--key-edges-asked' when VALUE is non-nil: a variable watcher."
  (when value (setq romacs--key-edges-asked t)))
(add-variable-watcher 'romacs-key-edge-events #'romacs--note-key-edges-asked)
(add-variable-watcher 'romacs-key-edge-function #'romacs--note-key-edges-asked)

(defvar romacs-surface-pointer-function nil
  "Function the buffer reads the pointer over surfaces with, or nil.
While the selected window shows the buffer, the pointer over a surface
comes as the special event (romacs-surface-pointer ID KIND U V DATA
MODIFIERS), whose global binding in `special-event-map' calls it with
the buffer current, as (FUNCTION ID KIND U V DATA MODIFIERS).  KIND is
`move', `leave', `down', `up', `wheel', `relative', `capture' or
`reset'; U and V are the place in the surface as fractions from its
top-left, or nil; DATA is the button (1 to 5) of `down' and `up',
\(DX . DY) of `wheel', in lines from mice and touchpads alike, and of
`relative', in the device's own units, `active', `released' or
\(failed REASON) of `capture', and the reason symbol of `reset';
MODIFIERS is the list of modifier symbols held.  Relative motion comes
while the buffer holds the pointer captured, see
`romacs-surface-capture-pointer'; the `capture' and `reset' events of
its capture come wherever the buffer shows.")
(make-variable-buffer-local 'romacs-surface-pointer-function)

(defvar romacs--surface-pointers-asked nil
  "Non-nil once a buffer set `romacs-surface-pointer-function' non-nil.
Until then a redisplay reads only this, not the selected buffer's value.")
(add-variable-watcher 'romacs-surface-pointer-function
                      (lambda (_symbol value _operation _where)
                        (when value (setq romacs--surface-pointers-asked t))))

(defvar romacs--surface-capture nil
  "(SURFACE-ID . BUFFER) while BUFFER holds the pointer captured.
A redisplay whose selected window shows another buffer lets it go.")

(defvar romacs--surface-capture-owner nil
  "(SURFACE-ID . BUFFER) of the capture whose event is being dispatched.
Set before each `capture' and `reset' event, nil when no capture
asked for is its: SURFACE-ID's event goes to BUFFER, wherever it
shows.")

(defvar romacs--surface-capture-owners nil
  "((GENERATION SURFACE-ID . BUFFER) ...): each capture asked for.
An entry stays until the display ends that capture, so a capture's
end goes to the buffer that asked for it, never to a later one's, or
until a later capture supersedes it before the display took it.")

(defun romacs--buffer-call (buffer variable args)
  "Apply BUFFER's VARIABLE to ARGS, with BUFFER current, if non-nil."
  (let ((function (buffer-local-value variable buffer)))
    (when function
      (with-current-buffer buffer (apply function args)))))

(defun romacs--key-edge-dispatch (event)
  "Call the selected buffer's `romacs-key-edge-function' with EVENT's fields.
EVENT is (romacs-key-edge CODE PRESSED REPEAT MODIFIERS)."
  (interactive "e")
  (romacs--buffer-call (window-buffer (selected-window))
                       'romacs-key-edge-function (cdr event)))

(defun romacs--surface-pointer-buffer (id kind)
  "The buffer an event of KIND for surface ID goes to.
The capture's owner hears its `capture' and `reset' events; the
selected window's buffer hears the rest."
  (let ((owner romacs--surface-capture-owner))
    (if (and (memq kind '(capture reset)) (eql (car owner) id)
             (buffer-live-p (cdr owner)))
        (cdr owner)
      (window-buffer (selected-window)))))

(defun romacs--surface-pointer-dispatch (event)
  "Call a buffer's surface pointer function with EVENT's fields.
EVENT is (romacs-surface-pointer ID KIND U V DATA MODIFIERS); the function
is `romacs-surface-pointer-function' of the buffer
`romacs--surface-pointer-buffer' names."
  (interactive "e")
  (romacs--buffer-call (romacs--surface-pointer-buffer (nth 1 event) (nth 2 event))
                       'romacs-surface-pointer-function (cdr event)))

(defvar romacs-surface-ime-function nil
  "Function the buffer composes the input method's text with, or nil.
Non-nil says the buffer composes its text itself, as a web page does:
while the selected window shows it, the display draws no composition
of its own, and each step comes as the special event (romacs-surface-ime
KIND TEXT START END BUFFER), whose global binding in `special-event-map'
calls the function with the buffer current, as (FUNCTION KIND TEXT START
END).  A step that comes after its buffer stopped composing goes to
`romacs-surface-ime-unrouted' instead.
KIND is `preedit', TEXT the composition and START and END its selection
in characters (nil without one; an empty TEXT ends the composition
uncommitted), or `commit', TEXT the text committed.  See
`romacs-surface-ime-anchor' for where the input method's candidate
window goes.")
(make-variable-buffer-local 'romacs-surface-ime-function)

(defvar romacs-surface-ime-anchor nil
  "Where the buffer's composition stands, or nil while it does not know.
A list (X Y WIDTH HEIGHT) in the frame's units from its top left: the
input method's candidate window goes below that rectangle while the
buffer composes itself (`romacs-surface-ime-function').  A redisplay
tells the display of a change.")
(make-variable-buffer-local 'romacs-surface-ime-anchor)

(defvar romacs--surface-ime-asked nil
  "Non-nil once a buffer set `romacs-surface-ime-function' non-nil.
Until then a redisplay reads only this, not the selected buffer's values.")
(add-variable-watcher 'romacs-surface-ime-function
                      (lambda (_symbol value _operation _where)
                        (when value (setq romacs--surface-ime-asked t))))

(defun romacs-surface-ime-unrouted (kind text)
  "Keep TEXT, committed by the input method when no buffer took it, in the
kill ring and say so.  KIND is the step's kind: a `commit' with text is
kept, and a `preedit' is dropped, as the composition it showed has ended
\(its buffer kept the text it showed)."
  (when (and (eq kind 'commit) (not (string-empty-p text)))
    (kill-new text)
    (message "Input method: no buffer took %S; it is in the kill ring" text)))

(defun romacs--surface-ime-dispatch (event)
  "Call the composing buffer's `romacs-surface-ime-function' with EVENT's fields.
EVENT is (romacs-surface-ime KIND TEXT START END BUFFER).  BUFFER, the
buffer the display routed the step to, is nil when it no longer composes
in the selected window; then `romacs-surface-ime-unrouted' has the step."
  (interactive "e")
  (let ((buffer (nth 5 event)))
    (if (buffer-live-p buffer)
        (romacs--buffer-call buffer 'romacs-surface-ime-function (take 4 (cdr event)))
      (romacs-surface-ime-unrouted (nth 1 event) (nth 2 event)))))

(defvar romacs-surface-stream-ended-functions nil
  "Functions called with STREAM-ID and REASON when a surface stream ends.
A stream (one `romacs-surface-connect-stream' made, or the browser
helper's frame socket) whose peer hung up (REASON
`closed') or whose stream broke or carried what Romacs does not read
\(REASON `error') comes as the special event
\(romacs-surface-stream-ended STREAM-ID REASON).  Its bindings stay
until `romacs-surface-detach-stream'; a stream Lisp detached is not
heard.")

(defun romacs--surface-stream-ended (event)
  "Run `romacs-surface-stream-ended-functions' for EVENT,
\(romacs-surface-stream-ended STREAM-ID REASON)."
  (interactive "e")
  (run-hook-with-args 'romacs-surface-stream-ended-functions (nth 1 event) (nth 2 event)))

)

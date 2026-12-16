#!/usr/bin/env python3
"""A keymap popup sized by fit-window-to-buffer, in a private compositor.

Run with no case named, as the gate runs it, it checks the cases in
GATED, each in its own session: the side window below, --layer and
--which-key.  Every run ends in one line per case: PASS, or FAIL with
the check that failed and what it expected and found.

A native --loadup session with a private HOME and init.el shows
keymap_popup_fixture.el's menu with C-c p, dismisses it with q and shows
it again.  keymap-popup displays its buffer in a bottom side window and
fits it with `fit-window-to-buffer', which measures with
`window-text-pixel-size' in the window the host has laid out.  An advice
around the fit records, in the popup's window, what the fit asked and got
and `posn-at-point' at the popup's first and last positions, and in the
main window `posn-at-point' at point.

The judge is the painted scene, not those answers: the popup window's
painted text rows must be exactly its buffer's lines, each row one line
high, with its mode line directly below the last, and each recorded posn's
pixel position must be where the painter drew that glyph.  labwc,
wlr-randr, wtype and grim come from PATH (the gate's headless tools).

With --child-frame, keymap-popup shows its buffer in a child frame
(`keymap-popup-backend-child-frame', fitted by `fit-frame-to-buffer'), a
layer over the frame: the popup's painted rows must be exactly its buffer's
lines, in the child frame's rect, and the root frame's windows and mode
lines must not move while it shows or after it goes.

With --which-key, which-key's `custom' popup type shows its keys in a
layer (romacs-layer.el) after C-x: a strip directly above the minibuffer
(the frame's bottom edge while romacs-complete's minibuffer layer is
hidden), with the root frame's windows unmoved while it shows and after it
goes.
"""
import argparse
import hashlib
import json
import re
from pathlib import Path
import subprocess
import sys
import time
import traceback

import fileio_live as fio

HERE = Path(__file__).resolve().parent
import live_oracle as live

# keymap_popup_fixture.el's menu, shown by C-c p.
SHOW = live.WRITE_WHOLE + '''(load {fixture} nil t)
(global-set-key (kbd "C-c p") (lambda () (interactive) (keymap-popup keymap-popup-fixture-map)))
'''

INIT = SHOW + '''(setq keymap-popup-backend #'keymap-popup-backend-side-window)
(defun popup-live--posn (window pos)
  (let ((posn (posn-at-point pos window)))
    (and posn (list (posn-point posn) (posn-x-y posn) (posn-actual-col-row posn)
                    (posn-object-width-height posn)))))
(defun popup-live--record (fit buffer)
  (let* ((before (get-buffer-window buffer))
         (old (and before (window-pixel-height before)))
         (outcome (condition-case error (progn (funcall fit buffer) 'fitted)
                    (error (list 'error (error-message-string error)))))
         (window (get-buffer-window buffer))
         (main (window-main-window)))
    (with-current-buffer buffer
      (live-write-whole
       (prin1-to-string
        (list :outcome outcome :height-before old
              :lines (count-lines (point-min) (point-max))
              :window-pixel-height (window-pixel-height window)
              :window-body-pixel-height (window-body-height window t)
              :mode-line-height (window-mode-line-height window)
              ;; Its top as painted: past the frame's internal border.
              :window-pixel-top (nth 1 (window-edges window nil nil t))
              :text-left (car (window-inside-pixel-edges window))
              :frame-char-height (frame-char-height)
              :text-size (condition-case error (window-text-pixel-size window nil t nil nil t)
                           (error (error-message-string error)))
              :buffer-text-size (condition-case error (buffer-text-pixel-size buffer window)
                                  (error (error-message-string error)))
              :posn-first (condition-case error (popup-live--posn window (point-min))
                            (error (error-message-string error)))
              :posn-last (condition-case error
                             (popup-live--posn window (save-excursion (goto-char (point-max)) (skip-chars-backward "\\n") (1- (point))))
                           (error (error-message-string error)))
              :main-posn (condition-case error (popup-live--posn main (window-point main))
                                (error (error-message-string error)))
              :main-top (nth 1 (window-edges main nil nil t))
              :main-text-left (car (window-inside-pixel-edges main))
              :line-starts (condition-case error
                               (save-excursion
                                 (goto-char (point-min))
                                 (let (out)
                                   (while (not (eobp))
                                     (push (list (buffer-substring-no-properties (point) (line-end-position))
                                                 (cdr (posn-x-y (posn-at-point (point) window))))
                                           out)
                                     (forward-line 1))
                                   (nreverse out)))
                             (error (error-message-string error)))))
       {state}))
    (if (eq outcome 'fitted) outcome (error "%s" (cadr outcome)))))
(with-eval-after-load 'keymap-popup
  (advice-add 'keymap-popup--fit-side-window :around #'popup-live--record))
'''


CHILD_INIT = SHOW + '''(setq keymap-popup-backend #'keymap-popup-backend-child-frame)
(defun popup-live--root-windows ()
  (mapcar (lambda (w) (list (buffer-name (window-buffer w)) (window-pixel-top w) (window-pixel-height w)))
          (window-list (frame-parent (selected-frame)) 'nomini)))
(defun popup-live--record (buffer)
  (let* ((frame (keymap-popup--session-get buffer :frame))
         (window (frame-root-window frame)))
    (with-current-buffer buffer
      (live-write-whole
       (prin1-to-string
        (list :position (list (car (frame-position frame)) (cdr (frame-position frame)))
              :native (list (frame-native-width frame) (frame-native-height frame))
              :border (frame-parameter frame 'child-frame-border-width)
              :visible (frame-visible-p frame)
              :window-pixel-top (window-pixel-top window)
              :window-pixel-left (window-pixel-left window)
              :text-left (car (window-inside-pixel-edges window))
              :frame-char-height (frame-char-height)
              :mode-line (and (buffer-local-value 'mode-line-format buffer) t)
              :lines (save-excursion
                       (goto-char (point-min))
                       (let (out)
                         (while (not (eobp))
                           (push (buffer-substring-no-properties (point) (line-end-position)) out)
                           (forward-line 1))
                         (nreverse out)))
              :root-windows (popup-live--root-windows)
              :frames (length (frame-list))))
       {state}))))
(with-eval-after-load 'keymap-popup
  (advice-add 'keymap-popup--show-child-frame :after #'popup-live--record))
'''


LAYER_INIT = SHOW + '''(setq keymap-popup-backend #'keymap-popup-backend-layer)
(defun popup-live--root-windows ()
  (mapcar (lambda (w) (list (buffer-name (window-buffer w)) (window-pixel-top w) (window-pixel-height w)))
          (window-list (frame-parent (selected-frame)) 'nomini)))
(defun popup-live--record (buffer)
  (let* ((frame (keymap-popup--session-get buffer :frame))
         (window (frame-root-window frame)))
    (with-current-buffer buffer
      (live-write-whole
       (prin1-to-string
        (list :position (list (car (frame-position frame)) (cdr (frame-position frame)))
              :native (list (frame-native-width frame) (frame-native-height frame))
              :border (frame-parameter frame 'child-frame-border-width)
              :visible (frame-visible-p frame)
              :window-pixel-top (window-pixel-top window)
              :window-pixel-left (window-pixel-left window)
              :text-left (car (window-inside-pixel-edges window))
              :frame-char-height (frame-char-height)
              :mode-line (and (buffer-local-value 'mode-line-format buffer) t)
              :lines (save-excursion
                       (goto-char (point-min))
                       (let (out)
                         (while (not (eobp))
                           (push (buffer-substring-no-properties (point) (line-end-position)) out)
                           (forward-line 1))
                         (nreverse out)))
              :root-windows (popup-live--root-windows)
              :frames (length (frame-list))
              :chrome-bottom (romacs-chrome-bottom (frame-parent frame))
              :inset (frame-internal-border-width (frame-parent frame))
              :parent-text-width (frame-text-width (frame-parent frame))
              :kind (frame-parameter frame 'romacs-popup-kind)
              :margin (romacs-layer-float-gap (frame-parent frame))
              :description (keymap-popup--active-get buffer :resolved-docstring)))
       {state}))))
(with-eval-after-load 'keymap-popup
  (advice-add 'keymap-popup--fit-layer :after
            ;; Its first fit runs as the popup renders, before :show made the panel.
            (lambda (buffer) (when (keymap-popup--session-get buffer :frame) (popup-live--record buffer))))
(defun popup-live--fixture ()
  (interactive)
  (keymap-popup keymap-popup-fixture-map)
  (let* ((buffer (keymap-popup--popup-buffer)) (frame (keymap-popup--session-get buffer :frame))
         (window (frame-root-window frame)))
    (redisplay t)
    (live-write-whole
     (prin1-to-string
      (list :runs (keymap-popup-fixture-placed-runs buffer)
            :position (list (car (frame-position frame)) (cdr (frame-position frame)))
            :text-left (car (window-inside-pixel-edges window)) :text-top (cadr (window-inside-pixel-edges window))
            :column (frame-char-width frame) :line (frame-char-height frame)))
     {faces})))
(global-set-key (kbd "C-c k") #'popup-live--fixture))
'''


REPEAT_INIT = live.WRITE_WHOLE + '''(repeat-mode 1)
(split-window-right)
(defun popup-live--state ()
  (live-write-whole (prin1-to-string (list :command (and (symbolp this-command) (symbol-name this-command))
                                       :window (format "%S" (selected-window))
                                       :repeat (and repeat-in-progress (symbol-name repeat-in-progress))
                                       :hints (and (bound-and-true-p romacs-popup--hints-shown) t)
                                       :bar-repeat (bound-and-true-p romacs-pane-header-repeat)
                                       :hint-window (and (bound-and-true-p romacs-popup--hints-place)
                                                         (format "%S" (car romacs-popup--hints-place)))))
                {state}))
(add-hook 'post-command-hook #'popup-live--state 90)
(advice-add 'romacs-popup--hints-show :after (lambda (&rest _) (popup-live--state)))
'''


PROMPTS_INIT = live.WRITE_WHOLE + '''(load {scenes} nil t)
(defun popup-live--prompt ()
  (interactive)
  (let* ((root (romacs-chrome-root-frame)) (host (romacs--minibuffer-host)) (window (active-minibuffer-window)))
    (live-write-whole
     (prin1-to-string
      (with-current-buffer (window-buffer window)
        (let ((lines (split-string (buffer-substring-no-properties (point-min) (point-max)) "\\n")))
          (list :command (and (symbolp this-command) (symbol-name this-command))
                :host (and host (list (car (frame-position host)) (cdr (frame-position host)) (frame-pixel-width host) (frame-pixel-height host)))
                :body (window-body-width window) :longest (seq-max (mapcar #'string-width lines)) :lines (length lines)
                :rows (/ (cdr (window-text-pixel-size window)) (frame-char-height root))
                :room (/ (frame-text-width root) (frame-char-width root))
                :text-pixels (romacs-complete--measure-prompt (current-buffer) (frame-char-width root) 100000)
                :layer-text (and host (frame-text-width host))
                :depth (minibuffer-depth)))))
     {state})))
(add-hook 'minibuffer-setup-hook (lambda () (run-at-time 0.6 nil #'popup-live--prompt)))
(global-set-key (kbd "<f12>") #'popup-live--prompt)
(define-key minibuffer-local-map (kbd "<f12>") #'popup-live--prompt)
;; The mode turned off in a prompt, then back on outside it.
(define-key minibuffer-local-map (kbd "<f4>") (lambda () (interactive) (romacs-complete-mode -1)))
(global-set-key (kbd "<f3>") (lambda () (interactive) (romacs-complete-mode 1)))
(define-key minibuffer-local-map (kbd "<f2>")
  (lambda () (interactive)
    (live-write-whole (prin1-to-string (list :layer (and (frame-live-p romacs-complete--layer) (frame-visible-p romacs-complete--layer) t)
                                         :host (and (romacs--minibuffer-host) t)
                                         :root (eq (window-frame (minibuffer-window)) (romacs-chrome-root-frame))
                                         :text (substring-no-properties (minibuffer-contents))))
                  {state})))
'''


TOASTS_INIT = live.WRITE_WHOLE + '''(split-window-right)
(defun popup-live--toasts ()
  (live-write-whole
   (prin1-to-string
    (list :toasts (mapcar (lambda (toast)
                            (let ((f (romacs-layer--frame (car toast))))
                              (list (substring-no-properties (nth 1 toast)) (frame-visible-p f)
                                    (car (frame-position f)) (cdr (frame-position f)) (frame-pixel-width f) (frame-pixel-height f)
                                    (and (frame-parameter f 'romacs-layer-glow-face) t))))
                          romacs-layer--toasts)
          :host (let ((host (romacs--minibuffer-host)))
                  (and host (frame-visible-p host)
                       (list (car (frame-position host)) (cdr (frame-position host)) (frame-pixel-width host) (frame-pixel-height host))))
          :pane (window-edges (frame-selected-window (romacs-chrome-root-frame)) t nil t)
          :command (and (symbolp last-command) (symbol-name last-command))))
   {state}))
(defun popup-live-path () (interactive)
  (message "Wrote %s" (expand-file-name "Projects/rust/romacs/lisp/session/romacs-defaults.el" "~")))
(global-set-key (kbd "<f5>") #'popup-live-path)
(add-hook 'post-command-hook (lambda () (run-at-time 0.3 nil #'popup-live--toasts)) 90)
;; A toast while the M-x panel shows (a message there shows in the panel's
;; own echo, as GNU's echo area does over a minibuffer): placed below it.
(add-hook 'minibuffer-setup-hook (lambda () (run-at-time 0.4 nil (lambda () (romacs-layer-toast "Saved frame.rs (41234 bytes)") (run-at-time 0.4 nil #'popup-live--toasts)))))
'''


INDICATORS_INIT = live.WRITE_WHOLE + '''(run-at-time 1 nil (lambda ()
  (switch-to-buffer (get-buffer-create "w.el"))
  (emacs-lisp-mode)
  (insert "(defun alpha ()\n  (list 1\n        2))\n\n(defun beta () 3)\n")
  (goto-char 20)
  (which-function-mode 1)
  (display-time-mode 1)
  (narrow-to-defun)
  ;; From the source buffer, which stays selected; *compilation* shows
  ;; in another window.
  (let ((default-directory (expand-file-name "~/"))) (compile "sleep 120"))
  ;; F9: a name too long for the header, cut in its middle.
  (global-set-key [f9] (lambda () (interactive)
                         (rename-buffer "a-buffer-name-long-enough-that-the-pane-header-cuts-it-in-its-middle.el")))
  (run-at-time 1 nil (lambda ()
    (live-write-whole (prin1-to-string (list :time (substring-no-properties (string-trim display-time-string)) :selected (buffer-name (window-buffer))
                                         :edges (window-pixel-edges) :header (window-tab-line-height)))
                  {state})))))
'''


WHICH_KEY_INIT = live.WRITE_WHOLE + '''(require 'which-key)
(setq which-key-popup-type 'custom
      which-key-custom-show-popup-function #'romacs-popup-which-key-show
      which-key-custom-hide-popup-function #'romacs-popup-which-key-hide
      which-key-custom-popup-max-dimensions-function #'romacs-popup-which-key-max-dimensions
      ;; Not 0.3: the busy indicator's check falls 300 ms after a key, and
      ;; Lisp running then (the card's build) reads as busy since the key.
      which-key-idle-delay 0.6 which-key-idle-secondary-delay 0.05)
(which-key-mode 1)
(defun popup-live--record (&rest _)
  (let* ((frame (and (buffer-live-p which-key--buffer) (romacs-layer--frame-of which-key--buffer)))
         (window (romacs-layer--toast-window)))
    (live-write-whole
     (prin1-to-string
      (list :shown (and frame (frame-visible-p frame) t)
            :kind (and frame (frame-parameter frame 'romacs-popup-kind))
            :position (and frame (list (car (frame-position frame)) (cdr (frame-position frame))))
            :size (and frame (list (frame-pixel-width frame) (frame-pixel-height frame)))
            :title (and frame (with-current-buffer which-key--buffer
                                (buffer-substring-no-properties (point-min) (save-excursion (goto-char (point-min)) (line-end-position)))))
            :page (nth 1 romacs-popup--card)
            :point (let ((xy (posn-x-y (posn-at-point (window-point window) window))) (body (window-edges window t nil t)))
                     (and xy (list (+ (nth 0 body) (car xy)) (+ (nth 1 body) (cdr xy)) (frame-char-width) (frame-char-height))))
            :pane (window-edges window t nil t)
            :chrome-bottom (romacs-chrome-bottom (romacs-chrome-root-frame))
            :command (and (symbolp last-command) (symbol-name last-command))
            :hides popup-live--hides))
     {state})))
;; How many times a shown card was hidden: the next card may follow
;; within which-key's secondary delay, too soon for a scene to show none.
(defvar popup-live--hides 0)
(defun popup-live--card-visible ()
  (let ((frame (and (buffer-live-p which-key--buffer) (romacs-layer--frame-of which-key--buffer))))
    (and frame (frame-visible-p frame))))
(advice-add 'romacs-popup--card-hide :around
            (lambda (hide &rest args)
              ;; A hide counts only when it takes a shown card away.
              (let ((shown (popup-live--card-visible)))
                (prog1 (apply hide args)
                  (when (and shown (not (popup-live--card-visible)))
                    (setq popup-live--hides (1+ popup-live--hides)))))))
(advice-add 'romacs-popup--card-render :after #'popup-live--record)
(advice-add 'romacs-popup--card-hide :after #'popup-live--record)
(add-hook 'post-command-hook (lambda () (run-at-time 0.2 nil #'popup-live--record)) 90)
;; Scenes: an org buffer, a narrow pane, point at the bottom right.
(defun popup-live-org () (interactive)
  (delete-other-windows) (switch-to-buffer (get-buffer-create "notes.org")) (org-mode)
  (erase-buffer) (insert "* Notes\nSome text.\n") (goto-char (point-min)))
(defun popup-live-narrow () (interactive)
  (popup-live-org) (switch-to-buffer "*scratch*") (split-window-right) (split-window-right) (balance-windows)
  (select-window (frame-first-window)))
(defun popup-live-flip () (interactive)
  (delete-other-windows) (switch-to-buffer (get-buffer-create "flip.txt"))
  ;; Lines that fit the window (a truncated line's posn is another matter).
  (erase-buffer) (dotimes (_ 200) (insert (make-string (- (window-body-width) 6) ?x) "\n"))
  (goto-char (point-min)) (forward-line (- (window-body-height) 3)) (end-of-line))
(global-set-key (kbd "<f5>") #'popup-live-org)
(global-set-key (kbd "<f6>") #'popup-live-narrow)
(global-set-key (kbd "<f7>") #'popup-live-flip)
;; Point past a truncated row's right edge: its posn is the edge's.
(defun popup-live-flip-truncated () (interactive)
  (popup-live-flip) (setq truncate-lines t) (setq-local auto-hscroll-mode nil)
  (erase-buffer) (dotimes (_ 200) (insert (make-string 300 ?x) "\n"))
  (goto-char (point-min)) (forward-line (- (window-body-height) 3)) (move-to-column 200))
(global-set-key (kbd "<f10>") #'popup-live-flip-truncated)
(global-set-key (kbd "<f8>") (lambda () (interactive) (which-key-mode (if which-key-mode -1 1))))
'''


def check_repeat(args, output, report, env, process, state, keys, glyphs):
    """C-x o in a split frame: repeat-mode's map shows as hints of its keys
    in a layer (and not also in the pane header); a bare o repeats
    other-window with the hints still shown; another key ends the repeat
    and the hints go."""
    def hint_rows():
        return [text for _, text, _ in rows([g for g in glyphs() if g.get('frame', 1) != 1], 'Text') if 'other-window' in text]

    def read():
        return read_plist(state.read_text()) if state.exists() else {}

    keys('-M', 'ctrl', 'x', '-m', 'ctrl', 'o')
    fio.wait(lambda: read().get('repeat') == 'other-window-repeat-map', args.timeout, 'repeat after C-x o', process)
    first = read()
    fio.wait(lambda: hint_rows(), args.timeout, 'hints after C-x o', process)
    time.sleep(.5)
    fio.shot(output / 'hints.png', env, report)
    shown = read()
    report['captures'].append({'name': 'hints', 'rows': hint_rows(), 'state': shown})
    if shown.get('bar-repeat'):
        raise AssertionError(f"the pane header shows the repeat too: {shown['bar-repeat']!r}")
    state.unlink()
    keys('o')
    fio.wait(lambda: read().get('command') == 'other-window', args.timeout, 'o repeats other-window', process)
    again = read()
    if again['window'] == first['window'] or again.get('repeat') != 'other-window-repeat-map':
        raise AssertionError(f'o did not repeat: {first} then {again}')
    fio.wait(lambda: hint_rows(), args.timeout, 'hints after the repeat', process)
    # The hints follow the selection into the window o selected.
    fio.wait(lambda: read().get('hint-window') == again['window'], args.timeout, 'hints in the selected window', process)
    state.unlink()
    keys('-M', 'ctrl', 'f', '-m', 'ctrl')
    fio.wait(lambda: read().get('command') is not None, args.timeout, 'C-f', process)
    fio.wait(lambda: not hint_rows(), args.timeout, 'hints gone after C-f', process)
    done = read()
    if done.get('repeat'):
        raise AssertionError(f'repeat still in progress after C-f: {done}')
    report['checks'].append({'hints': report['captures'][-1]['rows'], 'repeated': again['window'], 'ended': done.get('command')})


def check_prompts(args, output, report, env, process, state, keys, glyphs):
    """read-from-minibuffer menus laid out for a frame-wide minibuffer, as
    GNU's is (notmuch-jump, read-multiple-choice, a long y-or-n-p): the
    minibuffer's layer widens to the prompt's widest line, centred, so no
    row wraps; where the frame is narrower than that line, the layer takes
    the frame's room and the rows wrap at words."""
    for key, scene in (('F5', 'jump'), ('F6', 'rmc'), ('F7', 'yn')):
        if state.exists():
            state.unlink()
        keys('-k', key)
        fio.wait(state.exists, args.timeout, f'{scene} prompt', process)
        time.sleep(.6)
        probe = read_plist(state.read_text())
        fio.shot(output / f'prompt-{scene}.png', env, report)
        report['captures'].append({'name': scene, 'state': probe})
        x, y, width, height = probe['host']
        fits = probe['longest'] + 2 <= probe['room']
        if fits and (probe['rows'] != probe['lines'] or probe['body'] < probe['longest']):
            raise AssertionError(f'{scene}: {probe["lines"]} lines show in {probe["rows"]} rows, body {probe["body"]} for {probe["longest"]}')
        if not fits and probe['body'] + 4 < probe['room']:
            raise AssertionError(f'{scene}: a prompt wider than the frame in a layer {probe["body"]} wide of {probe["room"]}')
        if abs((x + width / 2) - args.width / 2) > 12:
            raise AssertionError(f'{scene}: layer at {x} {width} wide, not centred in {args.width}')
        keys('-M', 'ctrl', 'g', '-m', 'ctrl')
        time.sleep(.6)
    def probe_now(what):
        if state.exists():
            state.unlink()
        keys('-k', 'F12')
        fio.wait(state.exists, args.timeout, what, process)
        return read_plist(state.read_text())

    def wraps_needlessly(probe):
        # A layer narrower than its text while the room holds it.
        return probe['layer-text'] < min(probe['text-pixels'], (probe['room'] - 2) * 10) - 1

    # Typing into a prompt-only minibuffer widens its layer; deleting narrows it.
    keys('-k', 'F8')
    time.sleep(1)
    keys('q' * 40)
    typed = probe_now('typed')
    keys(*(['-k', 'BackSpace'] * 35))
    deleted = probe_now('deleted')
    fio.shot(output / 'prompt-typed.png', env, report)
    report['captures'].append({'name': 'typed', 'state': typed})
    report['captures'].append({'name': 'deleted', 'state': deleted})
    def fits(probe):
        return probe['text-pixels'] + 20 <= probe['room'] * 10

    if (wraps_needlessly(typed) or wraps_needlessly(deleted) or (fits(typed) and typed['rows'] != 1)
            or deleted['layer-text'] > typed['layer-text'] or (fits(deleted) and deleted['rows'] != 1)):
        raise AssertionError(f'typing {typed}, deleting {deleted}')
    keys('-M', 'ctrl', 'g', '-m', 'ctrl')
    time.sleep(.6)
    # A nested short prompt returns to its long outer one at the outer's width,
    # after RET and after C-g.
    keys('-k', 'F9')
    time.sleep(1)
    outer = probe_now('outer')
    for leave in (['-k', 'Return'], ['-M', 'ctrl', 'g', '-m', 'ctrl']):
        keys('-k', 'F11')
        time.sleep(1)
        keys(*leave)
        time.sleep(.8)
        back = probe_now('back in the outer prompt')
        report['captures'].append({'name': f'nested {leave[-1]}', 'state': back})
        if back['depth'] != 1 or back['layer-text'] != outer['layer-text'] or wraps_needlessly(back):
            raise AssertionError(f'outer {outer}, back {back}')
    keys('-M', 'ctrl', 'g', '-m', 'ctrl')
    time.sleep(.6)
    # A prompt at twice the height is as wide as it is painted.
    keys('-k', 'F10')
    time.sleep(1)
    tall = probe_now('tall')
    fio.shot(output / 'prompt-tall.png', env, report)
    report['captures'].append({'name': 'tall', 'state': tall})
    if wraps_needlessly(tall):
        raise AssertionError(f'tall prompt {tall}')
    keys('-M', 'ctrl', 'g', '-m', 'ctrl')
    time.sleep(.6)
    # A prompt in a small face, more characters than the room's columns: the
    # layer takes the room rather than wrap what fits it.
    keys('-M', 'ctrl', 'c', '-m', 'ctrl', '9')
    time.sleep(1)
    small = probe_now('small')
    fio.shot(output / 'prompt-small.png', env, report)
    report['captures'].append({'name': 'small', 'state': small})
    if small['layer-text'] + 4 * 10 < small['room'] * 10 and small['rows'] > 1:
        raise AssertionError(f'small-face prompt {small}')
    keys('-M', 'ctrl', 'g', '-m', 'ctrl')
    time.sleep(.6)
    # Turned off in a prompt, the mode makes no layer as the user types: the
    # input shows in the frame's own minibuffer line.
    keys('-k', 'F8')
    time.sleep(1)
    keys('-k', 'F4')
    time.sleep(.5)
    keys('abc')
    if state.exists():
        state.unlink()
    keys('-k', 'F2')
    fio.wait(state.exists, args.timeout, 'the prompt with the mode off', process)
    off = read_plist(state.read_text())
    fio.shot(output / 'prompt-mode-off.png', env, report)
    report['captures'].append({'name': 'mode off', 'state': off})
    if off['layer'] or off['host'] or not off['root'] or off['text'] != 'abc':
        raise AssertionError(f'mode off in a prompt: {off}')
    keys('-M', 'ctrl', 'g', '-m', 'ctrl')
    time.sleep(.5)
    keys('-k', 'F3')
    time.sleep(.5)
    report['checks'].append({c['name']: [c['state'].get('body'), c['state'].get('longest'), c['state'].get('rows'), c['state'].get('lines')] for c in report['captures']})


def check_toasts(args, output, report, env, process, state, keys, glyphs):
    """One toast at a time, in the selected pane's top right: a long file
    name abbreviated and cut in its directories; an undefined key's message
    replacing it with the error glow; C-g toasting nothing; a message while
    the M-x panel shows placed below the panel; the next command clearing it."""
    def read():
        return read_plist(state.read_text()) if state.exists() else {}

    def wait_for(pred, what):
        def holds():
            try:
                return pred(read())
            except Exception as error:
                report['state_error'] = repr(error)
                return False
        try:
            fio.wait(holds, args.timeout, what, process)
        except AssertionError:
            report['last_state'] = state.read_text() if state.exists() else None
            raise
        return read()

    keys('-k', 'F5')
    shown = wait_for(lambda s: s.get('command') == 'popup-live-path' and s.get('toasts'), 'path toast')
    time.sleep(.6)
    fio.shot(output / 'toast-path.png', env, report)
    report['captures'].append({'name': 'path', 'state': shown})
    [(text, visible, x, y, width, height, glow)] = shown['toasts']
    left, top, right, bottom = shown['pane']
    if not (visible and text.startswith('Wrote ~/') and '.../' in text and text.endswith('romacs-defaults.el')):
        raise AssertionError(f'path toast {text!r} visible {visible}')
    if not (left <= x and x + width <= right and top <= y) or width > 420 or glow:
        raise AssertionError(f'path toast at {x},{y} {width}x{height} in pane {shown["pane"]}, glow {glow}')
    keys('-k', 'F9')
    error = wait_for(lambda s: s.get('toasts') and 'undefined' in s['toasts'][0][0], 'undefined-key toast')
    time.sleep(.6)
    fio.shot(output / 'toast-error.png', env, report)
    report['captures'].append({'name': 'error', 'state': error})
    if len(error['toasts']) != 1 or not error['toasts'][0][6]:
        raise AssertionError(f'error toast {error["toasts"]}')
    keys('-M', 'ctrl', 'g', '-m', 'ctrl')
    quiet = wait_for(lambda s: s.get('command') == 'keyboard-quit', 'C-g')
    if quiet.get('toasts'):
        raise AssertionError(f'C-g toasted {quiet["toasts"]}')
    keys('-M', 'alt', 'x', '-m', 'alt')
    panel = wait_for(lambda s: s.get('host') and s.get('toasts') and s['toasts'][0][0].startswith('Saved'), 'toast over the panel')
    time.sleep(.6)
    fio.shot(output / 'toast-panel.png', env, report)
    report['captures'].append({'name': 'panel', 'state': panel})
    hx, hy, hw, hh = panel['host']
    _, _, x, y, width, height, _ = panel['toasts'][0]
    if x < hx + hw and hx < x + width and y < hy + hh and hy < y + height:
        raise AssertionError(f'toast at {x},{y} {width}x{height} over the panel {panel["host"]}')
    keys('-M', 'ctrl', 'g', '-m', 'ctrl')
    keys('-M', 'ctrl', 'f', '-m', 'ctrl')
    cleared = wait_for(lambda s: s.get('command') == 'forward-char', 'C-f')
    if any(t[1] for t in cleared.get('toasts') or []):
        raise AssertionError(f'toasts after the next command {cleared["toasts"]}')
    report['checks'].append({'path': text, 'error': error['toasts'][0][0], 'panel': [panel['host'], panel['toasts'][0][2:6]]})


def check_indicators(args, output, report, env, process, state, keys, glyphs):
    """What packages and GNU features show through the standard places
    reaches the selected pane's header (VM2-PANE-HEADER): display-time's
    time and which-function's name (`mode-line-misc-info'), compile's
    `[Compiling]' (`mode-line-modes') from the source buffer, the narrowing
    glyph; with the compilation buffer selected, its process state
    (`mode-line-process').  Minor-mode lighters stay out.  The header's
    zones: the buffer's name in the tab at the pane's left, Elisp's mode
    named without `/l', the right zone flush with the pane's right; a name
    too long for the header cut in its middle, and no glyph over another."""
    def selected():
        """The selected pane's header glyphs, in the order drawn (text order)."""
        setup = read_plist(state.read_text())
        left, top, right, _ = setup['edges']
        return [(g['x'], g['char']) for g in glyphs()
                if g['role'] == 'TabLine' and top <= g['y'] < top + setup['header'] and left <= g['x'] < right]

    def bar():
        return ''.join(c for _, c in sorted(selected()))

    def zones(name, setup):
        """Check the header's glyphs run left to right inside the pane and
        NAME sits in the tab, left of the right zone; NAME's first and last
        x, the header's last x, the pane's left, the right zone's first x
        (after the widest gap past NAME) and the pane's right."""
        drawn = selected()
        xs = [x for x, _ in drawn]
        if any(b <= a for a, b in zip(xs, xs[1:])):
            raise AssertionError(f'header glyphs overlap or run backwards: {drawn}')
        text = ''.join(c for _, c in drawn)
        at = text.find(name)
        if at < 0:
            raise AssertionError(f'{name!r} not in the header {text!r}')
        left_edge, _, right_edge, _ = setup['edges']
        if not left_edge <= xs[0] <= left_edge + 40:
            raise AssertionError(f'the header starts at {xs[0]}, want within the pane from {left_edge}')
        last = at + len(name) - 1
        gaps = [(xs[i + 1] - xs[i], i + 1) for i in range(last, len(xs) - 1)]
        right_start = xs[max(gaps)[1]] if gaps else right_edge
        return xs[at], xs[last], xs[-1], left_edge, right_start, right_edge

    fio.wait(state.exists, args.timeout, 'indicators set up', process)
    setup = read_plist(state.read_text())
    if setup['selected'] != 'w.el':
        raise AssertionError(f'selected {setup}')
    narrow = chr(0xF054E)
    wanted = [setup['time'], '[alpha]', '[Compiling]', narrow]
    fio.wait(lambda: all(w in bar() for w in wanted), args.timeout, f'bar holds {wanted}', process)
    time.sleep(.5)
    fio.shot(output / 'indicators.png', env, report)
    source = bar()
    report['captures'].append({'name': 'indicators', 'bar': source})
    for lighter in ('ElDoc', 'WK', 'Narrow', 'Elisp/l'):
        if lighter in source:
            raise AssertionError(f'the bar shows {lighter!r}: {source!r}')
    if 'Elisp' not in source:
        raise AssertionError(f'the bar does not name the mode: {source!r}')
    first, last, end, left_edge, right_start, right_edge = zones('w.el', setup)
    if first > left_edge + 80 or last >= right_start:
        raise AssertionError(f'w.el at {first}..{last}, not in the tab at the pane left {left_edge} (right zone at {right_start})')
    if end > right_edge or end < right_edge - 40:
        raise AssertionError(f'the right zone ends at {end}, want flush with the pane right {right_edge}')
    report['checks'].append({'name': [first, last, left_edge], 'right_start': right_start})
    # A name too long for the header: cut in its middle, nothing overlapping.
    keys('-k', 'F9')
    fio.wait(lambda: '...' in bar() and 'middle.el' in bar(), args.timeout, 'long name cut in its middle', process)
    time.sleep(.5)
    fio.shot(output / 'long-name.png', env, report)
    zones('middle.el', setup)
    report['captures'].append({'name': 'long-name', 'bar': bar()})
    # The compilation buffer selected: its process state.
    keys('-M', 'ctrl', 'x', '-m', 'ctrl', 'o')
    # Its own pane's header, which the source pane's edges do not cover.
    every = lambda: ' '.join(text for _, text, _ in rows(glyphs(), 'TabLine'))
    fio.wait(lambda: ':run' in every(), args.timeout, 'process state with *compilation* selected', process)
    time.sleep(.5)
    fio.shot(output / 'process.png', env, report)
    report['captures'].append({'name': 'process', 'bar': every()})
    report['checks'].append({'source_bar': source, 'process_bar': report['captures'][-1]['bar']})


def check_which_key(args, output, report, env, process, state, keys, glyphs):
    """which-key's automatic hint is the key-hint card: after C-x, at the
    selected pane's bottom right 12 px in, titled
    by the prefix, in which-key-sort-order's order; C-h pages it in place and the command
    still runs; a sub-prefix key hides it at once and a card for the longer
    prefix follows; C-g ends it.  Then C-c in org, C-h as a prefix, a narrow
    pane, and point at the bottom right (the card flips to the bottom left)."""
    def card_rows():
        return [text for _, text, _ in rows([g for g in glyphs() if g.get('frame', 1) != 1], 'Text')]

    def read():
        return read_plist(state.read_text()) if state.exists() else {}

    def card(title):
        fio.wait(lambda: read().get('shown') and read().get('kind') == 'card' and read().get('title') == title and card_rows(),
                 args.timeout, f'card {title}', process)
        time.sleep(.6)
        return read()

    def gone(what):
        fio.wait(lambda: not card_rows(), args.timeout, f'card gone after {what}', process)

    def hidden(what, before):
        # Hidden by the key though a card for the longer prefix follows
        # within which-key's secondary delay, too soon for a scene to
        # show none: the count of hides passed BEFORE, its count then.
        fio.wait(lambda: (read().get('hides') or 0) > before, args.timeout,
                 f'card hidden after {what} (hides stayed {before})', process)

    def placed(probe, corner='right'):
        (x, y), (width, height) = probe['position'], probe['size']
        left, top, right, bottom = probe['pane']
        inside = left + 12 <= x and x + width <= right - 12 and top + 12 <= y and y + height <= min(bottom, probe['chrome-bottom']) - 12
        at = (x + width == right - 12) if corner == 'right' else (x == left + 12)
        if not (inside and at and y + height == bottom - 12):
            raise AssertionError(f"card at {x},{y} {width}x{height} in pane {probe['pane']} (bar {probe['chrome-bottom']}), want bottom {corner}")

    time.sleep(1)
    # A prefix pending with which-key off, for the busy indicator's sake.
    keys('-k', 'F8')
    time.sleep(.5)
    keys('-M', 'ctrl', 'x', '-m', 'ctrl')
    time.sleep(1.2)
    fio.shot(output / 'pending-no-card.png', env, report)
    keys('-M', 'ctrl', 'g', '-m', 'ctrl')
    keys('-k', 'F8')
    time.sleep(.5)
    keys('-M', 'ctrl', 'x', '-m', 'ctrl')
    cx = card('C-x')
    fio.shot(output / 'card-cx.png', env, report)
    shown = card_rows()
    report['captures'].append({'name': 'C-x', 'rows': shown, 'state': cx})
    placed(cx)
    if not any('+' in row for row in shown[1:]) or not any('switch-to-buffer' in row for row in shown):
        raise AssertionError(f'C-x card rows {shown}')
    keys('-M', 'ctrl', 'h', '-m', 'ctrl')
    fio.wait(lambda: read().get('page') == 1 and card_rows(), args.timeout, 'C-h pages the card', process)
    time.sleep(.6)
    fio.shot(output / 'card-cx-page.png', env, report)
    report['captures'].append({'name': 'C-x page 2', 'rows': card_rows()})
    keys('h')
    fio.wait(lambda: read().get('command') == 'mark-whole-buffer', args.timeout, 'C-x C-h h runs C-x h', process)
    gone('C-x C-h h')
    keys('-M', 'ctrl', 'g', '-m', 'ctrl')
    keys('-M', 'ctrl', 'x', '-m', 'ctrl')
    before = card('C-x').get('hides') or 0
    keys('4')
    hidden('C-x 4', before)
    card('C-x 4')
    keys('-M', 'ctrl', 'g', '-m', 'ctrl')
    gone('C-g')
    for key, title, name in (('F5', 'C-c', 'card-org-cc'), (None, 'C-h', 'card-ch')):
        if key:
            keys('-k', key)
            time.sleep(.5)
        keys('-M', 'ctrl', title[-1], '-m', 'ctrl')
        probe = card(title)
        fio.shot(output / f'{name}.png', env, report)
        report['captures'].append({'name': title, 'rows': card_rows(), 'state': probe})
        placed(probe)
        keys('-M', 'ctrl', 'g', '-m', 'ctrl')
        gone(title)
    keys('-k', 'F6')
    time.sleep(.5)
    keys('-M', 'ctrl', 'x', '-m', 'ctrl')
    narrow = card('C-x')
    fio.shot(output / 'card-narrow.png', env, report)
    report['captures'].append({'name': 'narrow', 'rows': card_rows(), 'state': narrow})
    (x, _), (width, _) = narrow['position'], narrow['size']
    if x < 0 or width > narrow['pane'][2] - narrow['pane'][0] and x + width > 1280:
        raise AssertionError(f'narrow card {narrow}')
    keys('-M', 'ctrl', 'g', '-m', 'ctrl')
    gone('narrow C-g')
    # C-x 4's card is narrow enough for a side: over point at the bottom
    # right, it takes the bottom left.
    keys('-k', 'F7')
    time.sleep(.5)
    keys('-M', 'ctrl', 'x', '-m', 'ctrl')
    card('C-x')
    keys('4')
    flip = card('C-x 4')
    fio.shot(output / 'card-flip.png', env, report)
    report['captures'].append({'name': 'flip', 'state': flip})
    placed(flip, 'left')
    keys('-M', 'ctrl', 'g', '-m', 'ctrl')
    gone('flip C-g')
    keys('-k', 'F10')
    time.sleep(.5)
    keys('-M', 'ctrl', 'x', '-m', 'ctrl')
    card('C-x')
    keys('4')
    flip_truncated = card('C-x 4')
    fio.shot(output / 'card-flip-truncated.png', env, report)
    report['captures'].append({'name': 'flip truncated', 'state': flip_truncated})
    # Point past the truncated row's edge is drawn at its last column, which
    # the card, inset in the pane, does not cover.
    (px, py, cw, ch), (x, y), (width, height) = flip_truncated['point'], flip_truncated['position'], flip_truncated['size']
    if px < x + width and x < px + cw and py < y + height and y < py + ch:
        raise AssertionError(f'card {flip_truncated} over point at {px},{py}')
    keys('-M', 'ctrl', 'g', '-m', 'ctrl')
    gone('flip truncated C-g')
    report['checks'].append({'cx': cx['position'], 'narrow': narrow['position'], 'flip': flip['position']})


def scene_glyphs(text):
    scene = fio.last_scene(text)
    return (scene or {}).get('glyphs', [])


def rows(glyphs, role):
    """ROLE's painted rows, top down: (y, text, [(x, char)])."""
    by_y = {}
    for glyph in glyphs:
        if glyph['role'] == role:
            by_y.setdefault(glyph['y'], []).append((glyph['x'], glyph['char']))
    return [(y, ''.join(c for _, c in sorted(row)), sorted(row)) for y, row in sorted(by_y.items())]


def read_plist(text):
    """The few Lisp shapes the init writes: lists, integers, strings, symbols."""
    tokens, i = [], 0
    while i < len(text):
        c = text[i]
        if c in '()':
            tokens.append(c); i += 1
        elif c.isspace():
            i += 1
        elif c == '"':
            j, out = i + 1, ''
            while text[j] != '"':
                if text[j] == '\\':
                    j += 1
                out += text[j]; j += 1
            tokens.append(('str', out)); i = j + 1
        else:
            j = i
            while j < len(text) and not text[j].isspace() and text[j] not in '()':
                j += 1
            tokens.append(('atom', text[i:j])); i = j

    def parse(at):
        token = tokens[at]
        if token == '(':
            items, at = [], at + 1
            while tokens[at] != ')':
                item, at = parse(at)
                items.append(item)
            # A dotted pair (A . B) reads as [A, B].
            return [x for x in items if x != '.'], at + 1
        kind, value = token
        if kind == 'str':
            return value, at + 1
        try:
            return int(value), at + 1
        except ValueError:
            return (None if value == 'nil' else value), at + 1

    value, _ = parse(0)
    return {key.lstrip(':'): item for key, item in zip(value[::2], value[1::2])}


def lisp_string(text):
    """A printed Lisp string's value (prin1 of an ASCII string)."""
    return json.loads(text)


def multiset(runs):
    return sorted((text, tuple(faces or ())) for text, faces in runs)


def romacs_menu(gnu):
    """GNU's runs as Romacs's menu deliberately draws them
    (ledger/divergences/VM2-MENU-LAYERS.md): the title row is the menu's
    description in `keymap-popup-title' and, right-aligned, the exit hint
    GNU's footer shows (its key and `Dismiss menu'), which leaves the body;
    a submenu's label ends in ` ›' instead of a syntax face's colour."""
    exit_key = next(text for text, faces in gnu['title'] if faces == ['keymap-popup-key'])
    hint = [[exit_key, ['keymap-popup-key']], ['Dismiss menu', None]]
    title = [[text, ['keymap-popup-title']] for text, faces in gnu['title'] if faces != ['keymap-popup-key']] + hint
    body = list(gnu['body'])
    for run in hint:
        body.remove(run)
    body = [[text + ' ›', faces] if faces == ['keymap-popup-submenu'] else [text, faces] for text, faces in body]
    return {'title': title, 'body': body}


def check_layer_faces(args, output, report, env, process, faces_state, keys, glyphs):
    """keymap_popup_fixture.el's menu in Romacs's panel shows every key,
    heading, entry, exit row and title in the faces pinned GNU X11 shows
    them in (keymap_popup_faces.gnu): the same runs, as multisets (the
    panel's width may lay columns out differently), the title its first
    row; and each run is painted in its face's colour."""
    gnu = romacs_menu(json.loads(lisp_string([l for l in (HERE / 'keymap_popup_faces.gnu').read_text().splitlines() if l and not l.startswith(';')][-1])))
    keys('-M', 'ctrl', 'c', '-m', 'ctrl', 'k')
    fio.wait(faces_state.exists, args.timeout, 'fixture popup', process)
    time.sleep(1.5)
    fio.shot(output / 'fixture.png', env, report)
    probe = read_plist(faces_state.read_text())
    runs = [tuple(run) for run in probe['runs']]
    title = [(t, f) for t, f, line, _, _ in runs if line == 0]
    body = [(t, f) for t, f, line, _, _ in runs if line > 0]
    report['checks'].append({'fixture_title': title, 'fixture_runs': len(body)})
    if multiset(title) != multiset(gnu['title']):
        raise AssertionError(f"title runs {title}, GNU's {gnu['title']}")
    if multiset(body) != multiset(gnu['body']):
        missing = set(multiset(gnu['body'])) - set(multiset(body))
        extra = set(multiset(body)) - set(multiset(gnu['body']))
        raise AssertionError(f'panel runs differ from GNU: missing {sorted(missing)}, extra {sorted(extra)}')
    # Painted: the glyph at each run's first cell draws in its face's colour.
    left, top = probe['position']
    painted = {(round(g['x']), round(g['y'])): g for g in glyphs() if g.get('frame', 1) != 1 and g['role'] == 'Text'}
    wrong = []
    for text, faces, line, column, color in runs:
        x, y = left + probe['text-left'] + column * probe['column'], top + probe['text-top'] + line * probe['line']
        glyph = painted.get((x, y))
        if glyph is None or glyph.get('char') != text[0] or glyph.get('foreground', '').lower() != color:
            wrong.append((text, faces, color, glyph and (glyph.get('char'), glyph.get('foreground'))))
    if wrong:
        raise AssertionError(f'runs painted in other colours: {wrong[:6]}')
    keys('q')


def show_popup(keys):
    """C-c p: SHOW's binding."""
    keys('-M', 'ctrl', 'c', '-m', 'ctrl', 'p')


def check_child_frame(args, output, report, env, process, state, keys, glyphs, log_path):
    """The popup is a child frame: its rows are its buffer's lines in its
    rect, painted over the root frame, whose windows never move."""
    def root(role):
        return rows([g for g in glyphs() if g.get('frame', 1) == 1], role)

    fio.wait(state.exists, args.timeout, 'first popup', process)
    state.unlink()
    keys('q')
    show_popup(keys)
    fio.wait(state.exists, args.timeout, 'popup shown', process)
    probe = read_plist(state.read_text())
    report['probe'] = probe

    def popup_rows():
        return rows([g for g in glyphs() if g.get('frame', 1) != 1], 'Text')

    fio.wait(lambda: any(text.strip() for _, text, _ in popup_rows()), args.timeout, 'popup painted', process)
    time.sleep(1.5)
    fio.shot(output / 'popup.png', env, report)
    # The root frame's bands: its panes' headers (VM2-PANE-HEADER).
    shown = {'root_mode_lines': [(y, t) for y, t, _ in root('TabLine') + root('ModeLine')], 'popup_rows': [(y, t) for y, t, _ in popup_rows()]}
    report['captures'].append({'name': 'popup', **shown})
    lines = [line.rstrip() for line in probe['lines'] if line.strip()]
    # A line as wide as the window continues on the next row, as GNU
    # shows it without fringes (the last column holds the `\\').
    painted, carry = [], ''
    for _, text in shown['popup_rows']:
        if text.endswith('\\'):
            carry += text[:-1]
            continue
        painted.append((carry + text).rstrip())
        carry = ''
    painted = [text for text in painted if text.strip()]
    # Romacs's panel pads its columns with `:align-to' stretches
    # (romacs-grid.el), which the scene lists as no characters: its rows
    # are compared without their blanks.
    same = (lambda a, b: [''.join(t.split()) for t in a] == [''.join(t.split()) for t in b]) if args.layer else (lambda a, b: a == b)
    if not same(painted, lines):
        raise AssertionError(f'popup painted {painted} for its lines {lines}')
    # Its rows start at its window's top inside the frame's rect, a line apart.
    left, top = probe['position']
    first_y = shown['popup_rows'][0][0]
    line = probe['frame-char-height']
    if first_y != top + probe['window-pixel-top']:
        raise AssertionError(f"first popup row at {first_y}, frame top {top} + window top {probe['window-pixel-top']}")
    ys = [y for y, _ in shown['popup_rows']]
    if any(not line <= b - a <= 2 * line + 1 for a, b in zip(ys, ys[1:])):
        raise AssertionError(f'popup rows at {ys}, not a line ({line}px) apart')
    width, height = probe['native']
    xs = [x for _, _, row in popup_rows() for x, _ in row]
    if min(xs) < left + probe['text-left'] or max(xs) >= left + width:
        raise AssertionError(f'popup glyphs span {min(xs)}..{max(xs)}, frame at {left} width {width}')
    if ys[-1] + line > top + height:
        raise AssertionError(f'last popup row {ys[-1]} below the frame bottom {top + height}')
    if args.layer:
        # Romacs's panel: a card centred on the frame, floating
        # `romacs-layer-float-gap' above the chrome's bottom, its title (the
        # menu's description) its first row, no mode line of its own, and
        # no context segment in a pane header.
        if probe['kind'] != 'panel' or probe['mode-line']:
            raise AssertionError(f"panel kind {probe['kind']}, mode line {probe['mode-line']}")
        centre = probe['inset'] + probe['parent-text-width'] / 2
        if abs(left + width / 2 - centre) > 1 or top + height != probe['chrome-bottom'] - probe['margin']:
            raise AssertionError(f"panel at {left},{top} {width}x{height}, centre {centre}, chrome bottom {probe['chrome-bottom']}")
        # The title row: the description, the exit hint at its right.
        if not lines or not lines[0].strip().startswith(probe['description']) or not lines[0].rstrip().endswith('Dismiss menu'):
            raise AssertionError(f'title row {lines[:1]}, description {probe["description"]!r} then the exit hint')
        bar = ' '.join(t for _, t in shown['root_mode_lines'])
        if 'Dismiss' in bar or probe['description'] in bar:
            raise AssertionError(f'a pane header shows the popup: {bar!r}')
        report['checks'].append({'panel_title': lines[0], 'panel_rows': len(lines)})
    # The root frame's windows are as they were with the popup gone.
    keys('q')
    fio.wait(lambda: not popup_rows(), args.timeout, 'popup gone', process)
    time.sleep(1)
    fio.shot(output / 'gone.png', env, report)
    gone = [(y, t) for y, t, _ in root('TabLine') + root('ModeLine')]
    report['captures'].append({'name': 'gone', 'root_mode_lines': gone})
    if [y for y, _ in gone] != [y for y, _ in shown['root_mode_lines']]:
        raise AssertionError(f"root mode lines at {[y for y, _ in gone]} after, {[y for y, _ in shown['root_mode_lines']]} while the popup showed")
    report['checks'].append({'popup_lines': len(lines), 'popup_rect': [left, top, width, height],
                             'root_windows': probe['root-windows'], 'root_mode_line_y': [y for y, _ in gone]})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', required=True)
    parser.add_argument('--output', required=True)
    parser.add_argument('--timeout', type=float, default=120)
    parser.add_argument('--font', default='Iosevka')
    parser.add_argument('--font-size', default='14')
    parser.add_argument('--child-frame', action='store_true', help="keymap-popup's child-frame backend")
    parser.add_argument('--which-key', action='store_true', help="which-key's popup in a layer")
    parser.add_argument('--layer', action='store_true', help="keymap-popup's Romacs panel backend")
    parser.add_argument('--width', type=int, default=1280, help='the output width: a narrow one reflows the menu')
    parser.add_argument('--repeat', action='store_true', help="repeat-mode's map as hints after C-x o")
    parser.add_argument('--indicators', action='store_true', help="packages' indicators in the pane header")
    parser.add_argument('--toasts', action='store_true', help='messages as toasts')
    parser.add_argument('--prompts', action='store_true', help='read-from-minibuffer menus in the minibuffer layer')
    parser.add_argument('--theme', help='a theme loaded first (catppuccin-latte: a light one)')
    args = parser.parse_args()
    cases = ('prompts', 'toasts', 'indicators', 'repeat', 'which_key', 'child_frame', 'layer')
    if not any(getattr(args, case) for case in cases):
        # No case named (the gate's run): every case it holds, each in its
        # own session under OUTPUT/CASE, one verdict line each.
        statuses = []
        for case in GATED:
            try:
                statuses.append(run(argparse.Namespace(**{**vars(args), **{c: c == case for c in cases},
                                                          'output': str(Path(args.output) / (case or 'side-window'))})))
            except Exception as failed:  # noqa: BLE001 - one case failing to set up still leaves the others theirs
                if not getattr(failed, 'reported', False):
                    print(f"FAIL popup_live {case or 'side-window'}: setup: {failed!r}")
                statuses.append(1)
        return 0 if all(status == 0 for status in statuses) else 1
    return run(args)


# The cases a run that names none checks: keymap-popup's side window and
# Romacs panel, and which-key's key-hint card.
GATED = (None, 'layer', 'which_key')


def run(args):
    """One case of the harness, ARGS naming it (none: the side window)."""
    binary = Path(args.binary).resolve()
    output = Path(args.output).resolve()
    output.mkdir(parents=True, exist_ok=False)
    report = {'binary': str(binary), 'binary_sha256': hashlib.sha256(binary.read_bytes()).hexdigest(),
              'status': 'FAIL', 'captures': [], 'checks': []}
    paths = {}

    def prepare(s):
        paths.update(state=s.work / 'popup-state.el', faces=s.work / 'popup-faces.el')
        state = paths['state']
        init = (PROMPTS_INIT if args.prompts else TOASTS_INIT if args.toasts else INDICATORS_INIT if args.indicators else REPEAT_INIT if args.repeat
                else WHICH_KEY_INIT if args.which_key else CHILD_INIT if args.child_frame else LAYER_INIT if args.layer else INIT)
        if args.theme:
            # Doubled braces survive the init's format below.
            init = f"(mapc #'disable-theme custom-enabled-themes) (load-theme '{args.theme} t)\n" + init
        (s.home / 'config/romacs/init.el').write_text(
            init.format(state=json.dumps(str(state)), fixture=json.dumps(str(HERE / 'keymap_popup_fixture.el')),
                        faces=json.dumps(str(paths['faces']))) if args.layer
            else init.format(state=json.dumps(str(state)), scenes=json.dumps(str(HERE / 'prompt_scenes.el'))) if args.prompts
            else init.format(state=json.dumps(str(state)), fixture=json.dumps(str(HERE / 'keymap_popup_fixture.el'))))

    # Which case this run checks, named in its one-line verdict.
    variant = next((flag for flag in ('prompts', 'toasts', 'indicators', 'repeat', 'which_key', 'child_frame', 'layer')
                    if getattr(args, flag)), 'side-window')
    try:
        with live.session(binary, output, prefix='popup-live-', size=f'{args.width}x800', prepare=prepare, report=report,
                          env={'ROMACS_GUI_FONT': args.font, 'ROMACS_GUI_FONT_SIZE': args.font_size}) as live_session:
            try:
                process, env, log_path, root, work = live_session.process, live_session.env, live_session.log, live_session.root, live_session.work
                state, faces_state = paths['state'], paths['faces']
                # Every client below connects to XDG_RUNTIME_DIR/WAYLAND_DISPLAY:
                # the private compositor's socket, never the user's display.
                socket = Path(env['XDG_RUNTIME_DIR']) / env['WAYLAND_DISPLAY']
                assert socket.is_socket() and socket.parent == root, socket
                assert 'DISPLAY' not in env
                report['wayland_socket'] = str(socket)

                def glyphs():
                    return scene_glyphs(log_path.read_text(errors='replace'))

                def keys(*parts):
                    subprocess.run(['wtype', '-d', '40', *parts], env=env, check=True, timeout=20)
                    time.sleep(.15)

                def text_rows():
                    return [text for _, text, _ in rows(glyphs(), 'Text')]

                def mode_lines():
                    # Each pane's header, its mode line's segments
                    # (VM2-PANE-HEADER); a GNU band where a window has one.
                    return [text for _, text, _ in rows(glyphs(), 'TabLine') + rows(glyphs(), 'ModeLine')]

                fio.wait(lambda: text_rows(), args.timeout, 'first frame', process)
                if args.prompts:
                    time.sleep(1)
                    check_prompts(args, output, report, env, process, state, keys, glyphs)
                    report['status'] = 'PASS'
                    return 0
                if args.toasts:
                    time.sleep(1)
                    check_toasts(args, output, report, env, process, state, keys, glyphs)
                    report['status'] = 'PASS'
                    return 0
                if args.indicators:
                    check_indicators(args, output, report, env, process, state, keys, glyphs)
                    report['status'] = 'PASS'
                    return 0
                if args.repeat:
                    time.sleep(1)
                    check_repeat(args, output, report, env, process, state, keys, glyphs)
                    report['status'] = 'PASS'
                    return 0
                if args.which_key:
                    time.sleep(1)
                    check_which_key(args, output, report, env, process, state, keys, glyphs)
                    report['status'] = 'PASS'
                    return 0
                time.sleep(1)
                report['captures'].append({'name': 'started', 'rows': text_rows(), 'mode_lines': mode_lines()})
                show_popup(keys)
                if args.child_frame or args.layer:
                    check_child_frame(args, output, report, env, process, state, keys, glyphs, log_path)
                    if args.layer:
                        check_layer_faces(args, output, report, env, process, faces_state, keys, glyphs)
                    report['status'] = 'PASS'
                    return 0
                # Shown, dismissed and shown again, refitting.
                fio.wait(state.exists, args.timeout, 'first popup fit', process)
                report['first_fit'] = state.read_text()
                state.unlink()
                keys('q')
                show_popup(keys)
                fio.wait(state.exists, args.timeout, 'popup fit', process)
                fio.wait(lambda: mode_lines() and any('Navigate' in row for row in text_rows()),
                         args.timeout, 'popup painted', process)
                time.sleep(1.5)
                fio.shot(output / 'popup.png', env, report)
                painted = glyphs()
                report['captures'].append({'name': 'popup', 'rows': text_rows(), 'mode_lines': mode_lines()})
                probe = read_plist(state.read_text())
                report['probe'] = probe
                report['probe_source'] = state.read_text()
                if probe['outcome'] != 'fitted':
                    raise AssertionError(f"fit-window-to-buffer: expected fitted, got {probe['outcome']}")
                # The popup is the bottom window: its text is the rows between
                # its top and its body's bottom edge.  A GUI window has no
                # mode-line row (its pane header owns it), so the
                # edge comes from the window's geometry, not a painted band.
                text = rows(painted, 'Text')
                line = probe['frame-char-height']
                top = probe['window-pixel-top']
                # The text-size counts the window's mode line (none under
                # pane headers); the body excludes it and the divider.
                band = probe['mode-line-height']
                edge = top + probe['window-body-pixel-height']
                popup_rows = [r for r in text if top <= r[0] < edge]
                report['checks'].append({'popup_rows': [t for _, t, _ in popup_rows], 'edge': edge, 'top': top})
                # Each line's painted row is where posn-at-point puts it,
                # every nonblank line is painted, and nothing is cut.
                starts = probe['line-starts']
                if not isinstance(starts, list):
                    raise AssertionError(f'line starts: {starts}')
                painted_at = {y: text for y, text, _ in popup_rows}
                # Columns are padded with `:align-to' stretches (romacs-grid.el),
                # which the scene lists as no characters: rows compare without
                # their blanks, and each run of text starts at its column.
                bare = lambda t: ''.join(t.split())
                column = probe['posn-first'][3][0]
                for line_text, y in starts:
                    if line_text.strip() and bare(painted_at.get(top + y, '')) != bare(line_text):
                        raise AssertionError(f'line {line_text!r} at {top + y}: painted {painted_at.get(top + y)!r}')
                glyphs_at = {y: row for y, _, row in popup_rows}
                for line_text, y in starts:
                    row = glyphs_at.get(top + y)
                    if not row:
                        continue
                    # Column 0 is the window's text left (a row that starts
                    # with an empty column starts with a stretch, no glyph).
                    left = probe['text-left']
                    # A title row's exit hint is aligned to the window's right
                    # edge, not to its column in the string: painted right of
                    # the title, past a gap of two columns at least.
                    hint = re.search(r'\S+  (Dismiss menu|Back)\s*$', line_text) if [line_text, y] == list(starts[0]) else None
                    if hint:
                        title_end = left + len(line_text[:hint.start()].rstrip()) * column
                        key = line_text[hint.start()]
                        if not any(gx >= title_end + 2 * column - 1.5 and ch == key for gx, ch in row):
                            raise AssertionError(f'title row {line_text!r}: exit hint {key!r} not painted right of the title (from x {title_end})')
                        line_text = line_text[:hint.start()]
                    for start in (m.start() for m in re.finditer(r'(?<=  )\S', line_text)):
                        x = left + start * column
                        if not any(abs(gx - x) < 1.5 and ch == line_text[start] for gx, ch in row):
                            raise AssertionError(f'line {line_text!r}: {line_text[start]!r} not painted at column {start} (x {x})')
                if len([t for t, _ in starts if t.strip()]) != len(popup_rows):
                    raise AssertionError(f'{len(popup_rows)} painted rows for lines {starts}')
                width, height = probe['text-size']
                text_bottom = top + height - band
                if text_bottom > edge:
                    raise AssertionError(f'text ends at {text_bottom}, below the body edge at {edge}')
                # fit-window-to-buffer rounds to whole lines (pixelwise nil),
                # fitting the text and what the window has besides its body
                # (its bottom divider under the pane chrome), as GNU's does.
                needed = height - band + probe['window-pixel-height'] - probe['window-body-pixel-height']
                if probe['window-pixel-height'] != -(-needed // line) * line:
                    raise AssertionError(f"window {probe['window-pixel-height']}px for {height}px of text and {needed - height}px besides")
                if edge - text_bottom >= line:
                    raise AssertionError(f'{edge - text_bottom}px of blank rows above the body edge')
                widest = max(x for _, _, row in popup_rows for x, _ in row)
                report['checks'].append({'text_size': [width, height], 'painted_last_glyph_x': widest})
                # Each posn's X, Y is where the painter drew its glyph: X and
                # Y count from the window's text area, which starts after
                # its left margin (keymap-popup's buffer has one) and
                # includes its header line (posn-at-x-y's doc).
                for name, window_top, text_left in (('posn-first', top, probe['text-left']),
                                                    ('posn-last', top, probe['text-left']),
                                                    ('main-posn', probe['main-top'], probe['main-text-left'])):
                    posn = probe[name]
                    if not isinstance(posn, list):
                        raise AssertionError(f'{name}: {posn}')
                    _, (x, y), _, _ = posn
                    at = [g for g in painted if g['role'] == 'Text' and g['x'] == text_left + x and g['y'] == window_top + y]
                    report['checks'].append({name: posn, 'text_left': text_left, 'painted': [g['char'] for g in at]})
                    if name != 'main-posn' and not at:
                        raise AssertionError(f'{name} {posn}: no glyph painted at ({text_left + x}, {window_top + y})')
                report['status'] = 'PASS'
            except Exception as failed:
                # The check that failed: the innermost line of this file
                # the error came through, for the verdict.
                here = [f for f in traceback.extract_tb(failed.__traceback__) if f.filename == __file__]
                if here:
                    report['failed_check'] = f'{here[-1].name}:{here[-1].lineno}'
                raise
    finally:
        # The verdict says which case ran and, failing, why: the error the
        # check raised, and where its report and shots are.  An error
        # leaving this case is marked reported, so a caller prints no second.
        if (raised := sys.exc_info()[1]) is not None:
            # An error escaping the session (its teardown too) fails the case.
            report['status'] = 'FAIL'
            report.setdefault('error', repr(raised))
            raised.reported = True
        print(f"{report['status']} popup_live {variant}" +
              ('' if report['status'] == 'PASS' else
               f": {report.get('failed_check', 'before any check')}: {report.get('error', 'no check completed')}"
               f" (report {output / 'report.json'})"))
    return 0 if report['status'] == 'PASS' else 1


if __name__ == '__main__':
    raise SystemExit(main())

;;; romacs-macos.el --- GNU NS's modifier keys and Command bindings on macOS  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; On macOS Romacs's window is a `pgtk' frame like any other, but its
;; keyboard is a Mac's, and GNU's NS port says what that keyboard's
;; modifier keys are: `ns-command-modifier', `ns-alternate-modifier',
;; `ns-control-modifier' and their right-hand twins (nsterm.m), with
;; ns-win.el's `mac-' names for them.  Each is `control', `meta', `alt',
;; `hyper', `super', `shift' (or GNU's single letters, `C', `M', `s'...)
;; or `none', a right-hand one also `left' (its left key's value), or
;; GNU's (:ordinary SYM :function SYM :mouse SYM) plist: :ordinary for a
;; key that types a character, :function for a function key (arrows,
;; F-keys, Return, Tab...), :mouse for a click or the wheel.  Anything
;; else makes the key no modifier.  The defaults are GNU's: Command is
;; super and Option meta.  An Option key whose value is `none' composes
;; characters (é, €, ¥) as macOS's own does; a Command key whose value
;; is `none' keeps its chords for macOS, and they are no keys for Emacs.
;;
;; The display cooks each key's modifiers natively, so whenever one of
;; these variables changes the whole policy is sent again
;; (`romacs--set-modifier-policy').  Carbon Emacs's
;; `mac-command-key-is-meta' and `mac-option-key-is-meta' are read too:
;; non-nil makes that key meta.
;;
;; While Command is super or `none' the application menu keeps Command+Q
;; and Command+H, and GNU NS's other Command bindings (ns-win.el) are
;; global here: Command+C copies, Command+V yanks, and so on.
;;
;; macOS asks Romacs to quit from the menu's Quit, the Dock's and a
;; logout's as the event `ns-power-off', as in GNU's NS port:
;; `romacs-macos-power-off' offers to save and ends the session, or tells
;; the display it stays, so a logout stops.

;;; Code:

(defvar ns-command-modifier 'super
  "The modifier the left Command key stands for.
`control', `meta', `alt', `hyper', `super' or `shift', or `none', when
its chords are macOS's own; or a plist of one for each kind of event,
\=(:ordinary SYM :function SYM :mouse SYM).")

(defvar ns-right-command-modifier 'left
  "The modifier the right Command key stands for.
As `ns-command-modifier', or `left' for that variable's value.")

(defvar ns-alternate-modifier 'meta
  "The modifier the left Option key stands for.
`control', `meta', `alt', `hyper', `super' or `shift', or `none', when
the key composes characters as macOS's own Option key does; or a plist
of one for each kind of event, (:ordinary SYM :function SYM :mouse SYM).")

(defvar ns-right-alternate-modifier 'left
  "The modifier the right Option key stands for.
As `ns-alternate-modifier', or `left' for that variable's value.")

(defvar ns-control-modifier 'control
  "The modifier the left Control key stands for.
`control', `meta', `alt', `hyper', `super' or `shift', or `none' for
none; or a plist of one for each kind of event,
\=(:ordinary SYM :function SYM :mouse SYM).")

(defvar ns-right-control-modifier 'left
  "The modifier the right Control key stands for.
As `ns-control-modifier', or `left' for that variable's value.")

(defvar ns-function-modifier 'none
  "The modifier the Function key stands for.
Romacs's display does not see the Function key, so this has no effect.")

(defvar mac-command-key-is-meta nil
  "Non-nil makes both Command keys meta, as in Carbon Emacs.")

(defvar mac-option-key-is-meta nil
  "Non-nil makes both Option keys meta, as in Carbon Emacs.")

;; ns-win.el's names for them.
(with-no-warnings
  (defvaralias 'ns-option-modifier 'ns-alternate-modifier)
  (defvaralias 'ns-right-option-modifier 'ns-right-alternate-modifier)
  (defvaralias 'mac-command-modifier 'ns-command-modifier)
  (defvaralias 'mac-right-command-modifier 'ns-right-command-modifier)
  (defvaralias 'mac-control-modifier 'ns-control-modifier)
  (defvaralias 'mac-right-control-modifier 'ns-right-control-modifier)
  (defvaralias 'mac-option-modifier 'ns-option-modifier)
  (defvaralias 'mac-right-option-modifier 'ns-right-option-modifier)
  (defvaralias 'mac-function-modifier 'ns-function-modifier))

(defconst romacs-macos--modifier-variables
  '(ns-command-modifier ns-right-command-modifier
    ns-alternate-modifier ns-right-alternate-modifier
    ns-control-modifier ns-right-control-modifier
    mac-command-key-is-meta mac-option-key-is-meta)
  "The variables the modifier policy is made of.")

(defun romacs-macos--family (left right legacy)
  "The (LEFT-SIDE RIGHT-SIDE) values of a family's two keys.
LEFT and RIGHT are its variables' values, RIGHT `left' for LEFT's;
LEGACY non-nil makes both sides meta.  A value stays as given, a
plist among them."
  (if legacy
      '(meta meta)
    (list left (if (eq right 'left) left right))))

(defun romacs-macos-modifier-policy (&optional symbol value)
  "The modifier policy, a list of six values.
They are the left and right Command, Option and Control keys' values
from `romacs-macos--modifier-variables', each a modifier's symbol or a
plist by kind of event, SYMBOL's (or that of the variable it aliases)
taken as VALUE when SYMBOL is non-nil."
  (let* ((symbol (and symbol (indirect-variable symbol)))
         (get (lambda (variable) (if (eq variable symbol) value (symbol-value variable)))))
    (append (romacs-macos--family (funcall get 'ns-command-modifier)
                                  (funcall get 'ns-right-command-modifier)
                                  (funcall get 'mac-command-key-is-meta))
            (romacs-macos--family (funcall get 'ns-alternate-modifier)
                                  (funcall get 'ns-right-alternate-modifier)
                                  (funcall get 'mac-option-key-is-meta))
            (romacs-macos--family (funcall get 'ns-control-modifier)
                                  (funcall get 'ns-right-control-modifier)
                                  nil))))

(defun romacs-macos-send-modifier-policy (&optional symbol value)
  "Send the display the modifier policy, SYMBOL taken as VALUE.
Return non-nil when the display honours it: an open display on macOS."
  (apply #'romacs--set-modifier-policy (romacs-macos-modifier-policy symbol value)))

(defun romacs-macos--watch (symbol value operation where)
  "Send the policy with SYMBOL's new VALUE: a variable watcher.
OPERATION and WHERE are the watcher's; a buffer-local change is not the
keyboard's, and is ignored."
  (when (and (null where) (memq operation '(set let unlet makunbound)))
    (romacs-macos-send-modifier-policy symbol (and (not (eq operation 'makunbound)) value))))

(dolist (variable romacs-macos--modifier-variables)
  (add-variable-watcher variable #'romacs-macos--watch))

;; A policy set before the display opened is sent once it has.
(add-hook 'window-setup-hook #'romacs-macos-send-modifier-policy)

;;;; GNU NS's Command bindings (ns-win.el), those of commands every
;;;; build has.

(dolist (binding '(([?\s-,] . customize) ([?\s-'] . next-window-any-frame)
                   ([?\s-`] . other-frame) ([?\s-:] . ispell) ([?\s-?] . info)
                   ([?\s-^] . kill-some-buffers) ([?\s-&] . kill-current-buffer)
                   ([?\s-D] . dired) ([?\s-E] . edit-abbrevs) ([?\s-L] . shell-command)
                   ([?\s-M] . manual-entry) ([?\s-a] . mark-whole-buffer)
                   ([?\s-c] . kill-ring-save) ([?\s-d] . isearch-repeat-backward)
                   ([?\s-e] . isearch-yank-kill) ([?\s-f] . isearch-forward)
                   ([?\s-F] . isearch-backward) ([?\s-g] . isearch-repeat-forward)
                   ([?\s-j] . exchange-point-and-mark) ([?\s-k] . kill-current-buffer)
                   ([?\s-l] . goto-line) ([?\s-m] . iconify-frame) ([?\s-n] . make-frame)
                   ([?\s-q] . save-buffers-kill-emacs) ([?\s-s] . save-buffer)
                   ([?\s-u] . revert-buffer) ([?\s-v] . yank) ([?\s-w] . delete-frame)
                   ([?\s-x] . kill-region) ([?\s-z] . undo)
                   ([?\s-+] . text-scale-adjust) ([?\s-=] . text-scale-adjust)
                   ([?\s--] . text-scale-adjust) ([?\s-0] . text-scale-adjust)
                   ([?\s-|] . shell-command-on-region)
                   ([s-right] . move-end-of-line) ([s-left] . move-beginning-of-line)))
  (define-key global-map (car binding) (cdr binding)))

(defun romacs-macos-power-off ()
  "Answer macOS's request to quit: offer to save, and end the session.
Run `save-buffers-kill-emacs'; when it returns, or a quit or an error
leaves it, without ending the session, tell the display the request is
declined (`romacs--decline-quit'), so a logout waiting on Romacs stops."
  (interactive)
  (unwind-protect (save-buffers-kill-emacs)
    (romacs--decline-quit)))

;; The application's Quit (its menu's, the Dock's, a logout's) arrives as
;; this event, as in GNU's NS port (ns-win.el binds it to
;; `save-buffers-kill-emacs', which this command runs).
(define-key global-map [ns-power-off] #'romacs-macos-power-off)

(romacs-macos-send-modifier-policy)

(provide 'romacs-macos)
;;; romacs-macos.el ends here

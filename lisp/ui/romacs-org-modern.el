;;; romacs-org-modern.el --- org-modern in every Org buffer  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; `romacs-org-modern-mode' turns the bundled `org-modern-mode'
;; (lisp/packages/org-modern) on in each Org buffer as it opens, layers
;; Romacs's own responsive table surfaces (`lisp/ui/romacs-org-table.el')
;; and architectural heading/block/motion chrome
;; (`lisp/ui/romacs-org-chrome.el'), and styles each agenda with
;; `org-modern-agenda'.  Unlike `global-org-modern-mode', which loads
;; org-modern and with it Org, turning it on loads neither: only hooks
;; are set, and styling loads with the first Org buffer.
;;
;; The mode owns only what it turned on: its own hook functions, and the
;; buffers whose styling it started (`romacs-org-modern--owned').  A user's
;; own `org-modern-mode' or `org-modern-agenda', on a hook or by hand, is
;; left alone when the mode turns off, and a buffer whose `org-modern-mode'
;; the user turns off is no longer the mode's.
;;
;; `org-modern-agenda' overwrites the faces Org gave an agenda, and Org
;; then copies them around, so only a rebuild gives an agenda back plain.
;; Turning the mode off rebuilds each owned agenda, except one with remote
;; undo pending or its Columns view on: a rebuild (`org-agenda-redo') would
;; lose those, so that agenda keeps its styling until its next rebuild.
;;
;; org-modern's horizontal rules are crisp GPU hairlines in
;; `romacs-ui-rule''s colour, and its tags are the kit's chips at body
;; height (lisp/ui/romacs-ui-faces.el).  In a buffer it styles:
;; - Checked boxes take the kit's success colour, open ones the text's own;
;; - Tables use responsive Romacs UI surfaces (`romacs-org-table-mode')
;;   that never wrap into broken fences in narrow split panes;
;; - Headings use crisp GPU geometric nodes, level-1 trailing hairline
;;   rules, and a gently breathing GPU beacon on the active section
;;   (`romacs-org-chrome-mode'), replacing flat triangles;
;; - `#+title:' is a property like `#+author:' and `#+date:': a quiet
;;   keyword beside its theme-coloured title at body height
;;   (`romacs-org-modern-title');
;;   where a theme draws level 1 or 2 in plain text or near error red,
;;   they take non-error kit accents (`romacs-org-modern-level-1' / `-2').
;; Each option is set only while the user keeps its standard value.
;;
;; `romacs-defaults-mode' turns it on (`romacs-defaults-settings');
;; `(romacs-org-modern-mode -1)' in the init, or Customize, turns it off.

;;; Code:

;; The package's own autoloads come only with --loadup's bundled ones;
;; its directory is on every launch's `load-path', -Q's and batch's too.
(autoload 'org-modern-mode "org-modern" "Modern looks for Org." t)
(autoload 'org-modern-agenda "org-modern" "Finalize Org agenda highlighting.")
(autoload 'romacs-org-table-mode "romacs-org-table" "Render Org tables as Romacs UI surfaces." t)
(autoload 'romacs-org-chrome-mode "romacs-org-chrome" "Architectural headings, blocks, and GPU motion for Org." t)
(declare-function org-modern--pre-redisplay "org-modern" (_))
(defvar org-modern-mode)
(defvar org-modern-mode-hook)
(defvar org-agenda-finalize-hook)
(defvar org-agenda-undo-list)
(defvar org-agenda-pending-undo-list)
(defvar org-agenda-columns-active)
(declare-function org-agenda-redo "org-agenda" (&optional all))
(defvar org-modern--checkbox-cache)
(defvar romacs-org-table-mode)
(defvar romacs-org-chrome-mode)
(defvar romacs-org-chrome-headings)
(defvar romacs-org-chrome-blocks)
(defvar romacs-org-chrome-motion)
(defvar romacs-org-chrome-study-polish)
(require 'romacs-ui-faces)
(require 'face-remap)

(defcustom romacs-org-modern-tables t
  "When non-nil, render Org tables with responsive Romacs UI surfaces."
  :type 'boolean
  :group 'org-modern)

(defcustom romacs-org-modern-headings t
  "When non-nil, render Org headings with GPU geometric nodes and trailing rules."
  :type 'boolean
  :group 'org-modern)

(defcustom romacs-org-modern-blocks t
  "When non-nil, style Org quote, callout, and source blocks with GPU rails."
  :type 'boolean
  :group 'org-modern)

(defcustom romacs-org-modern-motion t
  "When non-nil, enable subtle GPU motion in styled Org buffers.
Includes the active-section beacon and unfold/completion flashes."
  :type 'boolean
  :group 'org-modern)

(defcustom romacs-org-modern-study-polish t
  "When non-nil, enable study polish in styled Org buffers.
Dims emphasis markers and checked items, and prettifies prose arrows."
  :type 'boolean
  :group 'org-modern)

(defvar-local romacs-org-modern--remaps nil
  "The remaps that lead this buffer's level 1 and 2 headings
\=(`romacs-org-modern-level-1' / `-2'), while the mode styles it.")

(defvar-local romacs-org-modern--title-base nil
  "The user's own `org-document-title' base remap that `romacs-org-modern-title'
replaced in this buffer, given back when the mode lets the buffer go.")

(defvar-local romacs-org-modern--owned nil
  "Non-nil when `romacs-org-modern-mode' started this buffer's org-modern styling.")

(defvar-local romacs-org-modern--set-options nil
  "List of buffer-local option symbols set by `romacs-org-modern--options'.")

;;;; The kit's faces

(defun romacs-org-modern--faces ()
  "Align org-modern's rules, tags, timestamps, and block labels with the kit."
  (face-spec-set 'org-modern-horizontal-rule '((t :inherit romacs-ui-rule :extend t)) 'face-defface-spec)
  (face-spec-set 'org-modern-tag '((t :inherit romacs-ui-pill-muted :height 1.12 :weight normal)) 'face-defface-spec)
  (face-spec-set 'org-modern-date-active '((t :inherit romacs-ui-pill-info :height 0.94 :weight normal)) 'face-defface-spec)
  (face-spec-set 'org-modern-time-active '((t :inherit romacs-ui-pill-accent :height 0.94 :weight normal)) 'face-defface-spec)
  (face-spec-set 'org-modern-date-inactive '((t :inherit romacs-ui-pill-muted :height 0.94 :weight normal)) 'face-defface-spec)
  (face-spec-set 'org-modern-time-inactive '((t :inherit romacs-ui-pill-muted :height 0.94 :weight normal)) 'face-defface-spec)
  (face-spec-set 'org-modern-block-name '((t :inherit romacs-ui-kv-label :height 1.0 :weight normal)) 'face-defface-spec)
  (face-spec-set 'org-document-info-keyword '((t :inherit romacs-ui-kv-label :weight normal)) 'face-defface-spec)
  (romacs-org-modern--lead))

(defface romacs-org-modern-title '((t :weight bold))
  "A styled buffer's title in place of its theme's `org-document-title':
that face's colour and weight (`romacs-org-modern--title-face'), at body
height like `#+author:' and `#+date:'.")

(defun romacs-org-modern--title-face (&rest _)
  "Give `romacs-org-modern-title' the theme title's colour and weight, no height.
A relative remap cannot drop the theme's height, so the face copies the rest."
  (when (facep 'org-document-title)
    (let ((weight (face-attribute 'org-document-title :weight nil t)))
      (romacs-faces-derive 'romacs-org-modern-title
                          (list :foreground (face-foreground 'org-document-title nil t)
                                :weight (if (eq weight 'unspecified) 'bold weight))))))

(add-hook 'romacs-chrome-faces-functions #'romacs-org-modern--title-face)

(defface romacs-org-modern-level-1 '((t))
  "What a styled buffer's level 1 headings take over their theme's face:
nothing, or the kit's accent where the theme draws level 1 in plain text
or near error red (`romacs-org-modern--lead').")

(defface romacs-org-modern-level-2 '((t))
  "What a styled buffer's level 2 headings take over their theme's face:
nothing, or a calm non-error secondary accent (`romacs-ui-info') when
the theme draws level 2 near error red (`romacs-org-modern--lead').")

(defun romacs-org-modern--near-error-p (colour err)
  "Return non-nil when COLOUR lies within 35 degrees of ERR in Oklch."
  (let ((h1 (and colour (romacs-ui-faces--hue colour)))
        (he (and err (romacs-ui-faces--hue err))))
    (and h1 he (not (romacs-ui-faces--apart-p h1 (list he) 35)))))

(defun romacs-org-modern--lead (&rest _)
  "Harmonize `romacs-org-modern-level-1' and `romacs-org-modern-level-2'
off plain-text or error-red theme slots so headings stay calm and cohesive."
  (when (facep 'org-level-2)
    (let* ((hex (lambda (face) (romacs-color-hex (face-foreground face nil t))))
           (text (funcall hex 'default))
           (l1 (funcall hex 'org-level-1))
           (l2 (funcall hex 'org-level-2))
           (err (funcall hex 'error))
           (spec1 (if (and text
                           (or (and (equal l1 text) (not (equal l2 text)))
                               (romacs-org-modern--near-error-p l1 err)))
                      '((t :inherit romacs-ui-accent :weight bold))
                    '((t))))
           (spec2 (if (and l2 err (romacs-org-modern--near-error-p l2 err))
                      '((t :inherit romacs-ui-info :weight semibold))
                    '((t :weight semibold)))))
      (unless (equal spec1 (get 'romacs-org-modern-level-1 'face-defface-spec))
        (face-spec-set 'romacs-org-modern-level-1 spec1 'face-defface-spec))
      (unless (equal spec2 (get 'romacs-org-modern-level-2 'face-defface-spec))
        (face-spec-set 'romacs-org-modern-level-2 spec2 'face-defface-spec)))))

(add-hook 'romacs-chrome-faces-functions #'romacs-org-modern--lead)
(with-eval-after-load 'org-modern (romacs-org-modern--faces))

(defface romacs-org-modern-checkbox '((t :inherit romacs-ui-section-heading :weight normal))
  "An open or partly checked box: the text's own colour, not its heading's.")

(defface romacs-org-modern-checkbox-done '((t :inherit romacs-ui-success))
  "A checked box, in the kit's success colour.")

;;;; Org buffers

(defun romacs-org-modern--title (on)
  "Base this buffer's `org-document-title' on `romacs-org-modern-title' when ON,
saving a base of the user's own; else give that base back, if ours is on."
  (let ((base (car (last (assq 'org-document-title face-remapping-alist)))))
    (cond (on
           (unless (eq base 'romacs-org-modern-title)
             (setq romacs-org-modern--title-base
                   (unless (memq base '(nil org-document-title)) base)))
           (romacs-org-modern--title-face)
           (face-remap-set-base 'org-document-title 'romacs-org-modern-title))
          ((eq base 'romacs-org-modern-title)
           (if romacs-org-modern--title-base
               (face-remap-set-base 'org-document-title romacs-org-modern--title-base)
             (face-remap-reset-base 'org-document-title))
           (setq romacs-org-modern--title-base nil)))))

(defun romacs-org-modern--standard-p (option)
  "Return non-nil when OPTION still holds its standard default value."
  (and (boundp option)
       (get option 'standard-value)
       (equal (default-value option)
              (eval (car (get option 'standard-value)) t))))

(defun romacs-org-modern--use-chrome-headings-p ()
  "Whether Romacs's GPU heading chrome should own this buffer's headings."
  (and romacs-org-modern-headings
       (romacs-org-modern--standard-p 'org-modern-star)
       (romacs-org-modern--standard-p 'org-modern-fold-stars)))

(defun romacs-org-modern--option-values ()
  "Compute the buffer-local (OPTION . VALUE) pairs for this styled Org buffer."
  (let ((opts (list (cons 'org-modern-list
                          (list (cons ?+ (propertize "–" 'face 'romacs-ui-rule-label))
                                (cons ?- (propertize "–" 'face 'romacs-ui-rule-label))
                                (cons ?* (propertize "·" 'face 'romacs-ui-rule-label)))))))
    (when romacs-org-modern-tables
      (push (cons 'org-modern-table nil) opts))
    (when (romacs-org-modern--use-chrome-headings-p)
      (push (cons 'org-modern-star nil) opts)
      (push (cons 'org-modern-hide-stars nil) opts))
    (when romacs-org-modern-blocks
      (push (cons 'org-modern-block-fringe nil) opts))
    (nreverse opts)))

(defun romacs-org-modern--options (on)
  "Give this buffer Romacs's Org styling options, body-height title, and
heading leads when ON, else restore every option and remap it touched."
  (mapc #'face-remap-remove-relative romacs-org-modern--remaps)
  (setq romacs-org-modern--remaps nil)
  (romacs-org-modern--title nil)
  (if (not on)
      (progn
        (mapc #'kill-local-variable romacs-org-modern--set-options)
        (setq romacs-org-modern--set-options nil))
    (require 'org-modern)
    (romacs-org-modern--title t)
    (setq romacs-org-modern--remaps
          (list (face-remap-add-relative 'org-level-1 'romacs-org-modern-level-1)
                (face-remap-add-relative 'org-level-2 'romacs-org-modern-level-2)))
    (setq romacs-org-modern--set-options nil)
    (pcase-dolist (`(,option . ,value) (romacs-org-modern--option-values))
      (when (romacs-org-modern--standard-p option)
        (set (make-local-variable option) value)
        (push option romacs-org-modern--set-options)))))

(defun romacs-org-modern--checkbox-faces ()
  "Colour this buffer's styled boxes: checked in `romacs-org-modern-checkbox-done',
others in `romacs-org-modern-checkbox', over their own faces."
  (setq-local org-modern--checkbox-cache
              (mapcar (pcase-lambda (`(,char . ,box))
                        (let ((box (copy-sequence box)))
                          (add-face-text-property 0 (length box) (if (eq char ?X) 'romacs-org-modern-checkbox-done
                                                                   'romacs-org-modern-checkbox)
                                                  nil box)
                          (cons char box)))
                      org-modern--checkbox-cache)))

(defun romacs-org-modern--submodes (on)
  "Enable or disable Romacs's Org table and chrome submodes for this buffer."
  (if on
      (progn
        (when (and romacs-org-modern-tables (romacs-org-modern--standard-p 'org-modern-table))
          (romacs-org-table-mode 1))
        (when (or romacs-org-modern-headings romacs-org-modern-blocks
                  romacs-org-modern-motion romacs-org-modern-study-polish)
          (setq-local romacs-org-chrome-headings (romacs-org-modern--use-chrome-headings-p)
                      romacs-org-chrome-blocks (and romacs-org-modern-blocks
                                                    (romacs-org-modern--standard-p 'org-modern-block-fringe))
                      romacs-org-chrome-motion romacs-org-modern-motion
                      romacs-org-chrome-study-polish romacs-org-modern-study-polish)
          (romacs-org-chrome-mode 1)))
    (when (bound-and-true-p romacs-org-table-mode) (romacs-org-table-mode -1))
    (when (bound-and-true-p romacs-org-chrome-mode) (romacs-org-chrome-mode -1))
    (kill-local-variable 'romacs-org-chrome-headings)
    (kill-local-variable 'romacs-org-chrome-blocks)
    (kill-local-variable 'romacs-org-chrome-motion)
    (kill-local-variable 'romacs-org-chrome-study-polish)))

(defun romacs-org-modern--maybe-enable ()
  "Turn `org-modern-mode' and Romacs Org chrome on in this Org buffer, as owned."
  (unless (bound-and-true-p org-modern-mode)
    (romacs-org-modern--options t)
    (org-modern-mode 1)
    (romacs-org-modern--checkbox-faces)
    (romacs-org-modern--submodes t)
    (setq romacs-org-modern--owned t)))

(defun romacs-org-modern--disown ()
  "Give up this buffer once `org-modern-mode' is off in it.
Turned on again, by hand, it is the user's."
  (unless org-modern-mode
    (when romacs-org-modern--owned
      (romacs-org-modern--submodes nil)
      (romacs-org-modern--options nil))
    (setq romacs-org-modern--owned nil)))

;;;; Agendas

(defun romacs-org-modern--maybe-enable-agenda ()
  "Style this agenda, as owned, unless someone else's org-modern styling is on.
An owned agenda is styled again: `org-agenda-finalize' runs this for a
line Org rebuilt as well as for the whole agenda.  The styling stays off
the agenda's undo list, which `org-agenda-undo' walks."
  (when (or romacs-org-modern--owned
            (not (memq #'org-modern--pre-redisplay pre-redisplay-functions)))
    (with-silent-modifications (org-modern-agenda))
    (setq romacs-org-modern--owned t)))

(defun romacs-org-modern--release-agenda ()
  "Give up this owned agenda: rebuild it plain, unless that would lose state.
An agenda with remote undo pending, or showing its Columns view, keeps its
styling, its undo and its columns until its next rebuild, which comes up
plain: a rebuild empties the undo, and closes the columns unless the user
asked for it.  One that cannot be rebuilt (its files gone, say) only warns."
  (setq romacs-org-modern--owned nil)
  (unless (or org-agenda-undo-list org-agenda-pending-undo-list
              org-agenda-columns-active)
    (remove-hook 'pre-redisplay-functions #'org-modern--pre-redisplay t)
    (with-demoted-errors "romacs-org-modern: agenda not rebuilt: %S"
      (org-agenda-redo t))))

;;;; The mode

(defun romacs-org-modern--buffers (mode)
  "The live buffers whose major mode derives from MODE."
  (seq-filter (lambda (buffer)
                (provided-mode-derived-p (buffer-local-value 'major-mode buffer) mode))
              (buffer-list)))

(defun romacs-org-modern--sync (on)
  "Style the open Org buffers and agendas when ON; else unstyle the owned ones."
  (dolist (buffer (romacs-org-modern--buffers 'org-mode))
    (with-current-buffer buffer
      (cond (on (romacs-org-modern--maybe-enable))
            (romacs-org-modern--owned
             (setq romacs-org-modern--owned nil)
             (romacs-org-modern--submodes nil)
             (romacs-org-modern--options nil)
             (org-modern-mode -1)))))
  (dolist (buffer (romacs-org-modern--buffers 'org-agenda-mode))
    (with-current-buffer buffer
      (cond ((and on (not romacs-org-modern--owned)) (romacs-org-modern--maybe-enable-agenda))
            ((and (not on) romacs-org-modern--owned) (romacs-org-modern--release-agenda))))))

;;;###autoload
(define-minor-mode romacs-org-modern-mode
  "Toggle `org-modern-mode' and Romacs Org chrome in every Org buffer and agenda.
On, `romacs-org-modern--maybe-enable' is on `org-mode-hook' and
`romacs-org-modern--maybe-enable-agenda' on `org-agenda-finalize-hook',
both after the user's own entries, and the Org buffers and agendas already
open are styled.  Off, both leave their hooks, and the buffers this mode
styled are unstyled; a user's own org-modern styling stays.  An agenda is
unstyled by rebuilding it, unless it has remote undo pending
(`org-agenda-undo') or shows its Columns view (`org-agenda-columns'): a
rebuild would lose those, so it stays styled until its next rebuild
\(\\<org-agenda-mode-map>\\[org-agenda-redo]), which comes up plain.
Neither Org nor org-modern loads until an Org buffer opens."
  :global t
  :group 'org-modern
  (if romacs-org-modern-mode
      (progn (add-hook 'org-mode-hook #'romacs-org-modern--maybe-enable 90)
             (add-hook 'org-modern-mode-hook #'romacs-org-modern--disown)
             (add-hook 'org-agenda-finalize-hook #'romacs-org-modern--maybe-enable-agenda 90))
    (remove-hook 'org-mode-hook #'romacs-org-modern--maybe-enable)
    (remove-hook 'org-modern-mode-hook #'romacs-org-modern--disown)
    (remove-hook 'org-agenda-finalize-hook #'romacs-org-modern--maybe-enable-agenda))
  (romacs-org-modern--sync romacs-org-modern-mode))

(provide 'romacs-org-modern)
;;; romacs-org-modern.el ends here

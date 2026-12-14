;;; romacs-macos-ime.el --- emacs-plus's macOS input-source functions  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;; Implementation of Input Method Extension for macOS, after emacs-plus's
;; ns-win.el and ns-inline-patch (macim.m):
;; written by Taiichi Hashimoto <taiichi2@mac.com>,
;; enhanced by Takaaki Ishikawa <takaxp@ieee.org>.

;;; Commentary:
;; emacs-plus, with takaxp's inline input-method patch, gives Lisp
;; functions that read and select macOS's keyboard input source, which
;; many Mac users' init files call: `mac-ime-deactivate' as the minibuffer
;; opens, `mac-ime-activate-sticky' as it closes, and so on.  GNU's NS
;; port has none of them.
;;
;; Romacs gives the same functions on macOS.  The patch's C primitives
;; (`mac-get-current-input-source', `mac-toggle-input-source', ...) are
;; Lisp here, each a request to the display (`romacs--input-source'),
;; which reads and selects the source through HIToolbox on the main
;; thread.  The display tells the selected source as it changes, so
;; reading it waits for nothing.  Which source to select is decided here,
;; as the patch decides it: `mac-default-input-source' to activate and
;; `mac-default-input-ascii' to deactivate, else macOS's last
;; ASCII-capable keyboard, or the preferred language's source when that
;; language is Japanese.
;;
;; Romacs's display draws the input method's preedit itself, not through
;; Lisp, so what the patch does to preedit has no effect here:
;; `mac-ime-hide-cursor', `mac-ime-before-put-text-hook',
;; `mac-ime-after-put-text-hook', `mac-ime-panel-offset-x' and
;; `mac-ime-panel-offset-y' are defined for init files that set them, and
;; `mac-use-input-method-on-system' too.  The display sends no
;; `mac-change-input-method' event when the source changes, so
;; `mac-input-method-mode' updates the mode line's title only as the
;; buffer list or the focus changes, as the patch also does.
;;
;; Without a display that answers, in batch among others, every request
;; answers nil: the functions select nothing and signal nothing.

;;; Code:

(defgroup mac-ime nil
  "macOS's keyboard input sources, as emacs-plus's inline patch gives them."
  :group 'environment
  :prefix "mac-ime-")

(defvar mac-default-input-source nil
  "The input source `mac-ime-activate' selects, by its ID.
Nil selects the source of the user's preferred language when that is
Japanese, and nothing otherwise.")

(defvar mac-default-input-ascii nil
  "The input source `mac-ime-deactivate' selects, by its ID.
Nil selects macOS's last ASCII-capable keyboard layout.")

(defvar mac-use-input-method-on-system t
  "Whether keys go through macOS's input method.
Romacs's display always passes keys through it, so this has no effect.")

(defcustom mac-ime-startup-state nil
  "The input source state `mac-input-method-mode' starts in.
`activate' or `deactivate'; nil keeps macOS's."
  :type '(choice (const :tag "IME activated" activate)
                 (const :tag "IME deactivated" deactivate)
                 (const :tag "IME inherited from macOS" nil))
  :group 'mac-ime)

(defcustom mac-ime-hide-cursor t
  "Whether the cursor hides while text is composed.
Romacs's display draws the preedit itself, so this has no effect."
  :type 'boolean
  :group 'mac-ime)

(defvar mac-ime-panel-offset-x 0
  "The candidate panel's horizontal offset.
Romacs's display places the panel itself, so this has no effect.")

(defvar mac-ime-panel-offset-y 2
  "The candidate panel's vertical offset.
Romacs's display places the panel itself, so this has no effect.")

(defvar mac-ime-before-put-text-hook nil
  "Hook run before preedit text is shown.
Romacs's display draws the preedit itself and never runs it.")

(defvar mac-ime-after-put-text-hook nil
  "Hook run after preedit text is removed.
Romacs's display draws the preedit itself and never runs it.")

;;;; The patch's primitives

(defun mac-get-current-input-source ()
  "Return the selected keyboard input source's ID, or nil without a display.
The display tells the source as it changes; this reads what it told."
  (romacs--input-source 'current))

(defun mac-input-source-is-ascii-capable ()
  "Return t when the selected keyboard input source types ASCII.
The display tells the source as it changes; this reads what it told."
  (romacs--input-source 'ascii-capable-p))

(defun mac-get-input-source-list ()
  "Return the enabled input sources' IDs, in macOS's order."
  (romacs--input-source 'list))

(defun mac-get-locale-input-source ()
  "Return the ID of the input source of the user's preferred language."
  (let ((language (romacs--input-source 'language)))
    (and language (romacs--input-source 'for-language language))))

(defun romacs-macos-ime--target (arg default)
  "The input source request that `mac-toggle-input-source' ARG makes.
DEFAULT is the variable's value for ARG.  Return (select ID) for a
string, else (select-ascii-capable) for a nil ARG, and for a non-nil
one (select-language \"ja\"): the preferred language's source, when
that language is Japanese."
  (cond ((stringp default) (list 'select default))
        ((null arg) (list 'select-ascii-capable))
        (t (list 'select-language "ja"))))

(defun mac-toggle-input-source (arg)
  "Select an input method's source when ARG is non-nil, ASCII's otherwise.
Select `mac-default-input-source' or `mac-default-input-ascii', by its
ID; when that is not a string, select macOS's last ASCII-capable
keyboard for a nil ARG, or for a non-nil one the source of the user's
preferred language if that is Japanese.  Each is one request to the
display.  Return ARG."
  (let ((target (romacs-macos-ime--target
                 arg (if arg mac-default-input-source mac-default-input-ascii))))
    (romacs--input-source (car target) (cadr target)))
  arg)

;;;; The input method on macOS (ns-win.el)

(defun romacs-macos-ime--ascii-id-p (input-source)
  "Non-nil when INPUT-SOURCE, an ID, is an ASCII layout.
That is a Roman, US or ABC source, or `mac-default-input-ascii'."
  (or (string-match-p "\\.\\(Roman\\|US\\|ABC\\)\\'" input-source)
      (equal mac-default-input-ascii input-source)))

(defun mac-ime-active-p ()
  "Non-nil when the selected input source is no ASCII layout.
Nil when it is a Roman, US or ABC source, `mac-default-input-ascii', or
unknown, as without a display."
  (let ((input-source (mac-get-current-input-source)))
    (and input-source (not (romacs-macos-ime--ascii-id-p input-source)))))

(defun mac-toggle-input-method (&optional arg)
  "Turn macOS's input method on when ARG is non-nil, off otherwise.
On, make `input-method-function' local and nil, and make this function
deactivate it; off, kill the local `input-method-function'.  Then
select the source by `mac-toggle-input-source'."
  (if arg
      (progn
        (make-local-variable 'input-method-function)
        (setq deactivate-current-input-method-function #'mac-toggle-input-method)
        (setq input-method-function nil)
        (setq describe-current-input-method-function nil)
        (mac-toggle-input-source t))
    (kill-local-variable 'input-method-function)
    (setq describe-current-input-method-function nil)
    (mac-toggle-input-source nil)))

(defun mac-ime-activate ()
  "Select the input method's source and run `input-method-activate-hook'."
  (interactive)
  (mac-toggle-input-method t)
  (run-hooks 'input-method-activate-hook))

(defun mac-ime-deactivate ()
  "Select the ASCII source and run `input-method-deactivate-hook'."
  (interactive)
  (mac-toggle-input-method nil)
  (run-hooks 'input-method-deactivate-hook))

(defun mac-ime-toggle ()
  "Run `mac-ime-deactivate' when `mac-ime-active-p', else `mac-ime-activate'."
  (interactive)
  (if (mac-ime-active-p) (mac-ime-deactivate) (mac-ime-activate)))

(defvar mac-ime--before-action nil
  "Whether the input method was active when `mac-ime-deactivate-sticky' ran.")

(defun mac-ime-activate-sticky ()
  "Run `mac-ime-activate' if `mac-ime-deactivate-sticky' found it active."
  (when mac-ime--before-action
    (mac-ime-activate)))

(defun mac-ime-deactivate-sticky ()
  "Record whether the input method is active, and deactivate it if it is.
`mac-ime-activate-sticky' then activates it again."
  (when (setq mac-ime--before-action (mac-ime-active-p))
    (mac-ime-deactivate)))

(defun mac-input-source-registerd-p (&optional input-source)
  "Return t when INPUT-SOURCE is an enabled input source's ID.
INPUT-SOURCE nil checks `mac-default-input-source'."
  (let ((id (or input-source mac-default-input-source)))
    (and (member id (mac-get-input-source-list)) t)))

(defun mac-change-language-to-us ()
  "Turn macOS's input method off, selecting the ASCII source."
  (interactive)
  (mac-toggle-input-method nil))

(defun mac-ime-input-source-list ()
  "Show the enabled input sources' IDs, one message each."
  (interactive)
  (message "----------------")
  (dolist (input-source (mac-get-input-source-list))
    (message "%s" input-source))
  (message "----------------")
  (message "see *Messages* buffer"))

;;;; Each input source's title, cursor type and cursor colour

(defun romacs-macos-ime--parameters (titles)
  "`mac-input-method-parameters' entries for TITLES, (ID . TITLE) each.
Each has its title and no cursor type or colour."
  (mapcar (lambda (entry)
            (list (car entry) (cons 'title (cdr entry)) (list 'cursor-color) (list 'cursor-type)))
          titles))

(defun romacs-macos-ime--atok-titles ()
  "The titles of ATOK 21 to 25's sources, as (ID . TITLE) each."
  (mapcan (lambda (version)
            (let ((prefix (format "com.justsystems.inputmethod.atok%d." version)))
              (mapcar (lambda (entry) (cons (concat prefix (car entry)) (cdr entry)))
                      '(("Roman" . "A") ("Japanese" . "あ") ("Japanese.Katakana" . "ア")
                        ("Japanese.FullWidthRoman" . "英") ("Japanese.HalfWidthEiji" . "半英")))))
          (number-sequence 21 25)))

(defvar mac-input-method-parameters
  (romacs-macos-ime--parameters
   (append
    '(("com.apple.inputmethod.Kotoeri.Roman" . "A")
      ("com.apple.inputmethod.Kotoeri.Japanese" . "あ")
      ("com.apple.inputmethod.Kotoeri.Japanese.Katakana" . "ア")
      ("com.apple.inputmethod.Kotoeri.Japanese.FullWidthRoman" . "Ａ")
      ("com.apple.inputmethod.Kotoeri.Japanese.HalfWidthKana" . "ｱ")
      ("com.apple.inputmethod.Kotoeri.RomajiTyping.Roman" . "A")
      ("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese" . "あ")
      ("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.Katakana" . "ア")
      ("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.FullWidthRoman" . "Ａ")
      ("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.HalfWidthKana" . "ｱ")
      ("com.apple.inputmethod.Kotoeri.KanaTyping.Roman" . "A")
      ("com.apple.inputmethod.Kotoeri.KanaTyping.Japanese" . "あ")
      ("com.apple.inputmethod.Kotoeri.KanaTyping.Japanese.Katakana" . "ア")
      ("com.apple.inputmethod.Kotoeri.KanaTyping.Japanese.FullWidthRoman" . "Ａ")
      ("com.apple.inputmethod.Kotoeri.KanaTyping.Japanese.HalfWidthKana" . "ｱ")
      ("com.apple.inputmethod.kotoeri.Ainu" . "アイヌ")
      ("com.apple.inputmethod.Korean.2SetKorean" . "가2")
      ("com.apple.inputmethod.Korean.3SetKorean" . "가3")
      ("com.apple.inputmethod.Korean.390Sebulshik" . "가5")
      ("com.apple.inputmethod.Korean.GongjinCheongRomaja" . "가G")
      ("com.apple.inputmethod.Korean.HNCRomaja" . "가H")
      ("com.apple.inputmethod.Tamil.AnjalIM" . "Anjal")
      ("com.apple.inputmethod.Tamil.Tamil99" . "Tamil")
      ("com.apple.inputmethod.VietnameseIM.VietnameseSimpleTelex" . "ST")
      ("com.apple.inputmethod.VietnameseIM.VietnameseTelex" . "TX")
      ("com.apple.inputmethod.VietnameseIM.VietnameseVNI" . "VN")
      ("com.apple.inputmethod.VietnameseIM.VietnameseVIQR" . "VQ")
      ("com.apple.inputmethod.SCIM.ITABC" . "拼")
      ("com.apple.inputmethod.SCIM.WBX" . "型")
      ("com.apple.inputmethod.SCIM.WBH" . "画")
      ("com.apple.inputmethod.TCIM.Zhuyin" . "注")
      ("com.apple.inputmethod.TCIM.Pinyin" . "拼")
      ("com.apple.inputmethod.TCIM.Cangjie" . "倉")
      ("com.apple.inputmethod.TCIM.Jianyi" . "速")
      ("com.apple.inputmethod.TCIM.Dayi" . "易")
      ("com.apple.inputmethod.TCIM.Hanin" . "漢")
      ("com.google.inputmethod.Japanese.Roman" . "G")
      ("com.google.inputmethod.Japanese.base" . "ぐ")
      ("com.google.inputmethod.Japanese.Katakana" . "グ")
      ("com.google.inputmethod.Japanese.FullWidthRoman" . "Ｇ")
      ("com.google.inputmethod.Japanese.HalfWidthKana" . "ｸﾞ")
      ("jp.monokakido.inputmethod.Kawasemi.Roman" . "K")
      ("jp.monokakido.inputmethod.Kawasemi.Japanese" . "か")
      ("jp.monokakido.inputmethod.Kawasemi.Japanese.Katakana" . "カ")
      ("jp.monokakido.inputmethod.Kawasemi.Japanese.FullWidthRoman" . "Ｋ")
      ("jp.monokakido.inputmethod.Kawasemi.Japanese.HalfWidthKana" . "ｶ")
      ("jp.monokakido.inputmethod.Kawasemi.Japanese.HalfWidthRoman" . "_K")
      ("jp.monokakido.inputmethod.Kawasemi.Japanese.Code" . "C"))
    (romacs-macos-ime--atok-titles)))
  "Each input source's parameters, by its ID.
An entry is (ID (title . TITLE) (cursor-color . COLOR) (cursor-type
. TYPE)), each value nil for none.")

(defun mac-get-input-method-parameter (is key)
  "Return the (KEY . VALUE) parameter of input source IS, by its ID."
  (assq key (cdr (assoc is mac-input-method-parameters))))

(defun mac-get-input-method-title (&optional input-source)
  "Return INPUT-SOURCE's title, or `current-input-method-title' for nil."
  (if input-source
      (cdr (mac-get-input-method-parameter input-source 'title))
    current-input-method-title))

(defun mac-get-cursor-type (&optional input-source)
  "Return INPUT-SOURCE's cursor type, or the selected frame's for nil.
An input source with none has `default-frame-alist''s, or `cursor-type'."
  (if input-source
      (or (cdr (mac-get-input-method-parameter input-source 'cursor-type))
          (cdr (assq 'cursor-type default-frame-alist))
          cursor-type)
    (cdr (assq 'cursor-type (frame-parameters (selected-frame))))))

(defun mac-get-cursor-color (&optional input-source)
  "Return INPUT-SOURCE's cursor colour, or the selected frame's for nil.
An input source with none has `default-frame-alist''s."
  (if input-source
      (or (cdr (mac-get-input-method-parameter input-source 'cursor-color))
          (cdr (assq 'cursor-color default-frame-alist)))
    (cdr (assq 'cursor-color (frame-parameters (selected-frame))))))

(defun mac-set-input-method-parameter (is key value)
  "Set input source IS's parameter KEY to VALUE, adding what is missing."
  (let* ((is-param (assoc is mac-input-method-parameters))
         (param (assq key is-param)))
    (cond (param (setcdr param value))
          (is-param (setcdr is-param (cons (cons key value) (cdr is-param))))
          (t (push (list is (cons key value)) mac-input-method-parameters)))))

(defun mac-input-method-update (is)
  "Show input source IS: its title, cursor type and cursor colour.
Each that IS has and differs from the selected frame's is set."
  (let ((title (mac-get-input-method-title is))
        (type (mac-get-cursor-type is))
        (color (mac-get-cursor-color is)))
    (if (and title (not (equal title (mac-get-input-method-title))))
        (setq current-input-method-title title))
    (if (and type (not (equal type (mac-get-cursor-type))))
        (setq cursor-type type))
    (if (and color (not (equal color (mac-get-cursor-color))))
        (set-cursor-color color))
    (force-mode-line-update)
    (if isearch-mode (isearch-update))))

;;;; The input method "macOS" and its mode

(defun mac-handle-input-method-change ()
  "Follow macOS's input source while `default-input-method' is \"macOS\".
Turn the input method \"macOS\" on when the source types no ASCII and
off when it does, then show the source (`mac-input-method-update')."
  (interactive)
  (when (member default-input-method '("MacOSX" "macOS"))
    (let ((input-source (mac-get-current-input-source))
          (ascii-capable (mac-input-source-is-ascii-capable)))
      (when input-source
        (cond ((and (not current-input-method) (not ascii-capable))
               (set-input-method "macOS"))
              ((and (equal current-input-method "macOS") ascii-capable)
               (toggle-input-method nil)))
        (mac-input-method-update input-source)))))

(defun mac-ime-update-title ()
  "Run `mac-handle-input-method-change' unless isearch is active."
  (unless isearch-mode
    (mac-handle-input-method-change)))

(defun mac-translate-from-yen-to-backslash ()
  "Make a JIS keyboard's yen key type a backslash, with its modifiers."
  (interactive)
  (dolist (key '(165 2213 3420 67109029 67111077 8388773 134219941 75497596 201328805))
    (define-key global-map (vector key) nil))
  (dolist (pair '((165 . ?\\) (2213 . ?\\) (3420 . ?\\)
                  (67109029 . ?\C-\\) (67111077 . ?\C-\\)
                  (8388773 . ?\M-\\) (134219941 . ?\M-\\)
                  (75497596 . ?\C-\M-\\) (201328805 . ?\C-\M-\\)))
    (define-key function-key-map (vector (car pair)) (vector (cdr pair)))))

(register-input-method "macOS" "macOS" #'mac-toggle-input-method
                       "Mac" "Input Method on macOS System")

(defun romacs-macos-ime--mode-hooks (on)
  "Add the mode's hooks when ON, remove them otherwise."
  (if on
      (progn
        (add-hook 'minibuffer-setup-hook #'mac-ime-deactivate-sticky)
        (add-hook 'minibuffer-exit-hook #'mac-ime-activate-sticky)
        (add-hook 'buffer-list-update-hook #'mac-ime-update-title)
        (add-function :after after-focus-change-function #'mac-ime-update-title))
    (remove-hook 'minibuffer-setup-hook #'mac-ime-deactivate-sticky)
    (remove-hook 'minibuffer-exit-hook #'mac-ime-activate-sticky)
    (remove-hook 'buffer-list-update-hook #'mac-ime-update-title)
    (remove-function after-focus-change-function #'mac-ime-update-title)))

(define-minor-mode mac-input-method-mode
  "Use macOS's input methods as the input method \"macOS\".
On, make it `default-input-method', make the yen key type a backslash,
start in `mac-ime-startup-state', deactivate the input method in the
minibuffer and activate it again after, and follow the source as the
buffer list or the focus changes."
  :global t
  :group 'mac-ime
  (romacs-macos-ime--mode-hooks mac-input-method-mode)
  (if (not mac-input-method-mode)
      (setq default-input-method nil)
    (setq default-input-method "macOS")
    (mac-translate-from-yen-to-backslash)
    (pcase mac-ime-startup-state
      ('activate (mac-ime-activate))
      ('deactivate (mac-ime-deactivate)))
    (mac-handle-input-method-change)
    (when (and (not mac-default-input-source)
               (string-match-p "\\.ABC\\'" (or (mac-get-locale-input-source) "")))
      (warn "Variable `mac-default-input-source' should be configured, otherwise IME cannot switch input source"))))

(provide 'romacs-macos-ime)
;;; romacs-macos-ime.el ends here

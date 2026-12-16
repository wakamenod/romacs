;;; native-frames.el --- Two top-level native frames fixture -*- lexical-binding: t; -*-

;; Scenario `own' (default): the second frame shows its own buffer and is
;; deleted.  Scenario `shared': both frames show `*nf-one*', then the
;; original frame is deleted (F7) and the second frame keeps editing.
;; Scenario `close' makes the second frame with F6, which prompts in it
;; before the command loop has seen it; the display server then closes it.
;; Scenario `eval' runs M-: on a pooled worker in the first frame, makes
;; the second frame while it computes, hides the first from the second
;; (F7), and records where the result shows.  Scenario `progress' parks
;; a command of the first frame (F7) in `call-process' on a child held by
;; a file gate while the second frame prompts (F6) in place.

(setq inhibit-startup-screen t
      initial-scratch-message nil
      auto-save-default nil
      make-backup-files nil)
(when (fboundp 'blink-cursor-mode)
  (blink-cursor-mode -1))

(defvar nf-dir (or (getenv "ROMACS_NATIVE_FRAMES_DIR") default-directory)
  "Directory where this fixture writes atomic marker files.")
(defvar nf-expected-class (getenv "ROMACS_NATIVE_FRAMES_CLASS")
  "Expected `pgtk-backend-display-class' for the isolated display.")
(defvar nf-expected-display (getenv "ROMACS_NATIVE_FRAMES_DISPLAY")
  "Expected `terminal-name' for the isolated display.")
(defvar nf-scenario (or (getenv "ROMACS_NATIVE_FRAMES_SCENARIO") "own")
  "Which scenario runs: \"own\" or \"shared\".")

(defvar nf-buf-1 nil "Buffer displayed in the initial top-level frame.")
(defvar nf-buf-2 nil "Buffer displayed in the second top-level frame.")
(defvar nf-frame-1 nil "Initial top-level frame.")
(defvar nf-frame-2 nil "Second top-level frame created by `make-frame'.")
(defvar nf-frame-1-id nil "Display `frame-id' of `nf-frame-1'.")
(defvar nf-frame-2-id nil "Display `frame-id' of `nf-frame-2'.")
(defvar nf-frame-1-before-written nil "Non-nil once frame 1's pre-split edit is recorded.")
(defvar nf-frame-1-after-written nil "Non-nil once frame 1's post-delete edit is recorded.")
(defvar nf-frame-2-edited-written nil "Non-nil once frame 2's edit is recorded.")
(defvar nf-frame-2-focused-written nil "Non-nil once frame 2 focus is recorded.")
(defvar nf-frame-2-deleted nil "Non-nil once `nf-frame-2' has been deleted.")
(defvar nf-frame-1-refocused-written nil "Non-nil once focus returns to frame 1.")
(defvar nf-frame-1-deleted nil "Non-nil once `nf-frame-1' has been deleted.")
(defvar nf-a-started nil "Non-nil once the parked command has started.")
(defvar nf-a-done nil "Non-nil once the parked command has finished.")
(defvar nf-frame-2-refocused-written nil "Non-nil once focus returns to frame 2.")
(defvar nf-error-count 0 "Number of command or setup errors observed.")
(defvar nf-orig-command-error command-error-function
  "Original `command-error-function' preserved for delegation.")
(defvar nf-orig-focus-change after-focus-change-function
  "Original `after-focus-change-function' preserved for delegation.")

(defun nf-write-whole (name content)
  "Atomically write CONTENT to NAME inside `nf-dir'."
  (let* ((target (expand-file-name name nf-dir))
         (part (concat target ".part"))
         (inhibit-message t))
    (write-region content nil part nil 'silent)
    (rename-file part target t)))

(defun nf-kv (pairs)
  "Format alist PAIRS as newline-delimited key=value lines."
  (mapconcat (lambda (pair) (format "%s=%s\n" (car pair) (cdr pair))) pairs ""))

(defun nf-encode (text)
  "Encode TEXT onto a single line for key=value markers."
  (subst-char-in-string ?\n ?| text))

(defun nf-bool (value)
  "Format VALUE as \"t\" or \"nil\"."
  (if value "t" "nil"))

(defun nf-top-level-frames ()
  "Return live top-level frames without a parent frame."
  (let (frames)
    (dolist (frame (frame-list))
      (when (and (frame-live-p frame) (null (frame-parent frame)))
        (push frame frames)))
    (nreverse frames)))

(defun nf-safe-selected-frame-id ()
  "Return `(frame-id (selected-frame))' when a live frame is selected."
  (let ((frame (selected-frame)))
    (if (frame-live-p frame) (frame-id frame) 0)))

(defun nf-record-error (tag detail)
  "Record an unexpected failure TAG with DETAIL to the `error' marker."
  (setq nf-error-count (1+ nf-error-count))
  (nf-write-whole
   "error"
   (nf-kv
    `(("tag" . ,(format "%s" tag))
      ("command" . ,(format "%s" this-command))
      ("error" . ,(nf-encode (format "%S" detail)))
      ("selected_frame_id" . ,(nf-safe-selected-frame-id))
      ("top_frames" . ,(length (nf-top-level-frames)))))))

(defun nf-state ()
  "Return the shared-scenario buffer and frame state as an alist."
  `(("selected_frame_id" . ,(nf-safe-selected-frame-id))
    ("window_frame_id" . ,(frame-id (window-frame (selected-window))))
    ("selected_buf" . ,(buffer-name (window-buffer (selected-window))))
    ("buf1_text" . ,(with-current-buffer nf-buf-1 (buffer-string)))
    ("frame1_buf" . ,(if (frame-live-p nf-frame-1)
                         (buffer-name (window-buffer (frame-root-window nf-frame-1)))
                       "dead"))
    ("frame2_buf" . ,(if (and nf-frame-2 (frame-live-p nf-frame-2))
                         (buffer-name (window-buffer (frame-root-window nf-frame-2)))
                       "dead"))
    ("frame1_live" . ,(nf-bool (frame-live-p nf-frame-1)))
    ("frame2_live" . ,(nf-bool (and nf-frame-2 (frame-live-p nf-frame-2))))
    ("top_frames" . ,(length (nf-top-level-frames)))
    ("error_count" . ,nf-error-count)))

(defun nf-native ()
  "Return the current input's origin as an alist: key, command, macro."
  `(("last_event" . ,(format "%S" last-input-event))
    ("command" . ,(format "%s" this-command))
    ("kbd_macro" . ,(nf-bool executing-kbd-macro))))

(defun nf-command-error (data context caller)
  "Record command error DATA immediately and delegate to `nf-orig-command-error'."
  (if (and (equal nf-scenario "quit") (eq (car-safe data) 'quit))
      (nf-write-whole "quit" (nf-kv `(("frame" . ,(frame-id (selected-frame)))
                                      ("command" . ,this-command)
                                      ("buffer" . ,(buffer-name)))))
    (nf-record-error 'command-error data))
  (when (functionp nf-orig-command-error)
    (funcall nf-orig-command-error data context caller)))

(defun nf-on-buf1-change (_beg _end _len)
  "Record frame 1's edits before `make-frame' and after `delete-frame'."
  (when (eq (current-buffer) nf-buf-1)
    (let ((text (buffer-string)))
      (cond
       ((and (not nf-frame-1-before-written) (equal text "ONE_a"))
        (setq nf-frame-1-before-written t)
        (nf-write-whole
         "frame1-before"
         (nf-kv
          `(("selected_frame_id" . ,(frame-id (selected-frame)))
            ("window_frame_id" . ,(frame-id (window-frame (selected-window))))
            ("selected_buf" . ,(buffer-name (window-buffer (selected-window))))
            ("text" . ,text)))))
       ((and nf-frame-2-deleted (not nf-frame-1-after-written) (equal text "ONE_ac"))
        (setq nf-frame-1-after-written t)
        (nf-write-whole
         "frame1-after"
         (nf-kv
          `(("selected_frame_id" . ,(frame-id (selected-frame)))
            ("window_frame_id" . ,(frame-id (window-frame (selected-window))))
            ("selected_buf" . ,(buffer-name (window-buffer (selected-window))))
            ("buf1_text" . ,text)
            ("buf2_text" . ,(with-current-buffer nf-buf-2 (buffer-string)))
            ("frame2_live" . ,(nf-bool (and nf-frame-2 (frame-live-p nf-frame-2))))
            ("top_frames" . ,(length (nf-top-level-frames)))
            ,@(nf-native)))))
       ((equal text "ONE_ab")
        (nf-write-whole "shared-edited" (nf-kv (nf-state))))
       ((and nf-frame-1-deleted (equal text "ONE_abc"))
        (nf-write-whole "survivor-edited" (nf-kv (nf-state))))))))

(defun nf-report-monitor ()
  "Record the native output once it contains both windows."
  (when (and (frame-live-p nf-frame-2) (frame-live-p nf-frame-1))
    (let* ((outputs (display-monitor-attributes-list))
           (monitor (car outputs))
           (frames (cdr (assq 'frames monitor)))
           (geometry (cdr (assq 'geometry monitor))))
      (if (and (memq nf-frame-1 frames) (memq nf-frame-2 frames)
               (assq 'name monitor))
          (nf-write-whole "monitor"
                          (nf-kv `(("outputs" . ,(length outputs))
                                  ("width" . ,(nth 2 geometry))
                                  ("height" . ,(nth 3 geometry)))))
        (run-at-time 0.05 nil #'nf-report-monitor)))))

(defun nf-on-buf2-change (_beg _end _len)
  "Record native typing in frame 2's own buffer."
  (when (and (eq (current-buffer) nf-buf-2)
             (not nf-frame-2-edited-written)
             (equal (buffer-string) "TWO_b"))
    (setq nf-frame-2-edited-written t)
    (when (equal nf-scenario "own") (run-at-time 0 nil #'nf-report-monitor))
    (nf-write-whole
     "frame2-edited"
     (nf-kv
      `(("selected_frame_id" . ,(frame-id (selected-frame)))
        ("window_frame_id" . ,(frame-id (window-frame (selected-window))))
        ("current_buf" . ,(buffer-name (current-buffer)))
        ("selected_buf" . ,(buffer-name (window-buffer (selected-window))))
        ("same_header" . ,(let ((style (frame-parameter nf-frame-1 'romacs-pane-header)))
                            (nf-bool (and style (equal style (frame-parameter nf-frame-2 'romacs-pane-header))))))
        ("buf2_text" . ,(buffer-string))
        ("buf1_text" . ,(with-current-buffer nf-buf-1 (buffer-string)))
        ("top_frames" . ,(length (nf-top-level-frames))))))))

(defun nf-check-focus ()
  "Write focus markers when native focus enters frame 2 or returns to frame 1."
  (when (and nf-frame-2
             (frame-live-p nf-frame-2)
             (not nf-frame-2-focused-written)
             (eq (frame-focus-state nf-frame-2) t))
    (setq nf-frame-2-focused-written t)
    (nf-write-whole
     "frame2-focused"
     (nf-kv
      `(("frame2_id" . ,nf-frame-2-id)
        ("selected_frame_id" . ,(nf-safe-selected-frame-id))))))
  (when (and nf-a-started
             (frame-live-p nf-frame-2)
             (not nf-frame-2-refocused-written)
             (eq (frame-focus-state nf-frame-2) t))
    (setq nf-frame-2-refocused-written t)
    (nf-write-whole "frame2-refocused" (nf-kv `(("frame2_id" . ,nf-frame-2-id)))))
  (when (and (or nf-frame-2-deleted
                 (and nf-frame-2-edited-written (equal nf-scenario "peer"))
                 (and nf-frame-2-focused-written (equal nf-scenario "progress")))
             nf-frame-1
             (frame-live-p nf-frame-1)
             (not nf-frame-1-refocused-written)
             (eq (frame-focus-state nf-frame-1) t))
    (setq nf-frame-1-refocused-written t)
    (nf-write-whole
     "frame1-refocused"
     (nf-kv
      `(("frame1_id" . ,nf-frame-1-id)
        ("selected_frame_id" . ,(nf-safe-selected-frame-id)))))))

(defun nf-on-focus-change ()
  "Delegate focus notification and update focus markers."
  (when (functionp nf-orig-focus-change)
    (funcall nf-orig-focus-change))
  (nf-check-focus))

(defun nf-on-make-frame (frame)
  "Record the new top-level FRAME; in scenario `own' show `nf-buf-2' in it."
  (when (and (null (frame-parent frame)) (null nf-frame-2))
    (setq nf-frame-2 frame
          nf-frame-2-id (frame-id frame))
    (let ((win (frame-root-window frame)))
      (unless (member nf-scenario '("shared" "server"))
        (set-window-buffer win nf-buf-2))
      (set-window-point win (with-current-buffer (window-buffer win) (point-max))))
    (nf-write-whole
     "frame2-created"
     (nf-kv
      `(("frame1_id" . ,nf-frame-1-id)
        ("frame2_id" . ,nf-frame-2-id)
        ("frame2_width" . ,(frame-pixel-width frame))
        ("frame2_parent" . ,(if (frame-parent frame) "non-nil" "nil"))
        ("frame2_live" . ,(nf-bool (frame-live-p frame)))
        ("frame2_visible" . ,(nf-bool (frame-visible-p frame)))
        ("top_frames" . ,(length (nf-top-level-frames)))
        ("frame1_buf" . ,(buffer-name (window-buffer (frame-root-window nf-frame-1))))
        ("frame2_buf" . ,(buffer-name (window-buffer (frame-root-window frame)))))))
    (nf-check-focus)))

(defun nf-on-delete-frame (frame)
  "Record deletion of `nf-frame-1' or `nf-frame-2' and the remaining state."
  (when (eq frame nf-frame-1)
    (setq nf-frame-1-deleted t)
    (nf-write-whole "frame1-deleted" (nf-kv (nf-state))))
  (when (eq frame nf-frame-2)
    (setq nf-frame-2-deleted t)
    (nf-write-whole
     "frame2-deleted"
     (nf-kv
      `(("deleted_id" . ,nf-frame-2-id)
        ("frame2_live" . ,(nf-bool (frame-live-p frame)))
        ("frame1_live" . ,(nf-bool (frame-live-p nf-frame-1)))
        ("selected_frame_id" . ,(nf-safe-selected-frame-id))
        ("top_frames" . ,(length (nf-top-level-frames))))))
    (nf-check-focus)))

(defun nf-reopen ()
  "Restore the last window after a command hid it."
  (if (equal nf-scenario "server")
      (progn
        (unless (romacs--native-window 'show) (error "Show failed"))
        (with-current-buffer nf-buf-1 (goto-char (point-max)) (insert "again")))
    (make-frame-visible nf-frame-2))
  (nf-write-whole "reopened" (nf-kv (nf-state))))

(defun nf-cmd-sync ()
  "Write final coherent single-instance buffer and frame state."
  (interactive)
  (nf-write-whole
   "sync-done"
   (nf-kv
    `(("selected_frame_id" . ,(frame-id (selected-frame)))
      ("window_frame_id" . ,(frame-id (window-frame (selected-window))))
      ("selected_buf" . ,(buffer-name (window-buffer (selected-window))))
      ("buf1_text" . ,(with-current-buffer nf-buf-1 (buffer-string)))
      ("buf2_text" . ,(with-current-buffer nf-buf-2 (buffer-string)))
      ("frame1_live" . ,(nf-bool (frame-live-p nf-frame-1)))
      ("frame2_live" . ,(nf-bool (and nf-frame-2 (frame-live-p nf-frame-2))))
      ("top_frames" . ,(length (nf-top-level-frames)))
      ("error_count" . ,nf-error-count))))
  (when (equal nf-scenario "shared")
    (make-frame-invisible nf-frame-2 t)
    (with-current-buffer nf-buf-1 (goto-char (point-max)) (insert "again"))
    (run-at-time 0.3 nil #'nf-reopen))
  (when (equal nf-scenario "server")
    (save-buffers-kill-terminal)
    (when (romacs--native-window 'query) (error "Hide failed"))
    (run-at-time 0 nil #'nf-reopen)))

(defun nf-delete-from-caption (&rest _)
  "Remove the selected frame during its own tab bar redisplay."
  (when (eq (selected-frame) nf-frame-2)
    (advice-remove 'romacs--tab-bar-string #'nf-delete-from-caption)
    (delete-frame nf-frame-2)))

(defun nf-cmd-window-failed ()
  "Reproduce a failed replacement window after the original was hidden."
  (interactive)
  (make-frame-invisible nf-frame-1)
  (unless (romacs--run-special-event (list 'romacs-window-failed nf-frame-2))
    (error "No handler for a failed native surface"))
  (unless (eq (frame-visible-p nf-frame-1) t)
    (error "The survivor is still hidden")))

(defun nf-cmd-caption ()
  "Arrange for a tab caption to delete its frame."
  (interactive)
  (advice-add 'romacs--tab-bar-string :before #'nf-delete-from-caption)
  (modify-frame-parameters nf-frame-2 '((tab-bar-lines . 1))))

(defun nf-cmd-delete-frame-1 ()
  "Delete the original frame from whichever frame is selected."
  (interactive)
  (delete-frame nf-frame-1))

(defun nf-peer-tick ()
  "Edit the peer only after the driver has seen the prompt paint."
  (if (file-exists-p (expand-file-name "timer-gate" nf-dir))
      (with-current-buffer nf-buf-2
        (goto-char (point-max))
        (insert "t")
        (nf-write-whole "timer-edited" (nf-kv (nf-prompt-state))))
    (run-at-time 0.05 nil #'nf-peer-tick)))

(defun nf-on-prompt-change (_beg _end _len)
  "Record a key typed into the prompt: as `prompt-typed', and as
`prompt-typed-N' for N characters, so a later key has its own marker."
  (let* ((contents (minibuffer-contents-no-properties))
         (state (nf-kv
                 `(("contents" . ,contents)
                   ("selected_frame_id" . ,(nf-safe-selected-frame-id))
                   ,@(nf-native)))))
    (when (and (equal nf-scenario "peer") (equal contents "q"))
      (run-at-time 0.05 nil #'nf-peer-tick))
    (nf-write-whole "prompt-typed" state)
    (nf-write-whole (format "prompt-typed-%d" (length contents)) state)))

(defun nf-prompt-answer ()
  "Prompt in the selected frame, append the answer to `nf-buf-2', record it."
  (let ((answer (minibuffer-with-setup-hook
                    (lambda ()
                      (add-hook 'after-change-functions #'nf-on-prompt-change nil t))
                  (read-string "nf-answer:"))))
    (with-current-buffer nf-buf-2
      (goto-char (point-max))
      (insert answer))
    (nf-write-whole
     "prompt-answered"
     (nf-kv
      `(("answer" . ,answer)
        ("selected_frame_id" . ,(nf-safe-selected-frame-id))
        ("buf2_text" . ,(with-current-buffer nf-buf-2 (buffer-string)))
        ("buf1_text" . ,(with-current-buffer nf-buf-1 (buffer-string)))
        ("a_done" . ,(nf-bool nf-a-done))
        ,@(nf-native))))))

(defun nf-cmd-prompt-frame ()
  "Select a new frame and prompt in it before the command loop sees it.
Append the answer to `nf-buf-2', which the new frame shows."
  (interactive)
  (let ((new (make-frame)))
    (select-frame (if (equal nf-scenario "peer") nf-frame-1 new)))
  (nf-prompt-answer))

(defun nf-cmd-prompt-here ()
  "Prompt in the selected frame, appending the answer to `nf-buf-2'."
  (interactive)
  (nf-prompt-answer))

;;; Scenario `progress'

(defconst nf-gate-script
  (concat "d=$1; mark() { printf '%s\n' \"$2\" > \"$d/$1.part\" && mv \"$d/$1.part\" \"$d/$1\"; }; "
          "mark child-started pid=$$; i=0; "
          "while [ ! -e \"$d/gate\" ] && [ $i -lt 1500 ]; do sleep 0.02; i=$((i+1)); done; "
          "[ -e \"$d/gate\" ] || exit 7; mark child-done gate=open; printf ok")
  "A child that waits, at most about 30 seconds, for the file `gate'.")

(defun nf-prompt-state ()
  "The open prompt's depth and text, and whether its window is selected."
  (let ((window (active-minibuffer-window)))
    `(("minibuffer_depth" . ,(minibuffer-depth))
      ("prompt_contents" . ,(if window
                                (with-current-buffer (window-buffer window)
                                  (minibuffer-contents-no-properties))
                              "none"))
      ("minibuffer_selected" . ,(nf-bool (and window (eq window (selected-window))))))))

(defun nf-cmd-progress ()
  "Write this buffer, then park in `call-process' until the gate opens."
  (interactive)
  (goto-char (point-max))
  (insert "w")
  (setq nf-a-started t)
  (nf-write-whole "a-started" (nf-kv `(("buffer" . ,(buffer-name))
                                       ("text" . ,(buffer-string))
                                       ("selected_frame_id" . ,(nf-safe-selected-frame-id))
                                       ,@(nf-native))))
  (let ((status (call-process "sh" nil t nil "-c" nf-gate-script "nf-gate" nf-dir)))
    (setq nf-a-done t)
    (nf-write-whole
     "a-done"
     (nf-kv `(("status" . ,status)
              ("buffer" . ,(buffer-name))
              ("buf1_text" . ,(with-current-buffer nf-buf-1 (buffer-string)))
              ("buf2_text" . ,(with-current-buffer nf-buf-2 (buffer-string)))
              ("selected_frame_id" . ,(nf-safe-selected-frame-id))
              ("error_count" . ,nf-error-count)
              ,@(nf-prompt-state))))))

(defun nf-cmd-spin ()
  "Keep the VM busy in this frame while the compositor focuses another."
  (interactive)
  (let ((result "interrupted"))
    (unwind-protect
        (progn
          (nf-write-whole "busy" (nf-kv `(("frame" . ,(frame-id (selected-frame))))))
          (let ((end (+ (float-time) 1.5)))
            (while (< (float-time) end)))
          (setq result "finished"))
      (nf-write-whole "spin" (nf-kv `(("result" . ,result)))))))

;;; Scenario `eval'

(defconst nf-eval-expr "(let ((n 0)) (dotimes (i 1200000000) (setq n (1+ n))) n)"
  "An independent lexical calculation, as responsive-input.el's.")
(defvar nf-eval-stage nil
  "Progress of the M-: journey: nil, `minibuf', `recalled', `submitted', `done'.")
(defvar nf-eval-job nil "The pooled worker job running `nf-eval-expr'.")
(defvar nf-eval-shown-ticks 0 "Polls made for where the result shows.")

(defun nf-frame-or-zero (frame)
  "FRAME's `frame-id', or 0 when FRAME is no live frame."
  (if (frame-live-p frame) (frame-id frame) 0))

(defun nf-eval-common ()
  "Fields every eval marker records."
  `(("command" . ,this-command)
    ("selected_frame_id" . ,(nf-safe-selected-frame-id))
    ("frame1_visible" . ,(nf-bool (eq (frame-visible-p nf-frame-1) t)))
    ("values" . ,(nf-encode (prin1-to-string values)))
    ("message" . ,(nf-encode (or (current-message) "")))
    ("job_done" . ,(nf-bool (and nf-eval-job (isolate-future-done-p nf-eval-job))))
    ("error_count" . ,nf-error-count)))

(defun nf-eval-minibuffer-setup ()
  "Record M-:'s prompt."
  (when (null nf-eval-stage)
    (setq nf-eval-stage 'minibuf)
    (nf-write-whole "eval-minibuf" (nf-kv (nf-eval-common)))))

(defun nf-eval-minibuffer-exit ()
  "Record RET on the recalled expression, then watch for its worker."
  (when (eq nf-eval-stage 'recalled)
    (setq nf-eval-stage 'submitted)
    (nf-write-whole "eval-submitted"
                    (nf-kv `(("expr" . ,(minibuffer-contents-no-properties)) ,@(nf-eval-common))))
    (run-at-time 0 nil #'nf-eval-watch)))

(defun nf-eval-worker-done (job)
  "Record the worker JOB's settlement."
  (nf-write-whole "worker-done"
                  (nf-kv `(("state" . ,(aref job 3))
                           ("pending" . ,(isolate-pending (isolate-future-isolate job)))))))

(defun nf-eval-watch ()
  "Find the independent job's worker, as responsive-input.el does, without
advising M-:; record it, else look again until M-: is done."
  (dolist (worker (isolate-list))
    (when (and (not nf-eval-job) (aref worker 9) (= 1 (isolate-pending worker)))
      (let ((job (cdar (aref worker 5))))
        (when (and (not (consp (aref job 6))) (not (isolate-future-done-p job)))
          (setq nf-eval-job (isolate-on-done job #'nf-eval-worker-done))))))
  (cond (nf-eval-job (nf-write-whole "eval-busy" (nf-kv (nf-eval-common))))
        ((eq nf-eval-stage 'submitted) (run-at-time 0.02 nil #'nf-eval-watch))))

(defun nf-eval-post-command ()
  "Record M-p's recall in the prompt and M-:'s completion."
  (cond
   ((and (eq nf-eval-stage 'minibuf) (minibufferp)
         (equal (minibuffer-contents-no-properties) nf-eval-expr))
    (setq nf-eval-stage 'recalled)
    (nf-write-whole "eval-recalled"
                    (nf-kv `(("expr" . ,(minibuffer-contents-no-properties)) ,@(nf-eval-common)))))
   ((and (eq nf-eval-stage 'submitted) (eq this-command 'eval-expression))
    (setq nf-eval-stage 'done)
    (nf-write-whole "eval-done" (nf-kv (nf-eval-common)))
    (run-at-time 0 nil #'nf-eval-shown))))

(defun nf-eval-layer-root (buffer)
  "The `frame-id' of the top-level frame BUFFER's layer shows over, or 0."
  (let ((frame (and (boundp 'romacs-layer--frames) (gethash buffer romacs-layer--frames))))
    (while (and (frame-live-p frame) (frame-parent frame))
      (setq frame (frame-parent frame)))
    (nf-frame-or-zero frame)))

(defun nf-eval-shown ()
  "Record where M-:'s result shows once a toast holds the echo area's
message or a chip shows, else after about 1.5 seconds: the toasts, the
eval chip's claim and chip."
  (let* ((toasts (bound-and-true-p romacs-layer--toasts))
         (texts (mapcar (lambda (toast) (format "%s" (nth 3 toast))) toasts))
         (claim (bound-and-true-p romacs-eval-chip--claim))
         (chip (bound-and-true-p romacs-eval-chip--shown))
         (chip-frame (and chip (window-live-p (nth 3 chip)) (window-frame (nth 3 chip)))))
    (if (and (not (member (current-message) texts)) (null chip)
             (< (setq nf-eval-shown-ticks (1+ nf-eval-shown-ticks)) 30))
        (run-at-time 0.05 nil #'nf-eval-shown)
      (nf-write-whole
       "eval-shown"
       (nf-kv
        `(("toasts" . ,(length toasts))
          ("toast_text" . ,(nf-encode (mapconcat #'identity texts " ;; ")))
          ("toast_root" . ,(if toasts (nf-eval-layer-root (caar toasts)) 0))
          ("toast_visible" . ,(let ((frame (and toasts (gethash (caar toasts) romacs-layer--frames))))
                                (nf-bool (and (frame-live-p frame) (eq t (frame-visible-p frame))))))
          ("chip_mode" . ,(nf-bool (bound-and-true-p romacs-eval-chip-mode)))
          ("chip_claim" . ,(if claim (format "%s" (nth 2 claim)) "nil"))
          ("chip_shown" . ,(nf-bool chip))
          ("chip_frame" . ,(nf-frame-or-zero chip-frame))
          ("chip_frame_visible" . ,(nf-bool (and chip-frame (eq t (frame-visible-p chip-frame)))))
          ,@(nf-eval-common)))))))

(defun nf-cmd-hide-first ()
  "Hide the original frame from whichever frame is selected."
  (interactive)
  (make-frame-invisible nf-frame-1 t)
  (nf-write-whole "first-hidden" (nf-kv `(("eval_stage" . ,nf-eval-stage) ,@(nf-eval-common)))))

(defun nf-cmd-exit ()
  "Terminate the test editor cleanly."
  (interactive)
  (kill-emacs 0))

(defun nf-setup ()
  "Initialize buffers, hooks, and markers for the two-frame regression."
  (condition-case err
      (progn
        (unless (and (eq window-system 'pgtk)
                     (equal (pgtk-backend-display-class) nf-expected-class)
                     (equal (terminal-name) nf-expected-display))
          (error "Unexpected display %S %S %S" window-system
                 (pgtk-backend-display-class) (terminal-name)))
        (setq frame-title-format '("Test: " "%b")
              nf-buf-1 (get-buffer-create "*nf-one*")
              nf-buf-2 (get-buffer-create "*nf-two*"))
        (with-current-buffer nf-buf-1
          (fundamental-mode)
          (erase-buffer)
          (insert "ONE_")
          (add-hook 'after-change-functions #'nf-on-buf1-change nil t))
        (with-current-buffer nf-buf-2
          (fundamental-mode)
          (erase-buffer)
          (insert "TWO_")
          (add-hook 'after-change-functions #'nf-on-buf2-change nil t))
        (delete-other-windows)
        (switch-to-buffer nf-buf-1)
        (setq nf-frame-1 (selected-frame)
              nf-frame-1-id (frame-id nf-frame-1))
        (add-hook 'after-make-frame-functions #'nf-on-make-frame)
        (add-hook 'after-delete-frame-functions #'nf-on-delete-frame)
        (setq after-focus-change-function #'nf-on-focus-change
              command-error-function #'nf-command-error)
        (when (equal nf-scenario "eval")
          (setq values nil
                read-expression-history (list nf-eval-expr))
          (add-hook 'minibuffer-setup-hook #'nf-eval-minibuffer-setup)
          (add-hook 'minibuffer-exit-hook #'nf-eval-minibuffer-exit)
          (add-hook 'post-command-hook #'nf-eval-post-command))
        (global-set-key [f6] (if (equal nf-scenario "progress") #'nf-cmd-prompt-here #'nf-cmd-prompt-frame))
        (global-set-key [f7] (cond ((equal nf-scenario "quit") #'nf-cmd-spin)
                                   ((equal nf-scenario "progress") #'nf-cmd-progress)
                                   ((equal nf-scenario "caption") #'nf-cmd-caption)
                                   ((equal nf-scenario "failure") #'nf-cmd-window-failed)
                                   ((equal nf-scenario "eval") #'nf-cmd-hide-first)
                                   (t #'nf-cmd-delete-frame-1)))
        (global-set-key [f8] #'nf-cmd-sync)
        (global-set-key [f9] #'nf-cmd-exit)
        (nf-write-whole
         "ready"
         (nf-kv
          `(("frame1_id" . ,nf-frame-1-id)
            ("frame1_width" . ,(frame-pixel-width nf-frame-1))
            ("top_frames" . ,(length (nf-top-level-frames)))
            ("buf1" . ,(buffer-name (window-buffer (selected-window))))))))
    (error
     (nf-record-error 'setup err)
     (kill-emacs 1))))

(run-at-time 0 nil #'nf-setup)

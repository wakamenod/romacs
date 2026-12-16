;;; responsive-input.el --- Native input and cancellation fixture -*- lexical-binding: t; -*-

(setq inhibit-startup-screen t
      initial-scratch-message nil
      auto-save-default nil
      make-backup-files nil)
(when (fboundp 'blink-cursor-mode)
  (blink-cursor-mode -1))

(defvar resp-dir (or (getenv "ROMACS_RESP_DIR") default-directory))
(defvar resp-mode (or (getenv "ROMACS_RESP_MODE") "coop-order"))
(defvar resp-a-dyn 'outer)
(defvar resp-seq 0)
(defvar resp-win-a nil)
(defvar resp-win-b nil)
(defvar resp-buf-a nil)
(defvar resp-buf-b nil)
(defvar resp-a-finished nil)
(defvar resp-b-recorded nil)
(defvar resp-b-selected nil)
(defvar resp-b-quit-count 0)
(defvar resp-b-kq-pre-count 0)
(defvar resp-quit-error-count 0)
(defvar resp-in-command nil)
(defvar resp-f7-returned nil)
(defvar resp-orig-command-error command-error-function)
(defconst resp-eval-expr "(let ((n 0)) (dotimes (i 1200000000) (setq n (1+ n))) n)")
(defvar resp-journey-file nil)
(defvar resp-journey-buf nil)
(defvar resp-stage nil)
(defvar resp-worker-job nil)

(defun resp-journey-mode-p ()
  (string-prefix-p "journey-" resp-mode))

(defun resp-eval-mode-p ()
  (string-prefix-p "journey-eval" resp-mode))

(defun resp-bool (value)
  (if value "t" "nil"))

(defun resp-next-seq ()
  (setq resp-seq (1+ resp-seq)))

(defun resp-write-whole (name content)
  (let* ((target (expand-file-name name resp-dir))
         (part (concat target ".part"))
         (inhibit-message t))
    (write-region content nil part nil 'silent)
    (rename-file part target t)))

(defun resp-kv (pairs)
  (mapconcat (lambda (pair) (format "%s=%s\n" (car pair) (cdr pair))) pairs ""))

(defun resp-encode (text)
  (subst-char-in-string ?\n ?| text))

(defun resp-on-b-change (_beg _end _len)
  (when (and (not resp-b-recorded)
             (eq (current-buffer) resp-buf-b)
             (> (buffer-size) 0))
    (setq resp-b-recorded t)
    (resp-write-whole
     "b-result"
     (resp-kv
      `(("b_seq" . ,(resp-next-seq))
        ("b_text" . ,(buffer-string))
        ("selected_buf_at_b_edit" . ,(buffer-name (window-buffer (selected-window))))
        ("a_finished_at_b_edit" . ,(if resp-a-finished "t" "nil"))
        ("dyn_at_b_edit" . ,(symbol-name resp-a-dyn)))))))

(defun resp-pre-command ()
  (setq resp-in-command t)
  (when (and (eq this-command 'keyboard-quit)
             (eq (current-buffer) resp-buf-b))
    (setq resp-b-kq-pre-count (1+ resp-b-kq-pre-count))))

(defun resp-step (name &rest fields)
  "Record one native journey milestone from the command or hook that reached it."
  (setq resp-stage name)
  (resp-write-whole
   (symbol-name name)
   (resp-kv
    (append `(("seq" . ,(resp-next-seq))
              ("command" . ,this-command)
              ("a_finished" . ,(resp-bool resp-a-finished))
              ("values" . ,(resp-encode (prin1-to-string values)))
              ("same_win" . ,(resp-bool (eq (selected-window) resp-win-a)))
              ("one_win" . ,(resp-bool (one-window-p t)))
              ("dyn" . ,resp-a-dyn)
              ("selected_buf" . ,(buffer-name (window-buffer (selected-window)))))
            fields))))

(defun resp-journey-minibuffer-setup ()
  (cond ((and (resp-eval-mode-p) (null resp-stage)) (resp-step 'eval-minibuf))
        ((eq resp-stage 'a-ready) (resp-step 'journey-minibuf))
        ((eq resp-stage 'journey-timer) (resp-step 'journey-switch-minibuf))))

(defun resp-journey-minibuffer-exit ()
  (when (eq resp-stage 'eval-recalled)
    (resp-step 'a-ready (cons "expr" (minibuffer-contents-no-properties)))))

(defun resp-journey-minibuf-post ()
  (let ((text (minibuffer-contents-no-properties)))
    (cond
     ((and (eq resp-stage 'eval-minibuf) (equal text resp-eval-expr))
      (resp-step 'eval-recalled (cons "expr" text)))
     ((and (eq resp-stage 'journey-minibuf) (string-suffix-p "jour" text))
      (resp-step 'journey-prefix))
     ((and (eq resp-stage 'journey-prefix) (string-suffix-p "journey-target.txt" text))
      (resp-step 'journey-tab (cons "text" text)))
     ((and (eq resp-stage 'journey-switch-minibuf) (equal text "resp"))
      (resp-step 'journey-switch-prefix)))))

(defun resp-journey-find-file-hook ()
  (when (and buffer-file-name
             (equal (file-truename buffer-file-name) (file-truename resp-journey-file)))
    (setq resp-journey-buf (current-buffer))))

(defun resp-worker-done (job)
  ;; Worker settlement and command recovery can arrive in either order.
  (resp-write-whole
   "worker-done"
   (resp-kv `(("state" . ,(aref job 3))
              ("condition" . ,(car-safe (aref job 4)))
              ("pending" . ,(isolate-pending (isolate-future-isolate job)))))))

(defun resp-journey-timer ()
  "Witness timer progress in B and observe the actual worker without advising M-:."
  (when (resp-eval-mode-p)
    ;; Wait for HELLO and for preparation to drain. The independent job
    ;; carries compiled code, while ordinary pool jobs carry a Lisp list.
    (dolist (worker (isolate-list))
      (when (and (aref worker 9) (= 1 (isolate-pending worker)))
        (let ((job (cdar (aref worker 5))))
          (when (and (not (consp (aref job 6))) (not (isolate-future-done-p job)))
            (setq resp-worker-job (isolate-on-done job #'resp-worker-done)))))))
  (if (or resp-worker-job (not (resp-eval-mode-p)) resp-a-finished)
      (resp-step 'journey-timer (cons "in_file" (resp-bool (eq (window-buffer) resp-journey-buf))))
    (run-at-time 0.02 nil #'resp-journey-timer)))

(defun resp-journey-after-save ()
  (when (and (eq resp-stage 'journey-edited) (eq (current-buffer) resp-journey-buf))
    (resp-step 'journey-saved
               (cons "modified" (resp-bool (buffer-modified-p)))
               (cons "disk" (with-temp-buffer
                              (insert-file-contents resp-journey-file)
                              (resp-encode (buffer-string)))))
    (run-at-time 0 nil #'resp-journey-timer)))

(defun resp-record-eval-result (outcome)
  (setq resp-a-finished t)
  (resp-write-whole
   "a-result"
   (resp-kv `(("outcome" . ,outcome)
              ("eval_cmd" . ,this-command)
              ("a_seq" . ,(resp-next-seq))
              ("values_after" . ,(resp-encode (prin1-to-string values)))
              ("b_selected_seen" . ,(resp-bool (eq resp-stage 'journey-returned)))
              ("dyn_intact" . ,(resp-bool (eq resp-a-dyn 'outer)))
              ("buf_a_ok" . ,(resp-bool (equal (with-current-buffer resp-buf-a (buffer-string)) "A-init\n")))
              ("selected_buf_in_a" . ,(buffer-name (window-buffer)))))))

(defun resp-journey-post-command ()
  (cond
   ((minibufferp) (resp-journey-minibuf-post))
   ((and (resp-eval-mode-p) (eq this-command 'eval-expression) (not resp-a-finished)
         (not (memq resp-stage '(nil eval-minibuf eval-recalled))))
    (resp-record-eval-result 'finished))
   ((and (eq resp-stage 'journey-tab) (eq (current-buffer) resp-journey-buf))
    ;; Only find-file-hook can set resp-journey-buf.
    (resp-step 'journey-opened (cons "initial" (resp-encode (buffer-string)))))
   ((and (eq resp-stage 'journey-opened) (eq (current-buffer) resp-journey-buf)
         (equal (buffer-string) "edited-orig-line\n"))
    (resp-step 'journey-edited))
   ((and (eq resp-stage 'journey-switch-prefix) (eq (window-buffer) resp-buf-a))
    (resp-step 'journey-returned
               (cons "text" (resp-encode (with-current-buffer resp-buf-a (buffer-string))))
               (cons "worker_busy" (resp-bool (and resp-worker-job
                                                   (not (isolate-future-done-p resp-worker-job)))))))))

(defun resp-post-command ()
  (when (resp-journey-mode-p) (resp-journey-post-command))
  (when (eq this-command 'resp-start-filter)
    (setq resp-f7-returned t)
    (resp-write-whole
     "f7-returned"
     (resp-kv `(("seq" . ,(resp-next-seq))
                ("pid" . ,resp-filter-pid)
                ("processes" . ,(length (process-list)))))))
  (setq resp-in-command nil)
  (when (and (member resp-mode '("resumed-cpu-quit" "filter-order"))
             (not resp-b-selected)
             (eq (window-buffer (selected-window)) resp-buf-b))
    (setq resp-b-selected t)
    (resp-write-whole
     "b-selected"
     (resp-kv `(("selected_seq" . ,(resp-next-seq))
                ("selected_buf" . ,(buffer-name (window-buffer (selected-window)))))))))

(defun resp-command-error (data context caller)
  (when (eq (car-safe data) 'quit)
    (setq resp-quit-error-count (1+ resp-quit-error-count))
    (when (and (equal resp-mode "resumed-cpu-quit")
               (eq (window-buffer (selected-window)) resp-buf-b))
      (setq resp-b-quit-count (1+ resp-b-quit-count))
      (resp-write-whole
       "b-quit"
       (resp-kv `(("b_quit_seq" . ,(resp-next-seq))
                  ("b_quit_count" . ,resp-b-quit-count)
                  ("b_kq_pre_count" . ,resp-b-kq-pre-count)
                  ("selected_buf" . ,(buffer-name (window-buffer (selected-window))))
                  ("a_finished_at_b_quit" . ,(if resp-a-finished "t" "nil")))))))
  (when (functionp resp-orig-command-error)
    (funcall resp-orig-command-error data context caller))
  (when (and (eq (car-safe data) 'quit) (equal resp-mode "journey-eval-quit")
             (not resp-a-finished))
    (resp-record-eval-result 'quit))
  (when (and (eq (car-safe data) 'quit) (equal resp-mode "coop-quit"))
    (resp-write-whole "quit-reported" "done\n")))

(defun resp-cpu-chunk (seconds)
  (let ((end (+ (float-time) seconds))
        (iters 0))
    (while (< (float-time) end)
      (setq iters (1+ iters)))
    iters))

(defun resp-run-coop-loop (progress max-chunks chunk-sec max-sec ready-name stop-pred)
  (let ((deadline (+ (float-time) max-sec))
        (after-stop 0))
    (while (and (< (car progress) max-chunks)
                (< (float-time) deadline)
                (or (null stop-pred) (< after-stop 2)))
      (setcdr progress (+ (cdr progress) (resp-cpu-chunk chunk-sec)))
      (unless (romacs-yield)
        (error "romacs-yield returned nil"))
      (setcar progress (1+ (car progress)))
      (when (and ready-name (= (car progress) 1))
        (resp-write-whole ready-name "coop\n"))
      (when (and stop-pred (funcall stop-pred))
        (setq after-stop (1+ after-stop))))))

(defun resp-run-resumed-cpu-quit (progress)
  (resp-write-whole "a-sleeping" "sleeping\n")
  (let ((wait-end (+ (float-time) 8.0)))
    (while (and (not resp-b-selected) (< (float-time) wait-end))
      (sleep-for 0.05)))
  (resp-write-whole
   "a-resumed-cpu"
   (resp-kv `(("b_selected_seen" . ,(if resp-b-selected "t" "nil"))
              ("resumed_seq" . ,(resp-next-seq)))))
  ;; Nonyielding stretch long enough for C-g to land while A is executing CPU.
  (setcdr progress (+ (cdr progress) (resp-cpu-chunk 1.5)))
  ;; Then yield explicitly and repeatedly before A finishes so B's quit runs.
  (resp-run-coop-loop progress 60 0.025 2.5 nil (lambda () (> resp-b-quit-count 0)))
  resp-b-selected)

(when (string-prefix-p "browser-" resp-mode)
  (require 'romacs-browser))

(defun resp-browser-open ()
  (let* ((dir (expand-file-name "cef" resp-dir))
         (helper (expand-file-name "test/romacs/lisp/romacs-browser-resources/stub-helper.py"
                                   (getenv "ROMACS_RUNTIME_ROOT")))
         (options (list :cef-path (list dir) :helper helper
                        :profile (expand-file-name "profile" resp-dir))))
    (make-directory dir)
    (dolist (name '("libcef.so" "icudtl.dat" "STUB-SLOW"))
      (write-region "" nil (expand-file-name name dir) nil 'silent))
    (romacs-browser--open "about:blank" 800 600 1.0 t options)))

(defvar resp-page nil)
(defvar resp-loads 0)

(defun resp-browser-event (page type _state)
  (when (and (eq page resp-page) (eq type 'load-finished))
    (setq resp-loads (1+ resp-loads))
    (if (= resp-loads 1)
        (resp-cmd-a)
      (resp-write-whole "second-load" (if resp-a-finished "ordered" "overtook")))))

(defun resp-start-events ()
  (interactive)
  (add-hook 'romacs-browser-page-functions #'resp-browser-event)
  (setq resp-page (resp-browser-open)))

(defun resp-browser (progress)
  (let ((page (or resp-page (resp-browser-open))))
    (resp-write-whole "a-ready" "browser\n")
    (pcase resp-mode
      ("browser-call"
       (let ((answer (romacs-browser-call page "Runtime.evaluate" '(:expression "1+1") 8)))
         (unless (equal 2 (plist-get (plist-get answer :result) :value))
           (error "Wrong browser reply %S" answer))))
      ("browser-load"
       (let ((state (romacs-browser-wait-load page 8)))
         (unless (and (equal (plist-get state :title) "about:blank")
                      (not (plist-get state :dead)) (not (plist-get state :loading)))
           (error "Wrong load result %S" state))))
      ("browser-event"
       ;; Another load finishes while this hook waits on an unanswered call.
       (romacs-browser-navigate page "about:blank#second")
       (condition-case err
           (progn (romacs-browser-call page "Runtime.evaluate"
                                       '(:expression "new Promise(()=>{})" :awaitPromise t) 2)
                  (error "Unexpected reply"))
         (error (unless (string-match-p "Timed out waiting for the browser" (error-message-string err))
                  (signal (car err) (cdr err)))))))
    (setcar progress 1)
    (setcdr progress 1)))

;; The g++ on PATH is the driver's gated shell probe; ffap stays unmodified.
(defvar resp-ffap-loads 0)

(defun resp-ffap-count-load (file)
  (when (string-match-p "/ffap\\.elc?\\(?:\\.gz\\)?\\'" file)
    (setq resp-ffap-loads (1+ resp-ffap-loads))))

(defun resp-ffap (progress)
  (when (featurep 'ffap)
    (error "Expected a first require of ffap"))
  (resp-write-whole "ffap-pre" (executable-find "g++"))
  (add-hook 'after-load-functions #'resp-ffap-count-load)
  (unwind-protect
      (require 'ffap)
    (remove-hook 'after-load-functions #'resp-ffap-count-load))
  (resp-write-whole
   "ffap-post"
   (resp-kv `(("feature" . ,(resp-bool (featurep 'ffap)))
              ("loads" . ,resp-ffap-loads)
              ("include_dir" . ,(car ffap-c++-path))
              ("c_path_tail" . ,(resp-bool (equal (cdr ffap-c++-path) ffap-c-path))))))
  (setcar progress 1)
  (setcdr progress 1)
  nil)

(defun resp-run-mode (progress)
  (cond
   ((string-prefix-p "browser-" resp-mode)
    (resp-browser progress)
    nil)
   ((equal resp-mode "journey-sleep")
    (resp-step 'a-ready)
    (let ((deadline (+ (float-time) 12.0)))
      (while (and (not (eq resp-stage 'journey-returned)) (< (float-time) deadline))
        (sleep-for 0.2)))
    (eq resp-stage 'journey-returned))
   ((equal resp-mode "ffap-order")
    (resp-ffap progress))
   ((equal resp-mode "io-order")
    (setcar progress 1)
    (setcdr progress 1)
    (resp-write-whole "a-ready" "io\n")
    (sleep-for 2.0)
    nil)
   ((equal resp-mode "worker-order")
    (let ((job (isolate-spawn
                '(lambda (ready edited)
                   (let ((end (+ (float-time) 6.0)) (n 0))
                     (dotimes (_ 10000) (setq n (1+ n)))
                     (write-region "ready" nil ready nil 'silent)
                     (while (and (not (file-exists-p edited)) (< (float-time) end))
                       (dotimes (_ 10000) (setq n (1+ n))))
                     (if (file-exists-p edited) n 0)))
                (expand-file-name "a-ready" resp-dir)
                (expand-file-name "b-result" resp-dir))))
      (setcdr progress (isolate-await job 9))
      (setcar progress 1))
    nil)
   ((equal resp-mode "coop-order")
    (resp-run-coop-loop progress 120 0.025 4.0 "a-ready" (lambda () resp-b-recorded))
    nil)
   ((equal resp-mode "coop-quit")
    (resp-run-coop-loop progress 200 0.025 5.0 "a-ready" nil)
    nil)
   ((equal resp-mode "resumed-cpu-quit")
    (resp-run-resumed-cpu-quit progress))
   (t
    (error "Unknown ROMACS_RESP_MODE: %S" resp-mode))))

;; filter-order: a user process filter runs in the background after the F7
;; command that made its process has returned, and blocks in `call-process'
;; on an external command until the driver opens the gate.
(defconst resp-emit-script
  "n=0; while [ ! -e emit ]; do n=$((n + 1)); [ \"$n\" -gt 800 ] && exit 3; sleep 0.05; done; printf 'hello\\n'")
(defconst resp-gate-script
  "echo $$ > gate-pid; echo run >> gate-runs; : > gate-started; n=0; while [ ! -e gate ]; do n=$((n + 1)); [ \"$n\" -gt 800 ] && exit 3; sleep 0.05; done; printf 'gated\\n'")
(defvar resp-filter-calls 0)
(defvar resp-filter-blocked nil)
(defvar resp-filter-ticks 0)
(defvar resp-filter-timer nil)
(defvar resp-filter-pid nil)
(defvar resp-sentinel-count 0)

(defun resp-filter-tick ()
  "Count timer runs while the filter is blocked; mark the first one."
  (when resp-filter-blocked
    (setq resp-filter-ticks (1+ resp-filter-ticks))
    (when (= resp-filter-ticks 1)
      (resp-write-whole "timer-during-block"
                        (resp-kv `(("seq" . ,(resp-next-seq))))))))

(defun resp-filter-gate ()
  "Run the gated external command synchronously; return (STATUS . OUTPUT)."
  (let ((default-directory (file-name-as-directory resp-dir)))
    (with-temp-buffer
      (let ((status (call-process "sh" nil t nil "-c" resp-gate-script)))
        (cons status (buffer-string))))))

(defun resp-user-filter (_proc chunk)
  "Record CHUNK, start the tick timer, then block on the gate under a binding."
  (setq resp-filter-calls (1+ resp-filter-calls))
  (resp-write-whole
   "filter-start"
   (resp-kv `(("seq" . ,(resp-next-seq))
              ("calls" . ,resp-filter-calls)
              ("chunk" . ,(resp-encode chunk))
              ("in_command" . ,(resp-bool resp-in-command))
              ("f7_returned" . ,(resp-bool resp-f7-returned))
              ("selected_buf" . ,(buffer-name (window-buffer (selected-window)))))))
  (let* ((resp-a-dyn 'in-filter)
         (result (progn (setq resp-filter-blocked t
                              resp-filter-timer (run-at-time 0.05 0.05 #'resp-filter-tick))
                        (unwind-protect (resp-filter-gate)
                          (setq resp-filter-blocked nil)))))
    (setq resp-a-finished t)
    (resp-write-whole
     "filter-end"
     (resp-kv `(("seq" . ,(resp-next-seq))
                ("status" . ,(car result))
                ("output" . ,(resp-encode (cdr result)))
                ("dyn" . ,resp-a-dyn)
                ("ticks" . ,resp-filter-ticks)
                ("b_text" . ,(with-current-buffer resp-buf-b (buffer-string)))
                ("selected_buf" . ,(buffer-name (window-buffer (selected-window)))))))))

(defun resp-user-sentinel (proc event)
  "Record EVENT for PROC and how often a sentinel ran; stop the tick timer."
  (setq resp-sentinel-count (1+ resp-sentinel-count))
  (when (timerp resp-filter-timer)
    (cancel-timer resp-filter-timer))
  (resp-write-whole
   "sentinel"
   (resp-kv `(("seq" . ,(resp-next-seq))
              ("count" . ,resp-sentinel-count)
              ("event" . ,(resp-encode event))
              ("status" . ,(process-status proc))
              ("exit" . ,(process-exit-status proc))
              ("live" . ,(resp-bool (process-live-p proc)))
              ("filter_finished" . ,(resp-bool resp-a-finished))
              ("filter_blocked" . ,(resp-bool resp-filter-blocked))))))

(defun resp-start-filter ()
  "Start the gated emitter with a user filter and sentinel, then return.
Nothing else is scheduled, so the editor is idle until the output arrives."
  (interactive)
  (let* ((default-directory (file-name-as-directory resp-dir))
         (proc (make-process :name "resp-emit"
                             :command (list "sh" "-c" resp-emit-script)
                             :connection-type 'pipe
                             :noquery t
                             :filter #'resp-user-filter
                             :sentinel #'resp-user-sentinel)))
    (setq resp-filter-pid (process-id proc))))

(defun resp-cmd-a ()
  (interactive)
  (let ((resp-a-dyn 'in-a)
        (outcome 'aborted)
        (err-info "none")
        (progress (cons 0 0))
        (b-selected-seen nil)
        (dyn-intact nil)
        (buf-a-ok nil)
        (selected-in-a "")
        (b-text-at-end ""))
    (setq resp-a-finished nil)
    (unwind-protect
        (condition-case err
            (progn
              (insert "A-begin\n")
              (setq b-selected-seen (resp-run-mode progress)
                    dyn-intact (eq resp-a-dyn 'in-a)
                    selected-in-a (buffer-name (window-buffer (selected-window))))
              (insert "A-end\n")
              (setq buf-a-ok (and (eq (current-buffer) resp-buf-a)
                                  (equal (buffer-string) "A-init\nA-begin\nA-end\n"))
                    b-text-at-end (if (buffer-live-p resp-buf-b)
                                      (with-current-buffer resp-buf-b (buffer-string))
                                    "")
                    outcome 'finished))
          (quit
           (setq outcome 'quit)
           (signal (car err) (cdr err)))
          (error
           (setq outcome 'error
                 err-info (resp-encode (prin1-to-string err)))
           (signal (car err) (cdr err))))
      (let ((dyn-in-cleanup (symbol-name resp-a-dyn))
            (buf-in-cleanup (buffer-name (current-buffer))))
        (when (equal resp-mode "coop-quit")
          (insert "A-cleanup\n"))
        (setq resp-a-finished t)
        (resp-write-whole
         "a-result"
         (resp-kv
          `(("outcome" . ,(symbol-name outcome))
            ("error" . ,err-info)
            ("a_seq" . ,(resp-next-seq))
            ("chunks" . ,(car progress))
            ("iters" . ,(cdr progress))
            ("b_selected_seen" . ,(if b-selected-seen "t" "nil"))
            ("dyn_intact" . ,(if dyn-intact "t" "nil"))
            ("buf_a_ok" . ,(if buf-a-ok "t" "nil"))
            ("selected_buf_in_a" . ,selected-in-a)
            ("b_text_at_a_end" . ,b-text-at-end)
            ("cleanup_ran" . "t")
            ("dyn_in_cleanup" . ,dyn-in-cleanup)
            ("buf_in_cleanup" . ,buf-in-cleanup))))))))

(defun resp-cmd-sync ()
  (interactive)
  (resp-write-whole
   "sync-done"
   (resp-kv
    `(("selected_buf" . ,(buffer-name (window-buffer (selected-window))))
      ("same_win" . ,(resp-bool (eq (selected-window) resp-win-a)))
      ("one_win" . ,(resp-bool (one-window-p t)))
      ("dyn_after" . ,(symbol-name resp-a-dyn))
      ("quit_flag" . ,(if quit-flag "t" "nil"))
      ("b_kq_pre_count" . ,resp-b-kq-pre-count)
      ("b_quit_count" . ,resp-b-quit-count)
      ("quit_error_count" . ,resp-quit-error-count)
      ("a_text" . ,(resp-encode (with-current-buffer resp-buf-a (buffer-string))))
      ("b_text" . ,(if (buffer-live-p resp-buf-b)
                       (resp-encode (with-current-buffer resp-buf-b (buffer-string)))
                     ""))
      ("journey_file_modified" . ,(if (buffer-live-p resp-journey-buf)
                                      (resp-bool (with-current-buffer resp-journey-buf (buffer-modified-p)))
                                    "missing"))
      ("journey_file_text" . ,(if (buffer-live-p resp-journey-buf)
                                  (resp-encode (with-current-buffer resp-journey-buf (buffer-string)))
                                ""))
      ("processes" . ,(length (process-list)))
      ("filter_calls" . ,resp-filter-calls)
      ("sentinel_count" . ,resp-sentinel-count)
      ("filter_timer_live" . ,(resp-bool (and (timerp resp-filter-timer)
                                              (memq resp-filter-timer timer-list))))
      ("values_after" . ,(resp-encode (prin1-to-string values)))))))

(defun resp-cmd-exit ()
  (interactive)
  (kill-emacs 0))

(defun resp-setup ()
  (delete-other-windows)
  (setq resp-buf-a (get-buffer-create "*resp-A*"))
  (with-current-buffer resp-buf-a
    (fundamental-mode)
    (erase-buffer)
    (insert "A-init\n"))
  (switch-to-buffer resp-buf-a)
  (setq resp-win-a (selected-window))
  (if (resp-journey-mode-p)
      (progn
        (setq resp-journey-file (expand-file-name "journey/journey-target.txt" resp-dir))
        (with-current-buffer resp-buf-a
          (setq-local default-directory (file-name-directory resp-journey-file)))
        (add-hook 'minibuffer-setup-hook #'resp-journey-minibuffer-setup)
        (add-hook 'find-file-hook #'resp-journey-find-file-hook)
        (add-hook 'after-save-hook #'resp-journey-after-save)
        (when (resp-eval-mode-p)
          (setq values nil
                read-expression-history (list resp-eval-expr))
          (add-hook 'minibuffer-exit-hook #'resp-journey-minibuffer-exit)))
    (setq resp-buf-b (get-buffer-create "*resp-B*"))
    (with-current-buffer resp-buf-b
      (fundamental-mode)
      (erase-buffer)
      (add-hook 'after-change-functions #'resp-on-b-change nil t))
    (setq resp-win-b (split-window-right))
    (set-window-buffer resp-win-b resp-buf-b)
    (select-window resp-win-a))
  (global-set-key [f7] (pcase resp-mode
                         ("browser-event" #'resp-start-events)
                         ("filter-order" #'resp-start-filter)
                         (_ #'resp-cmd-a)))
  (global-set-key [f8] #'resp-cmd-sync)
  (global-set-key [f9] #'resp-cmd-exit)
  (setq command-error-function #'resp-command-error)
  (add-hook 'pre-command-hook #'resp-pre-command)
  (add-hook 'post-command-hook #'resp-post-command)
  (resp-write-whole "ready" (format "%d\n" (frame-pixel-width))))

(run-at-time 0 nil #'resp-setup)

;;; romacs-calendar-floater-tests.el --- The calendar floater, and Org's use of it  -*- lexical-binding: t; -*-

;; The calendar buffer the floater shows, driven as the floater's keys,
;; Org's date prompt and Lisp drive it.  In batch nothing shows; the
;; buffer and its state are the same.

(require 'ert)
(require 'calendar-floater)
(require 'org)
(require 'org-agenda)
(require 'ox-icalendar)

(defconst romacs-calendar-floater-tests--agenda
  (expand-file-name "romacs-calendar-resources/agenda.org"
                    (file-name-directory (or load-file-name buffer-file-name)))
  "The Org file of diary sexps, holidays and dated items.")

(defmacro romacs-calendar-floater-tests--on (today &rest body)
  "Run BODY on TODAY, (MONTH DAY YEAR), with a new calendar buffer, killed after."
  (declare (indent 1))
  `(cl-letf (((symbol-function 'calendar-current-date) (lambda (&optional _) ',today)))
     (when (get-buffer calendar-buffer) (kill-buffer calendar-buffer))
     (unwind-protect (progn ,@body)
       (calendar-exit t))))

(defun romacs-calendar-floater-tests--cell (date)
  "The calendar buffer's cell of DATE: its text, column, and the faces of
its last digit."
  (with-current-buffer calendar-buffer
    (save-excursion
      (goto-char (point-min))
      (let ((match (text-property-search-forward 'calendar-date date #'equal)))
        (goto-char (prop-match-beginning match))
        (list (buffer-substring-no-properties (point) (prop-match-end match))
              (current-column)
              (ensure-list (get-text-property (+ 2 (point)) 'face)))))))

(defun romacs-calendar-floater-tests--fields (ics name)
  "The values of the NAME lines of the iCalendar text ICS, in order."
  (let (values (start 0))
    (while (string-match (concat "^" (regexp-quote name) ":\\(.*\\)$") ics start)
      (push (match-string 1 ics) values)
      (setq start (match-end 0)))
    (nreverse values)))

(ert-deftest romacs-calendar-floater-opens-on-today ()
  "`calendar' leaves the calendar buffer current, today selected."
  (romacs-calendar-floater-tests--on (12 3 2026)
    (with-temp-buffer
      (calendar)
      (should (equal (buffer-name) calendar-buffer))
      (should (derived-mode-p 'calendar-mode))
      (should (equal (calendar-cursor-to-date) '(12 3 2026))))))

(ert-deftest romacs-calendar-floater-moves ()
  "Motions cross months and years and keep the day, or the month's last,
whatever buffer is current."
  (romacs-calendar-floater-tests--on (1 31 2024)
    (calendar)
    (with-temp-buffer
      (calendar-forward-day 1)
      (should (equal (calendar-cursor-to-date) '(2 1 2024)))
      (calendar-goto-today)
      (calendar-forward-month 1)
      (should (equal (calendar-cursor-to-date) '(2 29 2024)))
      (calendar-forward-year 1)
      (should (equal (calendar-cursor-to-date) '(2 28 2025)))
      (calendar-backward-week 1)
      (should (equal (calendar-cursor-to-date) '(2 21 2025)))
      (calendar-scroll-right 2)
      (should (equal (calendar-cursor-to-date) '(12 21 2024)))
      (calendar-scroll-calendar-left)
      (should (equal (calendar-cursor-to-date) '(3 21 2025)))
      (calendar-backward-day 21)
      (should (equal (calendar-cursor-to-date) '(2 28 2025))))))

(ert-deftest romacs-calendar-floater-runs-the-move-hook ()
  "`calendar-move-hook' runs once a move, the new day selected."
  (romacs-calendar-floater-tests--on (12 3 2026)
    (calendar)
    (let* ((seen nil)
           (calendar-move-hook (list (lambda () (push (calendar-cursor-to-date) seen)))))
      (calendar-forward-week 1)
      (should (equal seen '((12 10 2026)))))))

(ert-deftest romacs-calendar-floater-draws-the-month ()
  "Days sit under their weekday from `calendar-week-start-day'; today, the
selected day and holidays are marked; the footer names the selected day
and its holidays."
  (romacs-calendar-floater-tests--on (12 3 2026)
    (let ((calendar-holidays '((holiday-fixed 12 25 "Christmas"))))
      (dolist (case '((0 9 21) (1 5 17)))
        (pcase-let ((`(,start ,first ,christmas) case))
          (let ((calendar-week-start-day start))
            (when (get-buffer calendar-buffer) (kill-buffer calendar-buffer))
            (calendar)
            (calendar-goto-date '(12 25 2026))
            (should (string-match-p "December 2026" (buffer-string)))
            (should (equal (nth 1 (romacs-calendar-floater-tests--cell '(12 1 2026))) first))
            (pcase-let ((`(,text ,column ,faces) (romacs-calendar-floater-tests--cell '(12 25 2026))))
              (should (equal text (concat " 25" (alist-get 'holiday calendar-floater-glyphs))))
              (should (equal column christmas))
              (should (memq 'calendar-selected faces)))
            (should (memq 'calendar-today (nth 2 (romacs-calendar-floater-tests--cell '(12 3 2026)))))
            (should (string-search "Friday, December 25, 2026" (buffer-string)))
            (should (string-search "Christmas" (buffer-string)))))))))

(ert-deftest romacs-calendar-floater-picks-the-day ()
  "RET closes the floater and gives the selected day to `calendar-pick-function'."
  (romacs-calendar-floater-tests--on (12 3 2026)
    (let* ((picked nil)
           (calendar-pick-function (lambda (date) (setq picked date))))
      (calendar)
      (calendar-forward-day 2)
      (calendar-floater-pick)
      (should (equal picked '(12 5 2026))))))

(ert-deftest romacs-calendar-floater-picks-the-agenda-by-default ()
  "The default pick shows the Org agenda of the day, its diary sexps in."
  (romacs-calendar-floater-tests--on (12 3 2026)
    (let ((org-agenda-files (list romacs-calendar-floater-tests--agenda))
          (org-agenda-window-setup 'current-window)
          (org-agenda-sticky nil)
          (calendar-date-style 'iso))
      (save-window-excursion
        (calendar)
        (calendar-goto-date '(12 15 2026))
        (calendar-floater-pick)
        (should (derived-mode-p 'org-agenda-mode))
        (should (string-search "Conference" (buffer-string)))
        (should (string-search "Mid-month review" (buffer-string)))
        (kill-buffer)))))

(ert-deftest romacs-calendar-org-read-date-moves-the-floater ()
  "Org's date prompt shows the month of its default; its calendar keys
move it, and the answer is the day they reach."
  (romacs-calendar-floater-tests--on (12 3 2026)
    (let ((org-read-date-popup-calendar t)
          (seen nil))
      (cl-letf (((symbol-function 'read-string)
                 (lambda (&rest _)
                   (push (calendar-cursor-to-date) seen)
                   (org-calendar-forward-day)
                   (org-calendar-forward-week)
                   (org-calendar-forward-month)
                   (push (calendar-cursor-to-date) seen)
                   "")))
        (should (equal (org-read-date nil nil nil nil (encode-time 0 0 12 10 12 2026))
                       "2027-01-18"))
        (should (equal (nreverse seen) '((12 10 2026) (1 18 2027))))))))

(ert-deftest romacs-calendar-org-read-date-takes-the-picked-day ()
  "A day picked in the floater is Org's answer."
  (romacs-calendar-floater-tests--on (12 3 2026)
    (let ((org-read-date-popup-calendar t))
      (cl-letf (((symbol-function 'read-string)
                 (lambda (&rest _)
                   (with-current-buffer calendar-buffer
                     (calendar-goto-date '(2 14 2027))
                     (org-calendar-select))
                   "")))
        (should (equal (org-read-date) "2027-02-14"))))))

(ert-deftest romacs-calendar-org-read-date-follows-typed-dates ()
  "The floater shows the date typed text gives, without taking it as the
calendar's answer."
  (romacs-calendar-floater-tests--on (12 3 2026)
    (calendar)
    (let ((org-ans2 nil))
      (org-read-date--follow (decode-time (encode-time 0 0 12 24 12 2026)))
      (should (equal (calendar-cursor-to-date) '(12 24 2026)))
      (should-not org-ans2))))

(ert-deftest romacs-calendar-org-agenda-lists-holidays ()
  "The agenda's holiday command lists the holidays of the month at point
and the months either side."
  (romacs-calendar-floater-tests--on (12 3 2026)
    (let ((org-agenda-files (list romacs-calendar-floater-tests--agenda))
          (org-agenda-window-setup 'current-window)
          (org-agenda-sticky nil)
          (calendar-date-style 'iso)
          (calendar-holidays '((holiday-fixed 12 25 "Christmas") (holiday-fixed 1 1 "New Year's Day")
                               (holiday-fixed 3 1 "Spring"))))
      (save-window-excursion
        (org-agenda-list nil (calendar-absolute-from-gregorian '(12 3 2026)) 1)
        (goto-char (next-single-property-change (point-min) 'day))
        (org-agenda-holidays)
        (with-current-buffer "*Holidays*"
          (should (string-search "December 25" (buffer-string)))
          (should (string-search "New Year's Day" (buffer-string)))
          (should-not (string-search "Spring" (buffer-string)))
          (kill-buffer))
        (kill-buffer)))))

(ert-deftest romacs-calendar-org-icalendar-exports-sexps-by-day ()
  "A sexp entry exports as an all-day event on each day it applies."
  (romacs-calendar-floater-tests--on (12 3 2026)
    (let* ((org-icalendar-sexp-days 60)
           (calendar-date-style 'iso)
           (line (org-icalendar-transcode-diary-sexp "%%(diary-float t 1 -1) Last Monday" "UID" "unused"))
           (stamp (org-icalendar-transcode-diary-sexp "<%%(diary-anniversary 1990 12 3)>" "UID" "Alice turns %d"))
           (newline (org-icalendar-transcode-diary-sexp
                     "<%%(and (equal date '(12 3 2026)) \"Line 1\\nLine 2\")>" "UID" "Fallback")))
      (should (equal (romacs-calendar-floater-tests--fields line "DTSTART;VALUE=DATE") '("20261228" "20270125")))
      (should (equal (romacs-calendar-floater-tests--fields line "UID") '("UID-20261228" "UID-20270125")))
      (should (equal (romacs-calendar-floater-tests--fields line "SUMMARY") '("Last Monday" "Last Monday")))
      (should (equal (romacs-calendar-floater-tests--fields stamp "SUMMARY") '("Alice turns 36")))
      (should (equal (romacs-calendar-floater-tests--fields stamp "DTEND;VALUE=DATE") '("20261204")))
      (should (equal (romacs-calendar-floater-tests--fields newline "SUMMARY") '("Line 1\\nLine 2"))))))

(ert-deftest romacs-calendar-floater-prefix-keys-through-popup ()
  "Prefix bindings (`C-x ]', `C-x [', `g d') run through popup key dispatch;
an unbound completion (`C-x C-f') dismisses the floater and replays all keys."
  (require 'romacs-popup)
  (romacs-calendar-floater-tests--on (12 3 2026)
    (calendar)
    (let* ((home (selected-window))
           (window (split-window home))
           (cal (get-buffer calendar-buffer))
           (romacs-floater--keys-buffer nil)
           (romacs-floater--keys-exit nil)
           (overriding-terminal-local-map overriding-terminal-local-map)
           (hidden nil))
      (set-window-buffer window cal)
      (unwind-protect
          (cl-letf (((symbol-function 'romacs-popup-hide) (lambda (buf) (push buf hidden)))
                    ((symbol-function 'calendar-read-date) (lambda (&rest _) '(5 10 2028))))
            (romacs-popup-take-keys cal #'calendar-floater--keys-ended)
            (let ((unread-command-events (list ?\])))
              (romacs-floater--menu-key (kbd "C-x")))
            (should (equal (calendar-cursor-to-date) '(12 3 2027)))
            (let ((unread-command-events (list ?\[)))
              (romacs-floater--menu-key (kbd "C-x")))
            (should (equal (calendar-cursor-to-date) '(12 3 2026)))
            (let ((unread-command-events (list ?d)))
              (romacs-floater--menu-key (kbd "g")))
            (should (equal (calendar-cursor-to-date) '(5 10 2028)))
            (let ((unread-command-events (list ?\C-f)))
              (romacs-floater--menu-key (kbd "C-x"))
              (should (equal unread-command-events
                             (mapcar (lambda (ev) (cons 'no-record ev)) (listify-key-sequence (kbd "C-x C-f")))))
              (should (equal hidden (list cal)))))
        (when romacs-floater--keys-exit (funcall romacs-floater--keys-exit))
        (delete-window window)))))

(ert-deftest romacs-calendar-org-read-date-follows-unnormalized-relative ()
  "Relative Org date input (like `++1m' on Dec 10, yielding month 13)
normalizes before updating the floater."
  (romacs-calendar-floater-tests--on (12 10 2026)
    (calendar)
    (let* ((def (encode-time 0 0 12 10 12 2026))
           (defdecode (decode-time def))
           (raw (org-read-date-analyze "++1m" def defdecode)))
      (org-read-date--follow raw)
      (should (equal (calendar-cursor-to-date) '(1 10 2027))))))

(ert-deftest romacs-calendar-floater-dismissal-cleans-hooks ()
  "Automatic popup dismissal removes hooks and leaves visibility checks side-effect free."
  (romacs-calendar-floater-tests--on (12 3 2026)
    (add-hook 'minibuffer-setup-hook #'calendar-floater--follow-prompt 90)
    (calendar-floater--keys-ended)
    (should-not (memq #'calendar-floater--follow-prompt minibuffer-setup-hook))
    (when (get-buffer calendar-buffer) (kill-buffer calendar-buffer))
    (should-not (calendar-floater--shown-p))
    (calendar-floater--follow-prompt)
    (should-not (get-buffer calendar-buffer))))

(ert-deftest romacs-calendar-floater-picks-consecutive-dates-when-sticky ()
  "Consecutive RET picks update the agenda even with `org-agenda-sticky' non-nil."
  (romacs-calendar-floater-tests--on (12 3 2026)
    (let ((org-agenda-files (list romacs-calendar-floater-tests--agenda))
          (org-agenda-window-setup 'current-window)
          (org-agenda-sticky t)
          (calendar-date-style 'iso))
      (save-window-excursion
        (unwind-protect
            (progn
              (calendar)
              (calendar-goto-date '(12 15 2026))
              (calendar-floater-pick)
              (should (string-search "Conference" (buffer-string)))
              (calendar)
              (calendar-goto-date '(12 10 2026))
              (calendar-floater-pick)
              (should (string-search "Renew the passport" (buffer-string)))
              (should-not (string-search "Conference" (buffer-string))))
          (when (get-buffer org-agenda-buffer-name)
            (kill-buffer org-agenda-buffer-name)))))))

(ert-deftest romacs-calendar-floater-refreshes-holidays-on-reopen ()
  "Reopening the calendar invalidates the month's cached holidays."
  (romacs-calendar-floater-tests--on (12 3 2026)
    (let ((calendar-holidays nil))
      (calendar)
      (should (equal (car (romacs-calendar-floater-tests--cell '(12 25 2026))) " 25 "))
      (calendar-exit)
      (setq calendar-holidays '((holiday-fixed 12 25 "Christmas")))
      (calendar)
      (should (equal (car (romacs-calendar-floater-tests--cell '(12 25 2026)))
                     (concat " 25" (alist-get 'holiday calendar-floater-glyphs)))))))

(ert-deftest romacs-calendar-icalendar-recurrence-overnight-duration-and-quoted-tzid ()
  "iCalendar reader handles multi-day BYDAY COUNT, YEARLY COUNT=1, overnight
timed events, DURATION, and quoted TZIDs containing colons."
  (require 'icalendar)
  (require 'diary-lib)
  (let ((zone (getenv "TZ"))
        (calendar-date-style 'iso))
    (unwind-protect
        (progn
          (set-time-zone-rule "UTC")
          ;; Multi-weekday COUNT=3: Mon Jan 4, Wed Jan 6, Mon Jan 11 only.
          (let* ((ics (concat "BEGIN:VCALENDAR\nVERSION:2.0\nBEGIN:VEVENT\n"
                              "DTSTART:20270104T090000Z\nDTEND:20270104T100000Z\n"
                              "RRULE:FREQ=WEEKLY;BYDAY=MO,WE;COUNT=3\nSUMMARY:Standup\n"
                              "END:VEVENT\nEND:VCALENDAR\n"))
                 (entry (car (icalendar-entries ics)))
                 (sexp (progn (string-match "\\`%%\\((.*)\\) \\(.*\\)\\'" entry)
                              (match-string 1 entry)))
                 (days (cl-loop for d from 1 to 25
                                when (diary-sexp-entry sexp "Standup" (list 1 d 2027))
                                collect d)))
            (should (equal days '(4 6 11))))
          ;; YEARLY COUNT=1 matches starting year.
          (let* ((ics (concat "BEGIN:VCALENDAR\nVERSION:2.0\nBEGIN:VEVENT\n"
                              "DTSTART;VALUE=DATE:20270104\nDTEND;VALUE=DATE:20270105\n"
                              "RRULE:FREQ=YEARLY;COUNT=1\nSUMMARY:Launch\n"
                              "END:VEVENT\nEND:VCALENDAR\n"))
                 (entry (car (icalendar-entries ics)))
                 (sexp (progn (string-match "\\`%%\\((.*)\\) \\(.*\\)\\'" entry)
                              (match-string 1 entry)))
                 (years (cl-loop for y in '(2026 2027 2028)
                                 when (diary-sexp-entry sexp "Launch" (list 1 4 y))
                                 collect y)))
            (should (equal years '(2027))))
          ;; Overnight timed event and DURATION:PT1H keep times.
          (let* ((ics (concat "BEGIN:VCALENDAR\nVERSION:2.0\n"
                              "BEGIN:VEVENT\nDTSTART:20261208T230000Z\nDTEND:20261209T010000Z\nSUMMARY:Late deploy\nEND:VEVENT\n"
                              "BEGIN:VEVENT\nDTSTART:20261208T100000Z\nDURATION:PT1H\nSUMMARY:Short sync\nEND:VEVENT\n"
                              "END:VCALENDAR\n"))
                 (entries (icalendar-entries ics)))
            (should (equal entries '("2026/12/8 23:00-01:00 Late deploy"
                                     "2026/12/8 10:00-11:00 Short sync"))))
          ;; Quoted TZID with colon imports cleanly.
          (let* ((ics (concat "BEGIN:VCALENDAR\nVERSION:2.0\n"
                              "BEGIN:VTIMEZONE\nTZID:Custom:Office\n"
                              "BEGIN:STANDARD\nDTSTART:19700101T000000\nTZOFFSETFROM:+0200\nTZOFFSETTO:+0200\nEND:STANDARD\n"
                              "END:VTIMEZONE\n"
                              "BEGIN:VEVENT\nDTSTART;TZID=\"Custom:Office\":20261208T100000\n"
                              "DTEND;TZID=\"Custom:Office\":20261208T110000\nSUMMARY:Quoted zone\nEND:VEVENT\n"
                              "END:VCALENDAR\n"))
                 (entries (icalendar-entries ics)))
            (should (equal entries '("2026/12/8 08:00-09:00 Quoted zone")))))
      (set-time-zone-rule zone))))

(provide 'romacs-calendar-floater-tests)

;;; romacs-calendar-floater-tests.el ends here

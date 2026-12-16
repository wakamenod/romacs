//! Turns parked at a wait off the native stack (`park.rs`): resumed in any
//! order, a collection between each step, quit and error at a resume, and a
//! wait in a nested engine still made in place.
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;
#[path = "support/own_test.rs"]
mod own_test;

use romacs_core::{ClaimKey, Step, TurnId, Wait, Woke};
use romacs_vm::Vm;
use std::time::Instant;

fn text(vm: &mut Vm, form: &str) -> String {
    vm.eval_source(form).and_then(romacs_vm::Local::display).unwrap()
}

fn bootstrap(moving: bool, verify: bool, stress: u32) -> Vm {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    vm.set_gc_threads(1);
    vm.set_gc_moving(moving);
    vm.set_gc_verify(verify);
    vm.set_gc_stress(stress);
    text(&mut vm, "(progn (defvar s1-special 'outer) (defvar t-unwound nil))");
    vm
}

/// The host's side of a parked turn's wait: these sleeps watch no
/// descriptor that becomes ready, so it waits out the deadline.
fn host_wait(step: &Step) -> Woke {
    let Step::Waiting(Wait::Poll { fds, deadline }) = step else { panic!("a turn waits on a poll: {step:?}") };
    let end = deadline.expect("a sleep has a deadline");
    std::thread::sleep(end.saturating_duration_since(Instant::now()));
    Woke::Polled(vec![0; fds.len()])
}

/// Resume ID until it ends, a collection before each resume.
fn finish(vm: &mut Vm, id: TurnId, mut step: Step) {
    while step != Step::Done {
        text(vm, "(garbage-collect)");
        step = vm.resume_turn(id, host_wait(&step)).unwrap();
    }
}

#[test]
fn turns_park_at_their_waits_and_resume_in_any_order() {
    for (moving, verify, stress) in [(false, false, 0), (true, true, 0), (true, true, 3), (true, true, 1)] {
        let mut vm = bootstrap(moving, verify, stress);
        let (a, b) = (TurnId(1), TurnId(2));
        let parked_a = vm.run_turn(a, r#"(setq t-a (let ((s1-special 'a) (cell (list 'kept)))
                                                    (sleep-for 0.02)
                                                    (garbage-collect)
                                                    (sleep-for 0.02)
                                                    (list s1-special cell)))"#).unwrap();
        assert!(matches!(parked_a, Step::Waiting(_)), "{parked_a:?}");
        assert_eq!(text(&mut vm, "(progn (garbage-collect) s1-special)"), "outer", "A's binding left with it");
        let parked_b = vm.run_turn(b, "(setq t-b (let ((s1-special 'b)) (sleep-for 0.01) s1-special))").unwrap();
        assert!(matches!(parked_b, Step::Waiting(_)), "{parked_b:?}");
        text(&mut vm, "(garbage-collect)");
        // A first: a lend's stack would have to finish B before A.
        let parked_a = vm.resume_turn(a, host_wait(&parked_a)).unwrap();
        finish(&mut vm, b, parked_b);
        finish(&mut vm, a, parked_a);
        assert_eq!(text(&mut vm, "(list t-a t-b s1-special)"), "((a (kept)) b outer)", "{moving} {verify} {stress}");
        let ended = vm.resume_turn(a, Woke::Polled(Vec::new())).unwrap_err();
        assert!(ended.to_string().contains("no turn waits"), "{ended}");
    }
}

#[test]
fn a_turn_woken_early_parks_again_from_its_continuation() {
    let mut vm = bootstrap(true, true, 0);
    let id = TurnId(5);
    let mut step = vm.run_turn(id, "(setq t-e (progn (sleep-for 2) 'slept))").unwrap();
    // Woken with nothing ready long before its deadline: the wait's next
    // round parks again from the continuation's own activation.
    for _ in 0..3 {
        text(&mut vm, "(garbage-collect)");
        let Step::Waiting(Wait::Poll { fds, .. }) = &step else { panic!("{step:?}") };
        step = vm.resume_turn(id, Woke::Polled(vec![0; fds.len()])).unwrap();
        assert!(matches!(step, Step::Waiting(_)), "{step:?}");
    }
    finish(&mut vm, id, step);
    assert_eq!(text(&mut vm, "t-e"), "slept");
}

#[test]
fn a_turn_parks_through_the_calls_commands_wait_under() {
    let mut vm = bootstrap(true, true, 3);
    text(&mut vm, "(progn (defvar t-hook nil) (add-hook 't-hook (lambda () (sleep-for 0.01))))");
    let id = TurnId(6);
    let step = vm.run_turn(id, r#"(setq t-w (with-timeout (5 'timed-out)
                                  (run-hooks 't-hook)
                                  (mapc (lambda (s) (apply #'sleep-for (list s))) '(0.01 0.01))
                                  (funcall (lambda () (accept-process-output nil 0.01)))
                                  'done))"#).unwrap();
    assert!(matches!(step, Step::Waiting(_)), "{step:?}");
    finish(&mut vm, id, step);
    assert_eq!(text(&mut vm, "t-w"), "done");
}

#[test]
fn a_quit_at_a_parked_wait_unwinds_the_turn() {
    let mut vm = bootstrap(true, true, 0);
    let id = TurnId(7);
    let parked = vm.run_turn(id, r#"(setq t-q (condition-case nil
                                               (unwind-protect (sleep-for 30) (setq t-unwound t))
                                             (quit 'quit)))"#).unwrap();
    assert!(matches!(parked, Step::Waiting(_)), "{parked:?}");
    assert_eq!(vm.resume_turn(id, Woke::Quit).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(list t-q t-unwound quit-flag)"), "(quit t nil)");
}

#[test]
fn an_error_after_a_resume_ends_the_turn_with_it() {
    let mut vm = bootstrap(false, false, 0);
    let id = TurnId(3);
    let parked = vm.run_turn(id, r#"(let ((s1-special 'e)) (sleep-for 0.01) (error "After the wait"))"#).unwrap();
    let mut step = parked;
    let error = loop {
        match vm.resume_turn(id, host_wait(&step)) {
            Ok(next) => step = next,
            Err(error) => break error,
        }
    };
    assert!(error.to_string().contains("After the wait"), "{error}");
    assert!(vm.resume_turn(id, Woke::Claimed(ClaimKey::Buffer(romacs_core::BufferId(1)))).is_err(), "no claims yet");
    assert_eq!(text(&mut vm, "s1-special"), "outer");
    assert!(matches!(vm.run_turn(id, "(sleep-for 0.01)").unwrap(), Step::Waiting(_)), "its id is free again");
}

/// A wait under a nested engine (here a macro's expansion) blocks in place.
#[test]
fn a_wait_in_a_nested_engine_is_made_in_place() {
    let mut vm = bootstrap(false, false, 0);
    text(&mut vm, "(defmacro t-slow-macro () (sleep-for 0.01) ''expanded)");
    let step = vm.run_turn(TurnId(4), "(setq t-n (list (macroexpand '(t-slow-macro)) 'waited))").unwrap();
    assert_eq!(step, Step::Done);
    assert_eq!(text(&mut vm, "t-n"), "((quote expanded) waited)");
}

/// `eval' runs its form as a call of the turn's engine, so a wait in
/// evaluated code parks the turn, its lexical environment and dynamic
/// bindings kept across.
#[test]
fn a_wait_under_eval_parks_the_turn() {
    let mut vm = bootstrap(true, false, 0);
    let id = TurnId(6);
    let step = vm.run_turn(id, "(setq t-v (let ((s1-special 'evaluated)) (eval '(progn (sleep-for 0.01) (list x s1-special)) '((x . 7)))))").unwrap();
    assert!(matches!(step, Step::Waiting(_)), "the wait under eval parked: {step:?}");
    assert_eq!(text(&mut vm, "s1-special"), "outer");
    finish(&mut vm, id, step);
    assert_eq!(text(&mut vm, "t-v"), "(7 evaluated)");
}

/// A turn parked under nested `eval's resumes with their levels as they
/// were: the depth a recursion reaches after the wait is the one it reaches
/// with no wait before it.
#[test]
fn a_resumed_eval_keeps_its_eval_levels() {
    let mut vm = bootstrap(true, false, 0);
    text(&mut vm, "(progn (defun t-deeper (n) (setq t-n n) (t-deeper (1+ n)))
                     (defun t-reach (wait) (when wait (sleep-for 0.01))
                       (let ((max-lisp-eval-depth 200)) (condition-case nil (t-deeper 0) (excessive-lisp-nesting t-n)))))");
    let unparked = text(&mut vm, "(eval '(eval '(t-reach nil) t) t)");
    let id = TurnId(7);
    let step = vm.run_turn(id, "(setq t-r (eval '(eval '(t-reach t) t) t))").unwrap();
    assert!(matches!(step, Step::Waiting(_)), "the wait under eval parked: {step:?}");
    finish(&mut vm, id, step);
    assert_eq!(text(&mut vm, "t-r"), unparked);
}

/// A command's wait parks the command loop's step with it: the step, the
/// command's turn and its hooks are continuations, so the turn resumes into
/// the command and closes after it, `post-command-hook` and all.
#[test]
fn a_command_wait_parks_the_command_loop_step() {
    let mut vm = bootstrap(true, false, 0);
    text(&mut vm, "(progn (defun t-wait () (interactive) (sleep-for 0.01) (setq t-ran 'ran))
                     (global-set-key [f12] 't-wait)
                     (add-hook 'post-command-hook (lambda () (setq t-post this-command)))
                     (setq t-ran nil t-post nil unread-command-events (list 'f12)))");
    let id = TurnId(5);
    let step = vm.run_turn(id, "(setq t-k (romacs--command-loop-step))").unwrap();
    assert!(matches!(step, Step::Waiting(_)), "the command's wait parked the step: {step:?}");
    assert_eq!(text(&mut vm, "(list t-ran t-post)"), "(nil nil)");
    finish(&mut vm, id, step);
    assert_eq!(text(&mut vm, "(list t-ran t-post t-k)"), "(ran t-wait [f12])");
}

/// A host keyboard the test types on between turns.
#[derive(Clone, Default)]
struct Keys(std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<romacs_vm::CommandEvent>>>);

impl Keys {
    fn press(&self, key: romacs_vm::CommandEvent) {
        self.0.lock().unwrap().push_back(key);
    }
}

impl romacs_vm::HostInput for Keys {
    fn top_level_frames(&mut self) -> bool { true }

    fn discard_input(&mut self) { self.0.lock().unwrap().clear(); }

    fn input_pending(&mut self) -> bool { !self.0.lock().unwrap().is_empty() }

    fn redisplay(&mut self, _: romacs_vm::HostFrame<'_>) -> Result<Vec<romacs_vm::WindowEnd>, String> { Ok(Vec::new()) }

    fn next_event(&mut self, _: Option<std::time::Duration>) -> Result<romacs_vm::HostEvent, String> {
        Ok(self.0.lock().unwrap().pop_front().map_or(romacs_vm::HostEvent::Timeout, romacs_vm::HostEvent::Key))
    }
}

/// A host command turn (`Vm::run_command_turn`) parks at its wait with its
/// buffer published busy; a command in another buffer runs meanwhile; C-g
/// in the waiting buffer runs no command and asks the host to quit that
/// turn, which then ends in a quit, its buffer no longer busy.
#[test]
fn a_waiting_command_s_buffer_is_busy_and_its_c_g_quits_it() {
    use romacs_vm::{CommandEvent, CommandStep};
    let mut vm = bootstrap(true, false, 0);
    let signal = std::sync::Arc::new(romacs_vm::QuitSignal::new());
    vm.share_quit_signal(signal.clone());
    vm.set_host_parking(true);

    let keys = Keys::default();
    vm.set_host_input(Some(Box::new(keys.clone())));
    text(&mut vm, "(progn (defun t-wait () (interactive) (sleep-for 30) (setq t-ran 'ran))
                     (defun t-other () (interactive) (setq t-other (buffer-name)))
                     (global-set-key [f12] 't-wait) (global-set-key [f11] 't-other)
                     (setq t-ran nil t-other nil)
                     ;; Reported, not the batch exit (cmd_error_internal).
                     (setq command-error-function #'ignore)
                     (switch-to-buffer (get-buffer-create \"t-A\")))");
    let a = TurnId(1);
    keys.press(CommandEvent::Named("f12".into()));
    assert!(matches!(vm.run_command_turn(a).unwrap(), CommandStep::Waiting(_)), "the command's wait parked it");
    assert_eq!(signal.busy_owners().len(), 1, "its buffer is busy");
    assert_eq!(text(&mut vm, "(condition-case nil (kill-buffer \"t-A\") (error 'refused))"), "nil",
        "a buffer a waiting turn is in is not killed");
    text(&mut vm, "(switch-to-buffer (get-buffer-create \"t-B\"))");
    keys.press(CommandEvent::Named("f11".into()));
    assert!(matches!(vm.run_command_turn(TurnId(2)).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "t-other"), "\"t-B\"");
    text(&mut vm, "(switch-to-buffer \"t-A\")");
    keys.press(CommandEvent::Character(romacs_vm::QUIT_CHAR));
    assert!(matches!(vm.run_command_turn(TurnId(3)).unwrap(), CommandStep::Ended(_)));
    assert_eq!(vm.take_turn_quits(), vec![a]);
    let CommandStep::Ended(outcome) = vm.resume_command_turn(a, Woke::Quit).unwrap() else { panic!("a quit ends it") };
    assert_eq!(outcome.signal.map(|signal| signal.condition).as_deref(), Some("quit"));
    assert_eq!(text(&mut vm, "t-ran"), "nil");
    assert!(signal.busy_owners().is_empty(), "its buffer is free again");
}

/// A host whose command turn waits in buffer A, holding A's claim.
fn waiting_in_a(wait: &str) -> (Vm, Keys, std::sync::Arc<romacs_vm::QuitSignal>) {
    let (mut vm, keys, signal) = host_in_a(wait);
    wait_in_a(&mut vm, &keys);
    (vm, keys, signal)
}

/// F12 in A as turn 1: its command's wait parks it.
fn wait_in_a(vm: &mut Vm, keys: &Keys) {
    use romacs_vm::{CommandEvent, CommandStep};
    keys.press(CommandEvent::Named("f12".into()));
    assert!(matches!(vm.run_command_turn(TurnId(1)).unwrap(), CommandStep::Waiting(Wait::Poll { .. })),
        "the command's wait parked it");
}

/// A host that parks command turns, in buffer A, F12 bound to a command
/// that runs WAIT then inserts "!".
fn host_in_a(wait: &str) -> (Vm, Keys, std::sync::Arc<romacs_vm::QuitSignal>) {
    let mut vm = bootstrap(true, false, 0);
    let signal = std::sync::Arc::new(romacs_vm::QuitSignal::new());
    vm.share_quit_signal(signal.clone());
    vm.set_host_parking(true);
    let keys = Keys::default();
    vm.set_host_input(Some(Box::new(keys.clone())));
    text(&mut vm, &format!("(progn (defun t-wait () (interactive) {wait} (insert \"!\"))
                     (defun t-other () (interactive) (setq t-other (buffer-name)))
                     (global-set-key [f12] 't-wait) (global-set-key [f11] 't-other)
                     (setq t-other nil command-error-function #'ignore)
                     (switch-to-buffer (get-buffer-create \"t-A\"))
                     (insert \"xyz\") (goto-char (point-min)))"));
    (vm, keys, signal)
}

/// Run the next key as turn ID: the claim it waits for, if it parked on one.
fn key_turn(vm: &mut Vm, keys: &Keys, id: u64, key: romacs_vm::CommandEvent) -> Option<ClaimKey> {
    keys.press(key);
    match vm.run_command_turn(TurnId(id)).unwrap() {
        romacs_vm::CommandStep::Waiting(Wait::Claim(buffer @ ClaimKey::Buffer(_))) => Some(buffer),
        romacs_vm::CommandStep::Waiting(wait) => panic!("turn {id} waits on {wait:?}"),
        romacs_vm::CommandStep::Ended(_) => None,
    }
}

/// Letters typed in a waiting command's buffer wait for its claim, queued
/// in the order typed, and land after the command, in that order; a
/// collection between a claim's park and its retry keeps the retried call.
/// A command there that moves point waits too, one that writes nothing of
/// the buffer runs at once.
#[test]
fn keys_in_a_waiting_command_s_buffer_wait_for_its_claim_in_order() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, signal) = waiting_in_a("(sleep-for 0.2)");
    let a = key_turn(&mut vm, &keys, 2, CommandEvent::Character(i64::from(b'a'))).expect("the letter waits for A");
    assert_eq!(key_turn(&mut vm, &keys, 3, CommandEvent::Character(i64::from(b'b'))), Some(a));
    assert_eq!(key_turn(&mut vm, &keys, 4, CommandEvent::Character(6)), Some(a), "C-f moves A's point: it waits");
    assert_eq!(key_turn(&mut vm, &keys, 5, CommandEvent::Named("f11".into())), None, "a command writing nothing runs");
    assert_eq!(text(&mut vm, "(list t-other (buffer-string) (point))"), "(\"t-A\" \"xyz\" 1)", "nothing landed yet");
    assert_eq!(signal.busy_owners().len(), 1, "A is busy while its turns wait");
    std::thread::sleep(std::time::Duration::from_millis(250));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    for next in [2, 3, 4] {
        assert_eq!(vm.take_handed_turns(), vec![(TurnId(next), a)], "the claim goes to the next key in order");
        text(&mut vm, "(garbage-collect)");
        assert!(matches!(vm.resume_command_turn(TurnId(next), Woke::Claimed(a)).unwrap(), CommandStep::Ended(_)));
    }
    assert!(vm.take_handed_turns().is_empty());
    assert_eq!(text(&mut vm, "(list (buffer-string) (point))"), "(\"!abxyz\" 5)");
    assert!(signal.busy_owners().is_empty(), "A is free again");
    assert_eq!(text(&mut vm, "(romacs-turn-claim-throughs)"), "nil", "every write waited");
}

/// KEYS as the characters a host reads.
fn typed(keys: &str) -> Vec<romacs_vm::CommandEvent> {
    keys.bytes().map(|b| romacs_vm::CommandEvent::Character(i64::from(b))).collect()
}

/// Run the queued EVENTS as turn ID: whether it ended (else it parked).
fn events_turn(vm: &mut Vm, keys: &Keys, id: u64, events: Vec<romacs_vm::CommandEvent>) -> bool {
    for event in events { keys.press(event); }
    matches!(vm.run_command_turn(TurnId(id)).unwrap(), romacs_vm::CommandStep::Ended(_))
}

/// A lets B run only at the explicit boundary. The prefix updates shared
/// state and runs past an evaluator poll with B's keys already queued.
#[test]
fn a_command_yields_between_complete_chunks() {
    use romacs_vm::CommandEvent;
    let (mut vm, keys, signal) = host_in_a(
        "(let ((n 0) (s1-special 'inner))
           (insert \"a\")
           (setq t-phase 'partial)
           (while (< n 20000) (setq n (1+ n)))
           (setq t-phase n)
           (setq t-result (list (romacs-yield) n s1-special)))");
    text(&mut vm, "(progn (setq t-b-window (split-window) t-result nil)
                         (set-window-buffer t-b-window (get-buffer-create \"t-B\"))
                         (global-set-key [f11] (lambda () (interactive) (select-window t-b-window))))");
    keys.press(CommandEvent::Named("f12".into()));
    keys.press(CommandEvent::Named("f11".into()));
    keys.press(CommandEvent::Character(i64::from(b'b')));
    let step = step_of(vm.run_command_turn(TurnId(1)).unwrap());
    assert!(matches!(&step, Ok(Wait::Poll { fds, deadline: Some(at) }) if fds.is_empty() && *at <= Instant::now()),
            "yield returns to the host ready to resume: {step:?}");
    assert_eq!(text(&mut vm, "(list t-phase s1-special t-result)"), "(20000 outer nil)");
    assert!(events_turn(&mut vm, &keys, 2, vec![]));
    assert!(events_turn(&mut vm, &keys, 3, vec![]));
    assert_eq!(text(&mut vm, "(list (buffer-name) (buffer-string) t-result)"), "(\"t-B\" \"b\" nil)");
    text(&mut vm, "(garbage-collect)");
    assert_eq!(step_of(vm.resume_command_turn(TurnId(1), Woke::Polled(vec![])).unwrap()), Err(None));
    assert_eq!(text(&mut vm, "(list t-result (eq (selected-window) t-b-window)
                                    (with-current-buffer \"t-A\" (buffer-string)))"),
               "((t 20000 inner) t \"a!xyz\")");
    assert!(signal.busy_owners().is_empty());
}

#[test]
fn a_yield_keeps_the_claim_until_the_last_chunk() {
    let (mut vm, keys, signal) = waiting_in_a(
        "(insert \"a\") (romacs-yield) (insert \"b\") (romacs-yield)");
    let a = key_turn(&mut vm, &keys, 2, romacs_vm::CommandEvent::Character(i64::from(b'x'))).unwrap();
    let next = vm.resume_command_turn(TurnId(1), Woke::Polled(vec![])).unwrap();
    assert!(matches!(next, romacs_vm::CommandStep::Waiting(Wait::Poll { .. })));
    assert!(vm.take_handed_turns().is_empty());
    assert_eq!(text(&mut vm, "(buffer-string)"), "\"abxyz\"");
    assert_eq!(step_of(vm.resume_command_turn(TurnId(1), Woke::Polled(vec![])).unwrap()), Err(None));
    assert_eq!(vm.take_handed_turns(), vec![(TurnId(2), a)]);
    assert_eq!(step_of(vm.resume_command_turn(TurnId(2), Woke::Claimed(a)).unwrap()), Err(None));
    assert_eq!(text(&mut vm, "(buffer-string)"), "\"ab!xxyz\"");
    assert!(signal.busy_owners().is_empty());
}

/// Error reporting drops type-ahead for a failed foreground command.
/// A background failure must leave the selected buffer's input alone.
#[test]
fn a_resumed_error_only_discards_its_own_input() {
    use romacs_vm::CommandEvent;
    for (background, explicit) in [(true, false), (false, false), (true, true)] {
        let (mut vm, keys, _) = waiting_in_a(
            "(romacs-yield) (when t-explicit (discard-input)) (error \"failed\")");
        text(&mut vm, "(setq command-error-function #'command-error-default-function noninteractive nil)");
        text(&mut vm, if explicit { "(setq t-explicit t)" } else { "(setq t-explicit nil)" });
        if background { text(&mut vm, "(switch-to-buffer (get-buffer-create \"t-B\"))"); }
        keys.press(CommandEvent::Character(romacs_vm::QUIT_CHAR));
        keys.press(CommandEvent::Character(i64::from(b'x')));
        let step = vm.resume_command_turn(TurnId(1), Woke::Polled(vec![])).unwrap();
        assert_eq!(step_of(step), Err(Some("error".into())));
        let pending = keys.0.lock().unwrap();
        if background && !explicit {
            assert!(matches!(pending.front(), Some(CommandEvent::Character(romacs_vm::QUIT_CHAR))));
            assert_eq!(pending.len(), 2);
        } else {
            assert!(pending.is_empty());
        }
    }
}

/// Press C-g inside the resumed command, at its explicit input check.
/// The host queues a press for the selected buffer unless interrupt takes it.
struct PressOnCheck {
    signal: std::sync::Arc<romacs_vm::QuitSignal>,
    presses: usize,
    answers: std::sync::mpsc::Sender<bool>,
}

impl romacs_vm::HostInput for PressOnCheck {
    fn input_pending(&mut self) -> bool {
        for _ in 0..std::mem::take(&mut self.presses) {
            self.answers.send(self.signal.interrupt()).unwrap();
        }
        false
    }
    fn redisplay(&mut self, _: romacs_vm::HostFrame<'_>) -> Result<Vec<romacs_vm::WindowEnd>, String> { Ok(Vec::new()) }
    fn next_event(&mut self, _: Option<std::time::Duration>) -> Result<romacs_vm::HostEvent, String> {
        Ok(romacs_vm::HostEvent::Timeout)
    }
}

#[test]
fn a_resumed_command_defers_quit_only_while_another_buffer_is_selected() {
    for force in [false, true] {
        let (mut vm, _, signal) = waiting_in_a(
            "(romacs-yield) (input-pending-p) (romacs-yield) (input-pending-p) (romacs-yield)");
        text(&mut vm, "(switch-to-buffer (get-buffer-create \"t-B\"))");
        let (answers, seen) = std::sync::mpsc::channel();
        vm.set_host_input(Some(Box::new(PressOnCheck { signal: signal.clone(), presses: if force { 2 } else { 1 }, answers: answers.clone() })));
        let step = step_of(vm.resume_command_turn(TurnId(1), Woke::Polled(vec![])).unwrap());
        assert!(!seen.try_recv().unwrap(), "the first press belongs to B");
        if !force {
            assert!(step.is_ok(), "A ran to its next yield: {step:?}");
            text(&mut vm, "(switch-to-buffer \"t-A\")");
            vm.set_host_input(Some(Box::new(PressOnCheck { signal: signal.clone(), presses: 1, answers })));
        }
        let end = if force { step } else { step_of(vm.resume_command_turn(TurnId(1), Woke::Polled(vec![])).unwrap()) };
        assert!(seen.try_recv().unwrap(), "a second press in a stuck slice or a first in A must interrupt");
        assert_eq!(end, Err(Some("quit".into())));
        assert!(signal.busy_owners().is_empty());
    }
}

#[test]
fn a_yield_checks_quit_before_the_next_chunk() {
    let (mut vm, keys, signal) = waiting_in_a(
        "(unwind-protect (progn (insert \"a\") (romacs-yield) (insert \"bad\")) (setq t-cleaned t))");
    assert_eq!(key_turn(&mut vm, &keys, 2, romacs_vm::CommandEvent::Character(7)), None);
    assert_eq!(vm.take_turn_quits(), vec![TurnId(1)]);
    assert_eq!(step_of(vm.resume_command_turn(TurnId(1), Woke::Quit).unwrap()), Err(Some("quit".into())));
    assert_eq!(text(&mut vm, "(list t-cleaned (buffer-string) quit-flag)"), "(t \"axyz\" nil)");
    assert!(signal.busy_owners().is_empty());
}

#[test]
fn a_yield_stops_at_terminal_close_before_another_edit() {
    let (mut vm, _, signal) = waiting_in_a(
        "(unwind-protect (progn (romacs-yield) (insert \"bad\")) (setq t-cleaned t))");
    signal.close_terminal();
    // Closing also stops the command's error report. The quit reaches the host.
    let stopped = vm.resume_command_turn(TurnId(1), Woke::Polled(vec![]));
    assert_eq!(stopped.err().as_deref(), Some("(quit)"));
    assert_eq!(text(&mut vm, "(list t-cleaned (buffer-string))"), "(t \"xyz\")");
    assert!(signal.busy_owners().is_empty());
}

#[test]
fn a_yield_without_a_parkable_turn_returns_nil() {
    let (mut vm, keys, _) = host_in_a(
        "(setq t-result (list (save-window-excursion (romacs-yield)) (let ((inhibit-quit t)) (romacs-yield))))");
    assert_eq!(text(&mut vm, "(romacs-yield)"), "nil");
    text(&mut vm, "(defun romacs-turn-end (_kind _outcome) (setq t-at-end (romacs-yield)))");
    assert_eq!(key_step(&mut vm, &keys, 1, "f12"), Err(None));
    assert_eq!(text(&mut vm, "(list t-result t-at-end)"), "((nil nil) nil)");
}

/// In A (left as `waiting_in_a' leaves it, its wait over): M-! RET of a
/// child's wait parks after its read exited, the caller's window selected
/// again and the minibuffer no longer its claim.
fn shell_command_parked_in_a() -> (Vm, Keys, String) {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = waiting_in_a("(sleep-for 0.01)");
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    let window = text(&mut vm, "(selected-window)");
    let mut m_bang = vec![CommandEvent::Character((1 << 27) | i64::from(b'!'))];
    m_bang.extend(typed("sleep 2\r"));
    assert!(!events_turn(&mut vm, &keys, 10, m_bang), "the shell command parks at its child's wait");
    (vm, keys, window)
}

/// M-! parks after its prompt as the user left the frame: the caller's
/// window selected, no minibuffer active, and the minibuffer buffer its read
/// used not held (a write there goes through uncounted).
#[test]
fn a_shell_command_parks_after_its_read_with_the_caller_s_window_selected() {
    let (mut vm, _keys, window) = shell_command_parked_in_a();
    assert_eq!(text(&mut vm, "(list (selected-window) (minibuffer-depth) (buffer-name))"), format!("({window} 0 \"t-A\")"));
    text(&mut vm, "(with-current-buffer \" *Minibuf-1*\" (insert \"q\"))");
    assert_eq!(text(&mut vm, "(romacs-turn-claim-throughs)"), "nil", "the minibuffer is free again");
}

/// Prompts beside a parked shell command run to their end: M-: and C-x b
/// read in the minibuffer its read left, and the frame keeps the window
/// selected that the user sees.
#[test]
fn prompts_beside_a_parked_shell_command_run_and_leave_the_window_selected() {
    use romacs_vm::CommandEvent;
    let (mut vm, keys, window) = shell_command_parked_in_a();
    let mut m_colon = vec![CommandEvent::Character((1 << 27) | i64::from(b':'))];
    m_colon.extend(typed("(setq t-other 'evaluated)\r"));
    assert!(events_turn(&mut vm, &keys, 11, m_colon), "M-: ends");
    let mut c_x_b = vec![CommandEvent::Character(24)];
    c_x_b.extend(typed("bt-B\r"));
    assert!(events_turn(&mut vm, &keys, 12, c_x_b), "C-x b ends");
    assert_eq!(text(&mut vm, "(list t-other (buffer-name) (minibuffer-depth) (selected-window))"),
        format!("(evaluated \"t-B\" 0 {window})"));
    assert_eq!(text(&mut vm, "(assq 'minibuffer (romacs-turn-blocks))"), "nil", "nothing waited in a minibuffer");
}

/// A wait inside an active minibuffer does not park its turn: it blocks in
/// place, counted at `minibuffer', and the prompt still reads its answer.
#[test]
fn a_wait_inside_an_active_minibuffer_blocks_in_place() {
    use romacs_vm::CommandEvent;
    let (mut vm, keys, _) = waiting_in_a("(sleep-for 0.01)");
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), romacs_vm::CommandStep::Ended(_)));
    let window = text(&mut vm, "(selected-window)");
    text(&mut vm, "(add-hook 'minibuffer-setup-hook (lambda () (sleep-for 0.05)))");
    let mut m_colon = vec![CommandEvent::Character((1 << 27) | i64::from(b':'))];
    m_colon.extend(typed("(setq t-other 'read)\r"));
    assert!(events_turn(&mut vm, &keys, 2, m_colon), "the prompt's turn ends without parking");
    assert_eq!(text(&mut vm, "(list t-other (selected-window) (assq 'minibuffer (romacs-turn-blocks)))"),
        format!("(read {window} (minibuffer . 1))"));
}

/// A wait under `save-window-excursion' does not park its turn (Sol's
/// R2-02 probe): it blocks in place, counted at `window-excursion', so its
/// restore never undoes the windows a later command makes.
#[test]
fn a_wait_under_save_window_excursion_blocks_in_place() {
    excursion_blocks_in_place("(save-window-excursion (split-window) (sleep-for 0.05))");
}

/// The same for bundled Lisp that waits under one: `format-encode-run-method'
/// running a shell filter (Sol's format probe).
#[test]
fn a_formatter_s_shell_filter_under_its_excursion_blocks_in_place() {
    excursion_blocks_in_place("(let ((b (current-buffer))) (with-temp-buffer (insert \"q\") (format-encode-run-method \"sleep 0.05; cat\" (point-min) (point-max) b)))");
}

fn excursion_blocks_in_place(wait: &str) {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = host_in_a(wait);
    text(&mut vm, "(setq t-b-window (split-window))");
    keys.press(CommandEvent::Named("f12".into()));
    let step = vm.run_command_turn(TurnId(1)).unwrap();
    // The user's next command splits B and goes to the new window.
    text(&mut vm, "(progn (setq t-c-window (split-window t-b-window)) (select-window t-c-window))");
    let parked = matches!(step, CommandStep::Waiting(_));
    assert!(matches!(polled_until(&mut vm, 1, step, |_| false), CommandStep::Ended(_)), "the command ends");
    assert_eq!(text(&mut vm, "(list (window-live-p t-c-window) (eq (selected-window) t-c-window) (numberp (cdr (assq 'window-excursion (romacs-turn-blocks)))))"),
        "(t t t)", "parked: {parked}");
}

/// A turn takes its own fallback blocks once (`(romacs-turn-blocks t)`),
/// which a usage log charges to the command ending; every turn's stay.
#[test]
fn a_turn_takes_its_own_blocks_once() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = host_in_a("(save-window-excursion (sleep-for 0.01)) (setq t-taken (list (romacs-turn-blocks t) (romacs-turn-blocks t)))");
    keys.press(CommandEvent::Named("f12".into()));
    assert!(matches!(vm.run_command_turn(TurnId(1)).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "(list t-taken (assq 'window-excursion (romacs-turn-blocks)))"),
        "((((window-excursion . 1)) nil) (window-excursion . 1))");
}

/// The selection another turn makes while one is parked is the user's: the
/// parked turn resumes under it and parks again at its next wait.
#[test]
fn a_turn_resumed_under_another_turn_s_selection_parks_again() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = waiting_in_a("(sleep-for 0.05) (sleep-for 0.05)");
    text(&mut vm, "(progn (split-window) (global-set-key [f10] 'other-window))");
    assert!(events_turn(&mut vm, &keys, 2, vec![CommandEvent::Named("f10".into())]), "C-x o's turn ends");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Waiting(Wait::Poll { .. })),
        "the second sleep parks");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "(assq 'minibuffer (romacs-turn-blocks))"), "nil");
}

/// A work buffer a parked turn handed back to the pool is the next user's:
/// another turn's `with-work-buffer' runs at once.
#[test]
fn a_work_buffer_a_parked_turn_released_is_free() {
    use romacs_vm::CommandEvent;
    let (mut vm, keys, _) = waiting_in_a("(require 'subr-x) (with-work-buffer (insert \"x\")) (sleep-for 0.3)");
    text(&mut vm, "(global-set-key [f9] (lambda () (interactive) (with-work-buffer (insert \"y\")) (setq t-other 'worked)))");
    assert!(events_turn(&mut vm, &keys, 2, vec![CommandEvent::Named("f9".into())]), "the second user does not wait");
    assert_eq!(text(&mut vm, "t-other"), "worked");
}

/// A shell child printing a line once a turn waits for it, then staying
/// alive, writing into BUFFER by FILTER (none: the default insertion), as
/// `t-proc'.
fn echo_process(vm: &mut Vm, buffer: &str, filter: &str) {
    text(vm, &format!("(progn (setq t-proc (start-process \"s\" (get-buffer-create {buffer:?}) \"sh\" \"-c\" \"sleep 0.3; echo x; exec sleep 30\")) {filter})"));
}

/// A Lisp filter inserting at the end of its process's buffer.
const LISP_FILTER: &str = "(set-process-filter t-proc (lambda (p s) (with-current-buffer (process-buffer p) (goto-char (point-max)) (insert s))))";

/// Run turn ID on from STEP, its polls answered as the host would, until
/// DONE holds after a step or the turn no longer waits on a poll.
fn polled_until(vm: &mut Vm, id: u64, mut step: romacs_vm::CommandStep, mut done: impl FnMut(&mut Vm) -> bool) -> romacs_vm::CommandStep {
    for _ in 0..100 {
        let romacs_vm::CommandStep::Waiting(Wait::Poll { fds, .. }) = &step else { return step };
        if done(vm) { return step; }
        std::thread::sleep(std::time::Duration::from_millis(20));
        let polled = romacs_vm::poll_now(fds).unwrap();
        step = vm.resume_command_turn(TurnId(id), Woke::Polled(polled)).unwrap();
    }
    step
}

/// A turn that took a process's output into its buffer, by FILTER, then
/// parked: the filter's write claimed nothing for it (D3), so a key typed
/// in that buffer runs.
fn output_received_then_parked(filter: &str) {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = waiting_in_a("(sleep-for 0.01)");
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    echo_process(&mut vm, "t-C", filter);
    text(&mut vm, "(global-set-key [f8] (lambda () (interactive) (while (not (accept-process-output t-proc 0.1))) (sleep-for 30)))");
    keys.press(CommandEvent::Named("f8".into()));
    let step = vm.run_command_turn(TurnId(10)).unwrap();
    let step = polled_until(&mut vm, 10, step, |vm| text(vm, "(with-current-buffer \"t-C\" (buffer-size))") != "0");
    assert!(matches!(step, CommandStep::Waiting(Wait::Poll { .. })), "the turn parked after its output: {step:?}");
    assert_eq!(text(&mut vm, "(with-current-buffer \"t-C\" (buffer-string))"), "\"x\\n\"");
    text(&mut vm, "(switch-to-buffer \"t-C\")");
    assert!(events_turn(&mut vm, &keys, 11, typed("z")), "the key in t-C does not wait");
    assert!(text(&mut vm, "(buffer-string)").contains('z'), "the key landed");
    assert_eq!(text(&mut vm, "(romacs-turn-waits)"), "((10 . poll))", "only the parked turn waits, on its poll");
    text(&mut vm, "(delete-process t-proc)");
}

#[test]
fn a_buffer_a_turn_s_process_output_went_into_stays_free() {
    output_received_then_parked("");
}

#[test]
fn a_buffer_a_turn_s_lisp_filter_wrote_stays_free() {
    output_received_then_parked(LISP_FILTER);
}

/// A turn whose process ended, its sentinel writing the process buffer,
/// then parked: the sentinel's write claimed nothing for it (D3), so a key
/// typed in that buffer runs.
#[test]
fn a_buffer_a_turn_s_sentinel_wrote_stays_free() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = waiting_in_a("(sleep-for 0.01)");
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    text(&mut vm, "(progn (setq t-proc (start-process \"s\" (get-buffer-create \"t-C\") \"sh\" \"-c\" \"sleep 0.3; exit 0\"))
                         (set-process-filter t-proc #'ignore)
                         (global-set-key [f8] (lambda () (interactive)
                                                (while (process-live-p t-proc) (accept-process-output t-proc 0.05))
                                                (accept-process-output nil 0.05) (sleep-for 30))))");
    keys.press(CommandEvent::Named("f8".into()));
    let step = vm.run_command_turn(TurnId(10)).unwrap();
    let step = polled_until(&mut vm, 10, step, |vm| text(vm, "(with-current-buffer \"t-C\" (buffer-size))") != "0");
    assert!(matches!(step, CommandStep::Waiting(Wait::Poll { .. })), "the turn parked after its sentinel: {step:?}");
    assert!(text(&mut vm, "(with-current-buffer \"t-C\" (buffer-string))").contains("finished"), "the sentinel wrote t-C");
    text(&mut vm, "(switch-to-buffer \"t-C\")");
    assert!(events_turn(&mut vm, &keys, 11, typed("z")), "the key in t-C does not wait");
    assert!(text(&mut vm, "(buffer-string)").contains('z'), "the key landed");
    assert_eq!(text(&mut vm, "(romacs-turn-waits)"), "((10 . poll))", "only the parked turn waits, on its poll");
}

/// A filter running in one turn writes a buffer a parked turn holds: the
/// write goes through, counted (D3), and the turn runs on to its end.
fn filter_writes_a_held_buffer(filter: &str) {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _signal) = waiting_in_a("(sleep-for 30)");
    echo_process(&mut vm, "t-A", filter);
    text(&mut vm, "(global-set-key [f8] (lambda () (interactive) (while (not (accept-process-output t-proc 0.1))) (setq t-other 'read)))");
    keys.press(CommandEvent::Named("f8".into()));
    let step = vm.run_command_turn(TurnId(2)).unwrap();
    let step = polled_until(&mut vm, 2, step, |_| false);
    let state = text(&mut vm, "(list t-other (with-current-buffer \"t-A\" (buffer-string)) (romacs-turn-claim-throughs) (romacs-turn-waits) (process-status t-proc) (romacs-turn-blocks))");
    assert!(matches!(step, CommandStep::Ended(_)), "the reading turn does not wait on A: {step:?} {state}");
    assert_eq!(text(&mut vm, "(list t-other (with-current-buffer \"t-A\" (buffer-string)))"), "(read \"xyzx\\n\")");
    let throughs = text(&mut vm, "(romacs-turn-claim-throughs)");
    assert!(throughs.contains("(text . 1)"), "the filter's write counted: {throughs}");
    text(&mut vm, "(delete-process t-proc)");
}

#[test]
fn process_output_into_a_held_buffer_goes_through_counted() {
    filter_writes_a_held_buffer("");
}

#[test]
fn a_lisp_filter_writing_a_held_buffer_goes_through_counted() {
    filter_writes_a_held_buffer(LISP_FILTER);
}

/// A command that parks, runs on and parks again keeps its buffer busy, and
/// the mark's age, from its first park until it ends.
#[test]
fn a_command_parked_again_stays_marked_from_its_first_park() {
    use romacs_vm::CommandStep;
    let (mut vm, _keys, signal) = waiting_in_a("(dotimes (_ 3) (sleep-for 0.05))");
    let first = romacs_display_protocol::frame_time::EventTime::from_observed_instant(Instant::now());
    let mut parks = 1;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(60));
        let now = romacs_display_protocol::frame_time::EventTime::from_observed_instant(Instant::now());
        let age = now.saturating_since(signal.busy_marks(now).first().expect("marked while parked").since);
        assert!(age >= now.saturating_since(first), "parked {parks} times: aged from the first park, {age:?}");
        assert_eq!(signal.busy_owners().len(), 1);
        match vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap() {
            CommandStep::Waiting(_) => parks += 1,
            CommandStep::Ended(_) => break,
        }
    }
    assert!(parks >= 3, "it parked again: {parks}");
    assert!(signal.busy_owners().is_empty() && signal.busy_marks(romacs_display_protocol::frame_time::EventTime::from_observed_instant(Instant::now())).is_empty(), "ended: unmarked");
}

/// Run KEY as turn ID: what it waits on, or its end's signal (None, none).
fn key_step(vm: &mut Vm, keys: &Keys, id: u64, key: &str) -> Result<Wait, Option<String>> {
    keys.press(romacs_vm::CommandEvent::Named(key.into()));
    step_of(vm.run_command_turn(TurnId(id)).unwrap())
}

fn step_of(step: romacs_vm::CommandStep) -> Result<Wait, Option<String>> {
    match step {
        romacs_vm::CommandStep::Waiting(wait) => Ok(wait),
        romacs_vm::CommandStep::Ended(outcome) => Err(outcome.signal.map(|signal| signal.condition)),
    }
}

/// Turn ID resumed past its poll's deadline: what it waits on next, or its
/// end's signal.
fn polled(vm: &mut Vm, id: u64) -> Result<Wait, Option<String>> {
    std::thread::sleep(std::time::Duration::from_millis(120));
    step_of(vm.resume_command_turn(TurnId(id), Woke::Polled(Vec::new())).unwrap())
}

/// Turn ID woken with the buffer it was handed.
fn handed(vm: &mut Vm, id: u64) -> Result<Wait, Option<String>> {
    let [(turn, buffer)] = vm.take_handed_turns()[..] else { panic!("one turn handed a buffer") };
    assert_eq!(turn, TurnId(id), "the handed turn");
    step_of(vm.resume_command_turn(turn, Woke::Claimed(buffer)).unwrap())
}

/// Keys F1..F3 bound to commands, each writing its first buffer, waiting
/// 0.1 s if it naps, then writing its second, and noting its end in
/// `t-ends'.
fn crossing_writers(vm: &mut Vm, writers: &[(&str, &str, &str, bool)]) {
    text(vm, "(progn (setq t-ends nil) (dolist (b '(\"t-P\" \"t-Q\" \"t-R\")) (get-buffer-create b)))");
    for (key, first, second, naps) in writers {
        let nap = if *naps { "(sleep-for 0.1)" } else { "" };
        text(vm, &format!("(global-set-key [{key}] (lambda () (interactive)
                             (with-current-buffer {first:?} (insert {key:?}))
                             {nap}
                             (with-current-buffer {second:?} (insert {key:?}))
                             (push '{key} t-ends)))"));
    }
}

/// Two commands each writing the buffer the other holds (Sol's probe): the
/// younger signals `buffer-lock-cycle', its claims go as it unwinds, and
/// the older finishes.
#[test]
fn turns_waiting_on_each_other_s_buffers_end_the_younger_with_a_cycle() {
    let (mut vm, keys, _signal) = host_in_a("(sleep-for 0)");
    crossing_writers(&mut vm, &[("f1", "t-P", "t-Q", true), ("f2", "t-Q", "t-P", false)]);
    assert!(matches!(key_step(&mut vm, &keys, 1, "f1"), Ok(Wait::Poll { .. })), "the older holds P and sleeps");
    let p = match key_step(&mut vm, &keys, 2, "f2") { Ok(Wait::Claim(p @ ClaimKey::Buffer(_))) => p, other => panic!("{other:?}") };
    let q = match polled(&mut vm, 1) { Ok(Wait::Claim(q @ ClaimKey::Buffer(_))) => q, other => panic!("the older waits for Q: {other:?}") };
    assert_ne!(p, q);
    assert_eq!(handed(&mut vm, 2), Err(Some("buffer-lock-cycle".into())), "the younger is woken to signal");
    assert_eq!(handed(&mut vm, 1), Err(None), "the older gets Q and finishes");
    assert!(vm.take_handed_turns().is_empty());
    assert_eq!(text(&mut vm, "(list t-ends (with-current-buffer \"t-P\" (buffer-string)) (with-current-buffer \"t-Q\" (buffer-string)))"),
        "((f1) \"f1\" \"f2f1\")");
}

/// Three commands in a ring, the youngest closing it: it signals in place,
/// and the others finish in turn.
#[test]
fn the_youngest_closing_a_three_turn_cycle_signals_in_place() {
    let (mut vm, keys, _signal) = host_in_a("(sleep-for 0)");
    crossing_writers(&mut vm, &[("f1", "t-P", "t-Q", true), ("f2", "t-Q", "t-R", true), ("f3", "t-R", "t-P", true)]);
    for (id, key) in [(1, "f1"), (2, "f2"), (3, "f3")] {
        assert!(matches!(key_step(&mut vm, &keys, id, key), Ok(Wait::Poll { .. })), "{key} holds its first buffer");
    }
    assert!(matches!(polled(&mut vm, 1), Ok(Wait::Claim(ClaimKey::Buffer(_)))), "1 waits for Q, held by 2");
    assert!(matches!(polled(&mut vm, 2), Ok(Wait::Claim(ClaimKey::Buffer(_)))), "2 waits for R, held by 3");
    assert_eq!(polled(&mut vm, 3), Err(Some("buffer-lock-cycle".into())), "3 would wait for P: it closes the ring");
    assert_eq!(handed(&mut vm, 2), Err(None));
    assert_eq!(handed(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, "t-ends"), "(f1 f2)");
}

/// A host in A with a second window, on B: `t-a-window' and `t-b-window'.
fn two_windows(wait: &str) -> (Vm, Keys) {
    let (mut vm, keys, _signal) = host_in_a(wait);
    text(&mut vm, "(progn (setq t-a-window (selected-window) t-b-window (split-window))
                         (set-window-buffer t-b-window (get-buffer-create \"t-B\")))");
    wait_in_a(&mut vm, &keys);
    // The user goes to B while A's command waits.
    text(&mut vm, "(select-window t-b-window)");
    (vm, keys)
}

/// A command resumed after the user went to another window runs in its
/// own (Sol's probe): its `delete-window' deletes A's pane, not B's.
#[test]
fn a_resumed_command_runs_in_its_own_window() {
    let (mut vm, _keys) = two_windows("(sleep-for 0.05) (setq t-sel (list (buffer-name) (eq (selected-window) t-a-window))) (delete-window (selected-window))");
    assert_eq!(polled(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, "(list t-sel (window-live-p t-a-window) (window-live-p t-b-window) (eq (selected-window) t-b-window))"),
        "((\"t-A\" t) nil t t)");
}

/// A resumed command that ends without selecting another window leaves the
/// user's window selected, and `buffer-list' as it was.
#[test]
fn the_user_s_window_stays_selected_after_a_resumed_command() {
    let (mut vm, _keys) = two_windows("(sleep-for 0.05)");
    let buffers = text(&mut vm, "(mapcar #'buffer-name (buffer-list))");
    assert_eq!(polled(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, "(list (eq (selected-window) t-b-window) (with-current-buffer \"t-A\" (buffer-string)))"), "(t \"!xyz\")");
    assert_eq!(text(&mut vm, "(mapcar #'buffer-name (buffer-list))"), buffers);
}

/// A resumed command that selects a window itself (`pop-to-buffer') leaves
/// it selected: its result wins, as GNU's command's does.
#[test]
fn a_resumed_command_s_own_selection_stands() {
    let (mut vm, _keys) = two_windows("(sleep-for 0.05) (pop-to-buffer \"t-C\")");
    // Meanwhile the user shows C in a third window, which `pop-to-buffer' reuses.
    text(&mut vm, "(progn (setq t-c-window (split-window t-b-window)) (set-window-buffer t-c-window (get-buffer-create \"t-C\")))");
    assert_eq!(polled(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, "(list (eq (selected-window) t-c-window) (buffer-name (window-buffer (selected-window))))"),
        "(t \"t-C\")", "the window it selected, not the user's");
}

/// A command whose window was deleted while it waited, none other showing
/// its buffer (Sol's R2-01 probe), signals before it runs on: its
/// `delete-window' never reaches the user's pane, and it unwinds.
#[test]
fn a_resumed_command_whose_window_went_signals_and_spares_the_user_s() {
    window_went_signals("(sleep-for 0.05)");
}

/// The same for each kind of wait: process output, a child, and a wait
/// under `inhibit-quit'.
#[test]
fn a_command_whose_window_went_signals_from_any_wait() {
    window_went_signals("(accept-process-output (start-process \"t-p\" nil \"sh\" \"-c\" \"sleep 0.3\") 0.05)");
    window_went_signals("(call-process \"sh\" nil nil nil \"-c\" \"sleep 0.05\")");
    window_went_signals("(let ((inhibit-quit t)) (sleep-for 0.05))");
}

fn window_went_signals(wait: &str) {
    let (mut vm, _keys) = two_windows(&format!("(unwind-protect (progn {wait} (delete-window (selected-window))) (setq t-unwound t))"));
    text(&mut vm, "(progn (setq t-c-window (split-window t-b-window)) (delete-window t-a-window))");
    let step = vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(120));
    assert_eq!(step_of(polled_until(&mut vm, 1, step, |_| false)), Err(Some("error".into())), "{wait}");
    assert_eq!(text(&mut vm, "(list (window-live-p t-b-window) (window-live-p t-c-window) (eq (selected-window) t-b-window) t-unwound (with-current-buffer \"t-A\" (buffer-string)))"),
        "(t t t t \"xyz\")");
}

/// A command whose window went runs in another showing its buffer.
#[test]
fn a_resumed_command_whose_window_went_runs_where_its_buffer_shows() {
    let (mut vm, _keys) = two_windows("(sleep-for 0.05) (setq t-sel (eq (selected-window) t-c-window))");
    text(&mut vm, "(progn (setq t-c-window (split-window t-b-window)) (set-window-buffer t-c-window \"t-A\") (delete-window t-a-window))");
    assert_eq!(polled(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, "(list t-sel (eq (selected-window) t-b-window))"), "(t t)");
}

/// The user's own window never stands in for a command's deleted one, even
/// showing the command's buffer.
#[test]
fn the_user_s_window_never_stands_in_for_a_command_s() {
    let (mut vm, _keys) = two_windows("(sleep-for 0.05) (delete-window (selected-window))");
    text(&mut vm, "(progn (setq t-c-window (split-window t-b-window)) (set-window-buffer t-b-window \"t-A\") (delete-window t-a-window))");
    assert_eq!(polled(&mut vm, 1), Err(Some("error".into())));
    assert_eq!(text(&mut vm, "(list (window-live-p t-b-window) (window-live-p t-c-window) (eq (selected-window) t-b-window))"), "(t t t)");
}

/// A command whose frame was deleted while it waited (Sol's frame probe)
/// signals: its `delete-other-windows' never reaches the user's frame.
#[test]
fn a_resumed_command_whose_frame_went_signals() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _signal) = host_in_a("(sleep-for 0.05) (delete-other-windows)");
    text(&mut vm, "(progn (setq t-b-window (selected-window)) (set-window-buffer t-b-window (get-buffer-create \"t-B\"))
                         (setq t-c-window (split-window t-b-window))
                         (setq t-frame (romacs--create-frame `((parent-frame . ,(selected-frame)) (width . 30) (height . 8)))) (select-frame t-frame) (switch-to-buffer \"t-A\"))");
    keys.press(CommandEvent::Named("f12".into()));
    assert!(matches!(vm.run_command_turn(TurnId(1)).unwrap(), CommandStep::Waiting(Wait::Poll { .. })));
    text(&mut vm, "(progn (select-window t-b-window) (delete-frame t-frame))");
    assert_eq!(polled(&mut vm, 1), Err(Some("error".into())));
    assert_eq!(text(&mut vm, "(list (window-live-p t-b-window) (window-live-p t-c-window) (eq (selected-window) t-b-window))"), "(t t t)");
}

/// A write queued on a buffer whose `kill-buffer' waits in its query
/// function (Sol's R2-03 probe): the kill, its hooks done, sees the writer
/// waiting there and declines, and the write lands in that buffer, never
/// the one current after it.
#[test]
fn a_kill_whose_query_waited_spares_a_buffer_a_writer_waits_in() {
    let (mut vm, keys, _) = host_in_a("(add-hook 'kill-buffer-query-functions (lambda () (sleep-for 0.05) t) nil t)
                                       (setq t-killed (kill-buffer (current-buffer)))");
    text(&mut vm, "(progn (setq t-b-window (split-window)) (set-window-buffer t-b-window (get-buffer-create \"t-B\"))
                         (setq t-killed 'unset)
                         (global-set-key [f10] (lambda () (interactive) (with-current-buffer \"t-A\" (insert \"W\")))))");
    wait_in_a(&mut vm, &keys);
    text(&mut vm, "(select-window t-b-window)");
    assert!(matches!(key_step(&mut vm, &keys, 2, "f10"), Ok(Wait::Claim(ClaimKey::Buffer(_)))), "the write waits for the kill's turn");
    assert_eq!(polled(&mut vm, 1), Err(None), "the kill ends");
    assert_eq!(handed(&mut vm, 2), Err(None), "the write ends");
    assert_eq!(text(&mut vm, "(list t-killed (buffer-live-p (get-buffer \"t-A\")) (with-current-buffer \"t-A\" (buffer-string)) (with-current-buffer \"t-B\" (buffer-string)))"),
        "(nil t \"!Wxyz\" \"\")");
}

/// The same when the kill waits later, in its indirect buffer's query
/// function: a writer queued on the base meanwhile keeps it alive, and its
/// write lands there or nowhere, never in the buffer current after.
#[test]
fn a_kill_waiting_in_an_indirect_query_spares_a_base_a_writer_waits_in() {
    let (mut vm, keys, _) = host_in_a("(setq t-killed (kill-buffer (current-buffer)))");
    text(&mut vm, "(progn (with-current-buffer (make-indirect-buffer \"t-A\" \"t-I\")
                           (add-hook 'kill-buffer-query-functions (lambda () (sleep-for 0.05) t) nil t))
                         (setq t-b-window (split-window)) (set-window-buffer t-b-window (get-buffer-create \"t-B\"))
                         (setq t-killed 'unset)
                         (global-set-key [f10] (lambda () (interactive) (with-current-buffer \"t-A\" (insert \"W\")))))");
    wait_in_a(&mut vm, &keys);
    text(&mut vm, "(select-window t-b-window)");
    let queued = key_step(&mut vm, &keys, 2, "f10");
    assert!(matches!(queued, Ok(Wait::Claim(ClaimKey::Buffer(_)))), "the write waits for the kill's turn: {queued:?}");
    assert_eq!(polled(&mut vm, 1), Err(None), "the kill ends");
    assert_eq!(handed(&mut vm, 2), Err(None), "the write ends");
    assert_eq!(text(&mut vm, "(list t-killed (buffer-live-p (get-buffer \"t-A\")) (and (string-search \"W\" (with-current-buffer \"t-A\" (buffer-string))) t) (with-current-buffer \"t-B\" (buffer-string)))"),
        "(nil t t \"\")");
}

/// C-g in the buffer quits the command holding it, not the keys queued
/// behind it, which then run (GNU's `cmd_error' keeps type-ahead); a
/// queued key quit leaves the queue.
#[test]
fn a_quit_ends_the_holder_and_a_quit_queued_key_leaves_the_queue() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _signal) = waiting_in_a("(sleep-for 30)");
    let a = key_turn(&mut vm, &keys, 2, CommandEvent::Character(i64::from(b'a'))).unwrap();
    assert_eq!(key_turn(&mut vm, &keys, 3, CommandEvent::Character(i64::from(b'b'))), Some(a));
    let CommandStep::Ended(outcome) = vm.resume_command_turn(TurnId(2), Woke::Quit).unwrap() else { panic!("a quit ends it") };
    assert_eq!(outcome.signal.map(|signal| signal.condition).as_deref(), Some("quit"));
    assert_eq!(key_turn(&mut vm, &keys, 4, CommandEvent::Character(romacs_vm::QUIT_CHAR)), None);
    assert_eq!(vm.take_turn_quits(), vec![TurnId(1)], "C-g goes to the command holding A");
    let CommandStep::Ended(outcome) = vm.resume_command_turn(TurnId(1), Woke::Quit).unwrap() else { panic!("a quit ends it") };
    assert_eq!(outcome.signal.map(|signal| signal.condition).as_deref(), Some("quit"));
    assert_eq!(vm.take_handed_turns(), vec![(TurnId(3), a)], "the quit key left the queue");
    assert!(matches!(vm.resume_command_turn(TurnId(3), Woke::Claimed(a)).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "(buffer-string)"), "\"bxyz\"");
}

/// A write into a held buffer from outside any host turn cannot wait: it
/// goes through, counted by its site.
#[test]
fn a_write_outside_the_turns_goes_through_and_is_counted() {
    let (mut vm, _keys, _signal) = waiting_in_a("(sleep-for 30)");
    text(&mut vm, "(with-current-buffer \"t-A\" (insert \"n\") (goto-char (point-max)))");
    assert_eq!(text(&mut vm, "(romacs-turn-claim-throughs)"), "((point . 1) (text . 1))");
    assert_eq!(text(&mut vm, "(with-current-buffer \"t-A\" (buffer-string))"), "\"nxyz\"");
}

/// Each ripe timer runs as a host turn of its own: one that writes a buffer
/// a waiting command holds waits for it, and the next ripe timer runs
/// meanwhile; none ripe, none runs.
#[test]
fn a_timer_turn_writing_a_held_buffer_waits_for_it() {
    use romacs_vm::CommandStep;
    let (mut vm, _keys, _signal) = waiting_in_a("(sleep-for 0.2)");
    text(&mut vm, "(progn (setq t-timer nil)
                     (run-at-time 0 nil (lambda () (with-current-buffer \"t-A\" (insert \"T\"))))
                     (run-at-time 0 nil (lambda () (setq t-timer 'ran))))");
    let Some(Step::Waiting(Wait::Claim(a @ ClaimKey::Buffer(_)))) = vm.run_timer_turn(TurnId(10)).unwrap() else { panic!("the write waits for A") };
    assert_eq!(vm.run_timer_turn(TurnId(11)).unwrap(), Some(Step::Done), "the next timer runs meanwhile");
    assert_eq!(vm.run_timer_turn(TurnId(12)).unwrap(), None, "none is ripe");
    assert_eq!(text(&mut vm, "(list t-timer (with-current-buffer \"t-A\" (buffer-string)))"), "(ran \"xyz\")");
    std::thread::sleep(std::time::Duration::from_millis(250));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    assert_eq!(vm.take_handed_turns(), vec![(TurnId(10), a)]);
    assert_eq!(vm.resume_turn(TurnId(10), Woke::Claimed(a)).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(with-current-buffer \"t-A\" (buffer-string))"), "\"!Txyz\"");
}

/// A redisplay's window change functions run as a host turn: a hook that
/// writes a buffer a waiting command holds waits for it, and runs once.
#[test]
fn a_window_change_hook_writing_a_held_buffer_waits_for_it() {
    use romacs_vm::CommandStep;
    let (mut vm, _keys, _signal) = waiting_in_a("(sleep-for 0.2)");
    assert!(vm.run_redisplay_turn(TurnId(9)).unwrap().is_none(), "nothing due waits");
    text(&mut vm, "(progn (add-hook 'window-configuration-change-hook
                            (lambda () (with-current-buffer \"t-A\" (insert \"W\"))))
                          (split-window))");
    let Some(Wait::Claim(a @ ClaimKey::Buffer(_))) = vm.run_redisplay_turn(TurnId(10)).unwrap() else { panic!("the hook's write waits for A") };
    assert!(vm.run_redisplay_turn(TurnId(11)).unwrap().is_none(), "the change is seen: the hook runs once");
    std::thread::sleep(std::time::Duration::from_millis(250));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    assert_eq!(vm.take_handed_turns(), vec![(TurnId(10), a)]);
    assert_eq!(vm.resume_turn(TurnId(10), Woke::Claimed(a)).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(with-current-buffer \"t-A\" (buffer-string))"), "\"!Wxyz\"");
}

/// notmuch-hello's shape: a command erases a buffer and redraws it around a
/// wait; a redraw of the same buffer typed during the wait waits
/// for the command's claim, so the buffer holds one copy.
#[test]
fn a_redraw_during_a_parked_wait_leaves_one_copy() {
    use romacs_vm::{CommandEvent, CommandStep};
    let mut vm = bootstrap(true, false, 0);
    vm.share_quit_signal(std::sync::Arc::new(romacs_vm::QuitSignal::new()));
    vm.set_host_parking(true);
    let keys = Keys::default();
    vm.set_host_input(Some(Box::new(keys.clone())));
    text(&mut vm, r#"(progn
      (setq t-events nil command-error-function #'ignore)
      (global-set-key [f8] (lambda () (interactive)
        (with-current-buffer (get-buffer-create "t-hello")
          (erase-buffer)
          (insert "Welcome. You have ")
          (insert (progn (sleep-for 0.2) "7 messages.\n"))
          (insert "searches\n"))
        (push 'waiter t-events)))
      (global-set-key [f10] (lambda () (interactive)
        (with-current-buffer (get-buffer-create "t-hello")
          (erase-buffer)
          (insert "Welcome. You have 7 messages.\nsearches\n"))
        (push 'redraw t-events))))"#);
    keys.press(CommandEvent::Named("f8".into()));
    let mut step = vm.run_command_turn(TurnId(1)).unwrap();
    assert!(matches!(step, CommandStep::Waiting(Wait::Poll { .. })), "the command's wait parked it");
    let hello = key_turn(&mut vm, &keys, 2, CommandEvent::Named("f10".into())).expect("the redraw waits for the buffer");
    while let CommandStep::Waiting(wait) = &step {
        let woke = host_wait(&Step::Waiting(wait.clone()));
        step = vm.resume_command_turn(TurnId(1), woke).unwrap();
    }
    assert!(matches!(step, CommandStep::Ended(_)));
    assert_eq!(vm.take_handed_turns(), vec![(TurnId(2), hello)]);
    assert!(matches!(vm.resume_command_turn(TurnId(2), Woke::Claimed(hello)).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, r#"(list t-events (with-current-buffer "t-hello" (buffer-string)))"#),
        r#"((redraw waiter) "Welcome. You have 7 messages.\nsearches\n")"#);
}

/// A host whose reads wait out their timeout when no key is queued, as a
/// real keyboard does.
#[derive(Clone, Default)]
struct Patient(std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<romacs_vm::CommandEvent>>>);

impl romacs_vm::HostInput for Patient {
    fn input_pending(&mut self) -> bool { !self.0.lock().unwrap().is_empty() }

    fn redisplay(&mut self, _: romacs_vm::HostFrame<'_>) -> Result<Vec<romacs_vm::WindowEnd>, String> { Ok(Vec::new()) }

    fn next_event(&mut self, timeout: Option<std::time::Duration>) -> Result<romacs_vm::HostEvent, String> {
        if let Some(key) = self.0.lock().unwrap().pop_front() { return Ok(romacs_vm::HostEvent::Key(key)); }
        std::thread::sleep(timeout.unwrap_or(std::time::Duration::from_millis(50)));
        Ok(romacs_vm::HostEvent::Timeout)
    }
}

/// A read inside a command turn cannot park: it blocks in place, counted by
/// site (a timed read, as `sit-for' makes), and a waiting turn whose wait ends under
/// it stays buried until the host resumes it, the time counted; a turn the
/// host resumes as its wait ends was buried for none of it.
#[test]
fn a_turn_ready_under_a_blocked_read_counts_its_burial() {
    use romacs_vm::{CommandEvent, CommandStep};
    let mut vm = bootstrap(true, false, 0);
    vm.share_quit_signal(std::sync::Arc::new(romacs_vm::QuitSignal::new()));
    vm.set_host_parking(true);
    let keys = Patient::default();
    vm.set_host_input(Some(Box::new(keys.clone())));
    text(&mut vm, "(progn (setq command-error-function #'ignore)
                     (global-set-key [f12] (lambda () (interactive) (sleep-for 0.1)))
                     (global-set-key [f11] (lambda () (interactive) (read-event nil nil 0.4))))");
    let press = |vm: &mut Vm, id, key: &str| {
        keys.0.lock().unwrap().push_back(CommandEvent::Named(key.into()));
        vm.run_command_turn(TurnId(id)).unwrap()
    };
    let CommandStep::Waiting(Wait::Poll { deadline: Some(end), .. }) = press(&mut vm, 1, "f12") else { panic!("the sleep parks") };
    std::thread::sleep(end.saturating_duration_since(Instant::now()));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "(car (romacs-turn-buried))"), "0", "resumed as its wait ended: not buried");

    assert!(matches!(press(&mut vm, 2, "f12"), CommandStep::Waiting(_)));
    assert!(matches!(press(&mut vm, 3, "f11"), CommandStep::Ended(_)), "the timed read blocked in place");
    assert!(matches!(vm.resume_command_turn(TurnId(2), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "(assq 'read-timed (romacs-turn-blocks))"), "(read-timed . 1)");
    assert_eq!(text(&mut vm, "(let ((b (romacs-turn-buried))) (list (car b) (< 0.2 (nth 1 b) 0.6)))"), "(1 t)",
        "ready at 0.1 s, resumed after the 0.4 s read");
}

/// Turn ID's command, parked at WAIT on `t-cat' with cat's answer ready:
/// the host's idle round (`romacs--process-idle') leaves that answer to the
/// turn, which its resume reads, while it still reads another process's
/// output. Before, the idle round took it and the turn waited on.
fn a_parked_turn_reads_its_own_process(wait: &str) {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = host_in_a("nil");
    text(&mut vm, &format!("(progn (setq t-got nil t-echoed nil)
        (setq t-cat (make-process :name \"cat\" :command '(\"cat\") :noquery t :connection-type 'pipe
                                  :filter (lambda (_ s) (setq t-got (concat t-got s)))))
        (setq t-echo (make-process :name \"echo\" :command '(\"sh\" \"-c\" \"read l; echo $l; exec sleep 30\")
                                   :noquery t :connection-type 'pipe :filter (lambda (_ s) (setq t-echoed s))))
        (global-set-key [f8] (lambda () (interactive)
                               (process-send-string t-cat \"hello\\n\")
                               (while (not t-got) {wait})
                               (setq t-other 'answered))))"));
    keys.press(CommandEvent::Named("f8".into()));
    let CommandStep::Waiting(Wait::Poll { fds, .. }) = vm.run_command_turn(TurnId(2)).unwrap() else { panic!("the command parks at its wait") };
    let ready = |fds: &[(i32, i16)]| romacs_vm::poll_now(fds).unwrap().iter().any(|&events| events != 0);
    for _ in 0..250 {
        if ready(&fds) { break; }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    text(&mut vm, "(process-send-string t-echo \"other\\n\")");
    for _ in 0..250 {
        if text(&mut vm, "(progn (while (romacs--process-idle)) t-echoed)") != "nil" { break; }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(text(&mut vm, "(list t-got t-echoed)"), "(nil \"other\\n\")", "the idle round read only the other process");
    assert!(ready(&fds), "cat's answer still wakes the turn: {fds:?}");
    let polled = romacs_vm::poll_now(&fds).unwrap();
    let step = vm.resume_command_turn(TurnId(2), Woke::Polled(polled)).unwrap();
    assert!(matches!(step, CommandStep::Ended(_)), "the resumed turn read its answer: {step:?}");
    assert_eq!(text(&mut vm, "(list t-got t-other)"), "(\"hello\\n\" answered)");
    text(&mut vm, "(progn (delete-process t-cat) (delete-process t-echo))");
}

/// A command's send to a peer that reads nothing parks at the send's wait:
/// the VM goes on, and the host's idle rounds leave the send's queue to it
/// even once the peer reads (romacs#427), so the peer's answer to the
/// whole send reaches no filter before the send returns (romacs#426).
/// Before, the parked turn took its send's binding with it, and an idle
/// round wrote the queue and ran the answer's filter.
#[test]
fn a_parked_send_keeps_its_queue_from_the_idle_rounds() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = host_in_a("nil");
    let gate = std::env::temp_dir().join(format!("romacs-parked-send-{}", std::process::id()));
    let _ = std::fs::remove_file(&gate);
    text(&mut vm, &format!("(progn (setq t-said nil t-heard 'unsent)
        (setq t-peer (make-process :name \"peer\" :connection-type 'pipe :noquery t :coding 'no-conversion
                       :command '(\"sh\" \"-c\" \"while [ ! -e {gate} ]; do sleep 0.02; done; head -c 1048576 >/dev/null; echo answer; exec sleep 30\")
                       :filter (lambda (_ s) (setq t-said (concat t-said s)))))
        (global-set-key [f8] (lambda () (interactive)
                               (process-send-string t-peer (make-string 1048576 ?z))
                               (setq t-heard t-said))))", gate = gate.display()));
    keys.press(CommandEvent::Named("f8".into()));
    let CommandStep::Waiting(Wait::Poll { mut fds, .. }) = vm.run_command_turn(TurnId(2)).unwrap() else { panic!("the send parks") };
    assert_eq!(text(&mut vm, "(list (+ 1 2) t-heard)"), "(3 unsent)", "the VM runs on while the send waits");
    let unsent = text(&mut vm, "(romacs-process-unsent-bytes t-peer)");
    std::fs::write(&gate, "").unwrap();
    let end = Instant::now() + std::time::Duration::from_millis(500);
    while Instant::now() < end {
        text(&mut vm, "(romacs--process-idle)");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(text(&mut vm, "(list t-said (romacs-process-unsent-bytes t-peer))"), format!("(nil {unsent})"), "an idle round wrote the send's queue");
    let deadline = Instant::now() + std::time::Duration::from_secs(20);
    loop {
        assert!(Instant::now() < deadline, "the send never ended");
        let polled = romacs_vm::poll_now(&fds).unwrap();
        if polled.iter().all(|&events| events == 0) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        match vm.resume_command_turn(TurnId(2), Woke::Polled(polled)).unwrap() {
            CommandStep::Ended(_) => break,
            CommandStep::Waiting(Wait::Poll { fds: next, .. }) => fds = next,
            CommandStep::Waiting(wait) => panic!("the send waits on {wait:?}"),
        }
    }
    assert_eq!(text(&mut vm, "t-heard"), "nil", "the answer came inside the send");
    text(&mut vm, "(while (not t-said) (accept-process-output t-peer 1))");
    assert_eq!(text(&mut vm, "(prog1 t-said (delete-process t-peer))"), r#""answer\n""#);
    let _ = std::fs::remove_file(&gate);
}

#[test]
fn a_parked_wait_on_just_its_process_keeps_its_output() {
    a_parked_turn_reads_its_own_process("(accept-process-output t-cat nil nil t)");
}

#[test]
fn a_parked_wait_naming_its_process_keeps_its_output() {
    a_parked_turn_reads_its_own_process("(accept-process-output t-cat 30)");
}

/// Only named, parked waits share a process wake. The host samples both
/// before either runs, then resumes them one at a time in either order.
#[test]
fn parked_turns_share_one_process_wake() {
    shared_wake(false);
}

#[test]
fn a_shared_wake_wins_over_unrelated_output_in_the_same_poll() {
    shared_wake(true);
}

fn shared_wake(competing: bool) {
    let mut vm = bootstrap(true, false, 0);
    text(&mut vm, r#"(setq t-got nil t-cat
        (make-process :name "shared" :command '("cat") :connection-type 'pipe
                      :noquery t :filter (lambda (_ s) (push s t-got))))"#);
    if competing {
        text(&mut vm, r#"(setq process-prioritize-lower-fds t t-other
            (make-process :name "other" :command '("cat") :connection-type 'pipe :noquery t))"#);
    }
    let (a, b, c) = (TurnId(1), TurnId(2), TurnId(3));
    let park = |vm: &mut Vm, id, form| {
        let Step::Waiting(Wait::Poll { fds, .. }) = vm.run_turn(id, form).unwrap() else { panic!("expected poll") };
        fds
    };
    let first = park(&mut vm, a, "(setq t-a (accept-process-output t-cat))");
    let second = park(&mut vm, b, "(setq t-b (accept-process-output t-cat nil nil t))");
    park(&mut vm, c, "(setq t-c (condition-case nil (accept-process-output t-cat) (quit 'quit)))");
    text(&mut vm, r#"(process-send-string t-cat "x")"#);
    let end = Instant::now() + std::time::Duration::from_secs(5);
    while romacs_vm::poll_now(&first).unwrap().iter().all(|&ev| ev == 0) {
        assert!(Instant::now() < end, "cat failed to echo");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(vm.run_turn(TurnId(4), "(progn (romacs--process-idle)
        (setq t-direct (romacs--proc-select t-cat t 0.01))
        (accept-process-output t-cat 0)
        (save-window-excursion (accept-process-output t-cat 0.01)))").unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(list t-direct t-got)"), "(nil nil)");
    if competing {
        text(&mut vm, r#"(process-send-string t-other "y")"#);
        while romacs_vm::poll_now(&first).unwrap().iter().filter(|&&ev| ev != 0).count() < 2 {
            assert!(Instant::now() < end, "both pipes should be readable");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    let wakes = [(a, first), (b, second)].map(|(id, fds)| (id, romacs_vm::poll_now(&fds).unwrap()));
    for (id, events) in wakes {
        assert!(events.iter().any(|&ev| ev != 0), "turn {id:?} missed the wake");
        assert_eq!(vm.resume_turn(id, Woke::Polled(events)).unwrap(), Step::Done);
    }
    assert_eq!(vm.resume_turn(c, Woke::Quit).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(list t-a t-b t-c t-got)"), r#"(t t quit ("x"))"#);
    if competing { text(&mut vm, "(delete-process t-other)"); }
    text(&mut vm, "(delete-process t-cat)");
}

/// A shell line that waits, at most 30 s, for the file PATH.
fn gate(path: &std::path::Path) -> String {
    format!("i=0; while [ ! -e '{}' ] && [ $i -lt 3000 ]; do sleep 0.01; i=$((i+1)); done; ", path.display())
}

/// Wait, at most 20 s, for the file PATH a child writes.
fn await_file(path: &std::path::Path) {
    let end = Instant::now() + std::time::Duration::from_secs(20);
    while !path.exists() {
        assert!(Instant::now() < end, "{} never came", path.display());
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Whether child PID has exited: a zombie, or reaped.
fn exited(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_or(true, |stat| stat.rsplit(')').next().is_some_and(|rest| rest.trim_start().starts_with('Z')))
}

/// Run the host's idle rounds until the form DONE is non-nil, at most 20 s.
fn idle_until(vm: &mut Vm, done: &str) {
    let end = Instant::now() + std::time::Duration::from_secs(20);
    loop {
        text(vm, "(let ((n 0)) (while (and (romacs--process-idle) (< (setq n (1+ n)) 100))))");
        if text(vm, done) != "nil" { return; }
        assert!(Instant::now() < end, "never: {done}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// As in sql-redirect-one, the command owns the redirect buffer while
/// accepting output from any process. As in jsonrpc-request, the callback
/// exits the waiting command's catch. The idle pass must not steal it.
#[test]
fn an_unnamed_accept_runs_the_filter_that_completes_its_command() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = host_in_a("(erase-buffer)
        (setq t-reply (catch 'answer (accept-process-output nil 10) 'missed))");
    let dir = tempfile::tempdir().unwrap();
    let script = format!("{}printf reply; : > '{}'; exec sleep 15",
        gate(&dir.path().join("send")), dir.path().join("ready").display());
    text(&mut vm, &format!(r#"(setq t-p (make-process :name "p" :connection-type 'pipe :noquery t
        :command (list "sh" "-c" {script:?}) :sentinel #'ignore
        :filter (lambda (_ bytes)
                  (with-current-buffer "t-A" (insert bytes))
                  (throw 'answer 'received))))"#));
    keys.press(CommandEvent::Named("f12".into()));
    let CommandStep::Waiting(Wait::Poll { fds, .. }) = vm.run_command_turn(TurnId(1)).unwrap() else { panic!("no wait") };
    std::fs::write(dir.path().join("send"), "").unwrap();
    await_file(&dir.path().join("ready"));
    let pass = vm.run_process_turn(TurnId(2)).unwrap();
    assert!(pass.is_none(), "the idle pass took the command's output: {pass:?}");
    // The host watches the turn's own poll separately. Its idle set must
    // not keep waking for a reply the idle pass cannot consume.
    let idle = vm.process_wait_fds();
    assert!(romacs_vm::poll_now(&idle).unwrap().iter().all(|&event| event == 0), "idle woke on {idle:?}");
    let polled = romacs_vm::poll_now(&fds).unwrap();
    assert!(polled.iter().any(|&event| event != 0));
    let end = vm.resume_command_turn(TurnId(1), Woke::Polled(polled)).unwrap();
    assert!(matches!(end, CommandStep::Ended(_)), "{end:?}");
    assert_eq!(text(&mut vm, "(list t-reply (buffer-string) (romacs-turn-claim-throughs))"), r#"(received "reply!" nil)"#);
    text(&mut vm, "(delete-process t-p)");
}

/// The reply was already read by a user filter when the command began
/// waiting for it. Never queue that filter behind the command that needs
/// its result. Like an explicit pump, this path reports the conflict.
#[test]
fn an_already_read_reply_cannot_wait_on_its_consumer() {
    use romacs_vm::{CommandEvent, CommandStep};
    let dir = tempfile::tempdir().unwrap();
    let release = dir.path().join("release");
    let (mut vm, keys, _) = host_in_a(&format!(r#"
        (erase-buffer)
        (call-process "sh" nil nil nil "-c" {:?})
        (while (not t-done) (accept-process-output nil 1))"#, gate(&release)));
    keys.press(CommandEvent::Named("f12".into()));
    let step = vm.run_command_turn(TurnId(1)).unwrap();
    assert!(matches!(step, CommandStep::Waiting(Wait::Poll { .. })));
    let script = format!("printf reply; : > '{}'; exec sleep 15", dir.path().join("ready").display());
    text(&mut vm, &format!(r#"(setq t-done nil t-p
        (make-process :name "p" :connection-type 'pipe :noquery t
            :command (list "sh" "-c" {script:?}) :sentinel #'ignore
            :filter (lambda (_ bytes)
                      (with-current-buffer "t-A" (insert bytes))
                      (setq t-done t))))"#));
    await_file(&dir.path().join("ready"));
    let pass = vm.run_process_turn(TurnId(2)).unwrap();
    std::fs::write(release, "").unwrap();
    assert_eq!(pass, Some(Step::Done), "the callback cannot depend on the command");
    assert_eq!(text(&mut vm, "(list t-done (romacs-turn-claim-throughs))"), "(t ((process-turn . 1)))");
    assert!(matches!(polled_until(&mut vm, 1, step, |_| false), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "(buffer-string)"), "\"reply!\"");
    text(&mut vm, "(delete-process t-p)");
}

fn waiting_callback(vm: &mut Vm, id: TurnId) -> Step {
    let end = Instant::now() + std::time::Duration::from_secs(10);
    loop {
        // The GUI wraps the idle pass in run_non_command.
        vm.enter_non_command_busy();
        let pass = vm.run_process_turn(id).unwrap();
        vm.leave_busy();
        if let Some(step @ Step::Waiting(_)) = pass { break step; }
        assert!(Instant::now() < end, "the sentinel never waited");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// C-g targets the owner of the edit, runs its cleanup, and leaves
/// the queued keys in order.
fn quit_sentinel(bindings: &str, batches: &[usize]) {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = host_in_a("nil");
    text(&mut vm, &format!(r#"(make-process :name "p" :connection-type 'pipe :noquery t
        :command '("sh" "-c" "exit 0")
        :sentinel (lambda (_ _)
                    (with-current-buffer "t-A"
                      (erase-buffer)
                      (let {bindings}
                        (unwind-protect (progn (sleep-for 30) (insert "oops"))
                          (insert "clean"))))))"#));
    let id = TurnId(1);
    let _ = waiting_callback(&mut vm, id);
    let claim = key_turn(&mut vm, &keys, 2, CommandEvent::Character(i64::from(b'z'))).unwrap();
    for (i, &presses) in batches.iter().enumerate() {
        for _ in 0..presses {
            assert_eq!(key_turn(&mut vm, &keys, 3, CommandEvent::Character(romacs_vm::QUIT_CHAR)), None);
        }
        assert_eq!(vm.take_turn_quits(), vec![id]);
        if i + 1 == batches.len() { break; }
        assert!(matches!(vm.resume_turn(id, Woke::Quit).unwrap(), Step::Waiting(Wait::Poll { .. })));
        assert!(vm.take_handed_turns().is_empty());
        assert_eq!(text(&mut vm, "quit-flag"), "nil");
    }
    // The host reports the uncaught quit in the echo area.
    assert_eq!(vm.resume_turn(id, Woke::Quit).unwrap_err(), "(quit)");
    assert_eq!(vm.take_handed_turns(), vec![(TurnId(2), claim)]);
    assert!(matches!(vm.resume_command_turn(TurnId(2), Woke::Claimed(claim)).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "(list (buffer-string) quit-flag (process-list))"), r#"("cleanz" nil nil)"#);
}

#[test]
fn quitting_a_background_sentinel_releases_its_edit() {
    quit_sentinel("((inhibit-quit nil))", &[1]);
}

#[test]
fn quitting_a_background_sentinel_breaks_inhibition_on_the_third_press() {
    quit_sentinel("()", &[1, 1, 1]);
    quit_sentinel("()", &[3]);
}

/// A background callback that has started editing owns its destination
/// through the wait. Keys there resume in input order after its last edit.
#[test]
fn a_process_turn_holds_the_buffer_it_is_rewriting() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = host_in_a("nil");
    text(&mut vm, r#"(make-process :name "p" :connection-type 'pipe :noquery t
        :command '("sh" "-c" "exit 0")
        :sentinel (lambda (_ _)
                    (with-current-buffer "t-A"
                      (erase-buffer)
                      (sleep-for 0.02)
                      (insert "done"))))"#);
    let id = TurnId(1);
    let wait = waiting_callback(&mut vm, id);
    assert_eq!(text(&mut vm, "(buffer-string)"), "\"\"");
    let key = |byte: u8| CommandEvent::Character(i64::from(byte));
    let claim = key_turn(&mut vm, &keys, 2, key(b'a')).expect("the sentinel holds its buffer");
    assert_eq!(key_turn(&mut vm, &keys, 3, key(b'b')), Some(claim));
    finish(&mut vm, id, wait);
    for turn in [TurnId(2), TurnId(3)] {
        assert_eq!(vm.take_handed_turns(), vec![(turn, claim)]);
        assert!(matches!(vm.resume_command_turn(turn, Woke::Claimed(claim)).unwrap(), CommandStep::Ended(_)));
    }
    assert_eq!(text(&mut vm, "(buffer-string)"), "\"doneab\"");
    assert_eq!(text(&mut vm, "(romacs-turn-claim-throughs)"), "nil");
}

/// The first filter is in a synchronous child that cannot read the
/// second chunk. Incidental delivery must leave both that chunk and the
/// exit notification to it, without holding up another process.
#[test]
fn a_parked_filter_keeps_its_next_chunk_and_exit_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| dir.path().join(name);
    let mut vm = bootstrap(true, true, 0);
    vm.set_host_parking(true);
    let script = format!("printf one; : > '{}'; {}printf two", file("ready").display(), gate(&file("more")));
    let hold = gate(&file("release"));
    text(&mut vm, &format!(r#"(progn (setq t-log nil t-other nil)
        (setq t-p (make-process :name "p" :connection-type 'pipe :noquery t
            :command (list "sh" "-c" {script:?})
            :filter (lambda (_ bytes)
                      (push bytes t-log)
                      (when (equal bytes "one")
                        (call-process "sh" nil nil nil "-c" {hold:?})
                        (push 'returned t-log)))
            :sentinel (lambda (_ event) (push event t-log)))))"#));
    await_file(&file("ready"));
    let id = TurnId(1);
    let first = vm.run_process_turn(id).unwrap().expect("P has output");
    assert!(matches!(first, Step::Waiting(Wait::Poll { .. })), "{first:?}");
    assert_eq!(text(&mut vm, "t-log"), r#"("one")"#);
    std::fs::write(file("more"), "").unwrap();
    let pid = text(&mut vm, "(process-id t-p)");
    let end = Instant::now() + std::time::Duration::from_secs(20);
    while !exited(&pid) {
        assert!(Instant::now() < end, "P never exited");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    text(&mut vm, r#"(progn (garbage-collect)
        (make-process :name "q" :connection-type 'pipe :noquery t :command '("sh" "-c" "printf independent")
            :filter (lambda (_ bytes) (setq t-other bytes)) :sentinel #'ignore))"#);
    idle_until(&mut vm, "t-other");
    assert_eq!(text(&mut vm, "t-other"), r#""independent""#);
    assert_eq!(text(&mut vm, "t-log"), r#"("one")"#);
    std::fs::write(file("release"), "").unwrap();
    run_out(&mut vm, id, first);
    idle_until(&mut vm, "(not (process-list))");
    assert_eq!(text(&mut vm, "(reverse t-log)"), r#"("one" returned "two" "finished\n")"#);
}

/// Command A parks in `call-process', holding t-A, while P, a process
/// whose default filter writes t-A, prints and exits. GNU's call-process
/// reads only its own child (callproc.c), so no filter or sentinel runs
/// under it: neither the host's idle round nor another turn's unnamed
/// `accept-process-output' puts P's output or status into t-A, though both
/// run Q's Lisp filter into an unrelated buffer meanwhile. Once A ends,
/// P's output lands, then its sentinel runs. FAST picks the default
/// filter's quiet insertion or its Lisp path.
fn held_through_call_process(fast: bool, redirect: Option<&str>) {
    use romacs_vm::{CommandEvent, CommandStep};
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| dir.path().join(name);
    let a_script = gate(&file("a-go"));
    let (mut vm, keys, _) = host_in_a(&format!(
        "(setq t-before (point-max)) (call-process \"sh\" nil nil nil \"-c\" {a_script:?}) (setq t-after (point-max))"));
    let p_script = format!("{}echo out; : > '{}'; exit 0", gate(&file("p-go")), file("p-ack").display());
    let q_script = format!("{}printf q1; : > '{}'; {}printf q2; : > '{}'; exec sleep 30",
        gate(&file("q-go1")), file("q-ack1").display(), gate(&file("q-go2")), file("q-ack2").display());
    text(&mut vm, &format!("(progn (setq fast-read-process-output {} t-log nil t-before nil t-after nil)
        (setq t-p (make-process :name \"p\" :buffer \"t-A\" :command (list \"sh\" \"-c\" {p_script:?})
                                :connection-type 'pipe :noquery t
                                :sentinel (lambda (_ e) (push (cons e (with-current-buffer \"t-A\" (buffer-string))) t-log))))
        (setq t-q (make-process :name \"q\" :buffer (get-buffer-create \"t-Q\") :command (list \"sh\" \"-c\" {q_script:?})
                                :connection-type 'pipe :noquery t :sentinel #'ignore
                                :filter (lambda (p s) (with-current-buffer (process-buffer p) (goto-char (point-max)) (insert s))))))",
        if fast { "t" } else { "nil" }));
    keys.press(CommandEvent::Named("f12".into()));
    let parked = vm.run_command_turn(TurnId(1)).unwrap();
    assert!(matches!(parked, CommandStep::Waiting(Wait::Poll { .. })), "A parks in call-process");
    let held = "(list (with-current-buffer \"t-A\" (point-max)) (with-current-buffer \"t-A\" (buffer-string)) t-log)";
    let untouched = r#"(4 "xyz" nil)"#;

    // P's output is in its pipe and P has exited before anything reads.
    std::fs::write(file("p-go"), "").unwrap();
    await_file(&file("p-ack"));
    let pid = text(&mut vm, "(process-id t-p)");
    let end = Instant::now() + std::time::Duration::from_secs(20);
    while !exited(&pid) {
        assert!(Instant::now() < end, "P never exited");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    // The host's idle round: Q's output goes through, P's waits.
    std::fs::write(file("q-go1"), "").unwrap();
    await_file(&file("q-ack1"));
    idle_until(&mut vm, "(string-search \"q1\" (with-current-buffer \"t-Q\" (buffer-string)))");
    assert_eq!(text(&mut vm, held), untouched, "the idle round left t-A to A: {}", text(&mut vm, "(romacs-turn-claim-throughs)"));

    // Another turn's unnamed wait: the same.
    std::fs::write(file("q-go2"), "").unwrap();
    await_file(&file("q-ack2"));
    let mut step = vm.run_turn(TurnId(20), "(while (not (string-search \"q2\" (with-current-buffer \"t-Q\" (buffer-string)))) (accept-process-output nil 0.05))").unwrap();
    let end = Instant::now() + std::time::Duration::from_secs(20);
    while let Step::Waiting(Wait::Poll { fds: waited, .. }) = &step {
        assert!(Instant::now() < end, "the unnamed wait never read Q");
        let polled = romacs_vm::poll_now(waited).unwrap();
        if polled.iter().all(|&events| events == 0) { std::thread::sleep(std::time::Duration::from_millis(5)); }
        step = vm.resume_turn(TurnId(20), Woke::Polled(polled)).unwrap();
    }
    assert_eq!(step, Step::Done);
    assert_eq!(text(&mut vm, "(with-current-buffer \"t-Q\" (buffer-string))"), r#""q1q2""#);
    assert_eq!(text(&mut vm, held), untouched, "the unnamed wait left t-A to A: {}", text(&mut vm, "(romacs-turn-claim-throughs)"));

    if let Some(redirect) = redirect {
        assert_eq!(text(&mut vm, "(romacs--proc-ticks-pending)"), "nil");
        text(&mut vm, redirect);
        assert_eq!(text(&mut vm, "(romacs--proc-ticks-pending)"), "t", "revisit P on redirection");
        idle_until(&mut vm, "t-log");
        assert_eq!(text(&mut vm, r#"(with-current-buffer "t-free" (buffer-string))"#), r#""out\n""#);
        assert_eq!(text(&mut vm, held), r#"(4 "xyz" (("finished\n" . "xyz")))"#);
    }

    // A's child ends: A runs on and releases t-A.
    std::fs::write(file("a-go"), "").unwrap();
    let ended = polled_until(&mut vm, 1, parked, |_| false);
    assert!(matches!(ended, CommandStep::Ended(_)), "A finished: {ended:?}");
    assert_eq!(text(&mut vm, "(list t-before t-after)"), "(4 4)", "nothing wrote t-A under A's call-process");

    // A redirected process must not deliver twice on release.
    let expected = if redirect.is_some() {
        r#"("!xyz" (("finished\n" . "xyz")))"#
    } else {
        r#"("!xyzout\n" (("finished\n" . "!xyzout\n")))"#
    };
    idle_until(&mut vm, "t-log");
    assert_eq!(text(&mut vm, "(list (with-current-buffer \"t-A\" (buffer-string)) t-log)"), expected);
    text(&mut vm, "(delete-process t-q)");
}

#[test]
fn a_call_process_wait_keeps_its_buffer_from_quiet_process_output() {
    held_through_call_process(true, None);
}

#[test]
fn a_call_process_wait_keeps_its_buffer_from_lisp_filtered_output() {
    held_through_call_process(false, None);
}

#[test]
fn a_call_process_wait_releases_pending_output_on_buffer_change() {
    held_through_call_process(true, Some(r#"(set-process-buffer t-p (get-buffer-create "t-free"))"#));
}

#[test]
fn a_call_process_wait_releases_pending_output_on_filter_change() {
    held_through_call_process(false, Some(r#"(set-process-filter t-p
        (lambda (_ bytes) (with-current-buffer (get-buffer-create "t-free") (insert bytes))))"#));
}

/// Only Q is selected by A. P stays live, so status-notify has no exit
/// to drain. Its readable pipe must not keep waking the idle host.
#[test]
fn an_exclusive_process_wait_keeps_unrelated_output_off_its_buffer() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = host_in_a("(accept-process-output t-q 30 nil t)");
    text(&mut vm, r#"(setq t-q (make-process :name "q" :command '("cat") :connection-type 'pipe :noquery t))"#);
    keys.press(CommandEvent::Named("f12".into()));
    let step = vm.run_command_turn(TurnId(1)).unwrap();
    assert!(matches!(step, CommandStep::Waiting(Wait::Poll { .. })));
    let dir = tempfile::tempdir().unwrap();
    let ack = dir.path().join("written");
    text(&mut vm, &format!(r#"(setq t-p (make-process :name "p" :buffer "t-A" :connection-type 'pipe :noquery t
        :command (list "sh" "-c" "printf out; : > \"$1\"; exec sleep 30" "p" {ack:?})))"#));
    await_file(&ack);
    text(&mut vm, "(romacs--process-idle)");
    assert_eq!(text(&mut vm, r#"(with-current-buffer "t-A" (buffer-string))"#), r#""xyz""#);
    assert!(romacs_vm::poll_now(&vm.process_wait_fds()).unwrap().iter().all(|&ev| ev == 0));
    text(&mut vm, r#"(process-send-string t-q "ok\n")"#);
    let ended = polled_until(&mut vm, 1, step, |_| false);
    assert!(matches!(ended, CommandStep::Ended(_)));
    idle_until(&mut vm, r#"(equal (with-current-buffer "t-A" (buffer-string)) "!xyzout")"#);
    text(&mut vm, "(progn (delete-process t-p) (delete-process t-q))");
}

/// Only the owner of the unfinished minibuffer may read the next key.
/// A ready peer can run and collect, but cannot reuse the same minibuffer.
#[test]
fn an_open_prompt_keeps_its_keys_and_bindings_across_a_ready_peer() {
    prompt_with_peer("z\r", "qz", "nil");
}

#[test]
fn a_quit_during_the_loan_runs_the_minibuffer_binding() {
    prompt_with_peer("\x07", "q", "7");
}

#[test]
fn cancelling_a_parked_prompt_releases_input_and_idle_time() {
    prompt_with_peer("", "", "nil");
}

/// A stuck in-place read would otherwise hang the test indefinitely.
fn rescue_prompt(keys: &Keys) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    use romacs_vm::CommandEvent;
    let rescue = keys.clone();
    let (send, receive) = std::sync::mpsc::channel::<()>();
    let rescue = std::thread::spawn(move || {
        if receive.recv_timeout(std::time::Duration::from_secs(5)).is_err() {
            rescue.press(CommandEvent::Character(13));
        }
    });
    (send, rescue)
}

fn prompt_with_peer(input: &str, answer: &str, quit: &str) {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, signal) = waiting_in_a(
        r#"(sleep-for 0.02) (garbage-collect)
           (setq t-peer (list t-dynamic (minibuffer-depth)
                              (window-live-p (active-minibuffer-window))
                              (condition-case err (read-string "Steal: ") (error (cadr err)))
                              (condition-case err (read-event) (error (cadr err)))
                              (let ((unread-command-events '(88))) (read-event))
                              (read-event nil nil 0)))
           (setq t-fired nil t-timed 'waiting)
           (run-at-time 0.01 nil (lambda () (setq t-fired t)))
           (setq t-timed (read-event nil nil 0.05))"#);
    text(&mut vm, r#"(progn (defvar t-dynamic 'outer)
                       (switch-to-buffer (get-buffer-create "t-B"))
                       (setq t-quit nil)
                       (define-key minibuffer-local-map [7]
                         (lambda () (interactive) (setq t-quit last-command-event) (exit-minibuffer)))
                       (global-set-key [f11] (lambda () (interactive)
                           (let ((t-dynamic 'inside))
                             (setq t-other (list (read-string "Keep: ") t-dynamic (buffer-name)))))))"#);
    keys.press(CommandEvent::Named("f11".into()));
    keys.press(CommandEvent::Character(113));
    let (send, rescue) = rescue_prompt(&keys);
    let outcome = vm.run_command_turn(TurnId(2)).unwrap();
    assert!(matches!(outcome, CommandStep::Waiting(_)), "{outcome:?}");
    assert_eq!(vm.parked_prompt(), Some(TurnId(2)));
    assert_eq!(signal.busy_owners().len(), 1);
    for key in typed(input) { keys.press(key); }
    let start = Instant::now();
    let peer = vm.resume_command_turn(TurnId(1), Woke::Polled(vec![])).unwrap();
    let CommandStep::Waiting(Wait::Poll { deadline: Some(deadline), fds }) = peer else {
        panic!("a timed read must yield the evaluator to the prompt: {peer:?}");
    };
    assert!(fds.is_empty());
    assert_eq!(text(&mut vm, "t-peer"),
        r#"(outer 1 t "Another command owns the minibuffer" "Another command owns the minibuffer" 88 nil)"#);
    assert_eq!(keys.0.lock().unwrap().len(), input.len());
    let wake = if input.is_empty() { Woke::Quit } else { Woke::Polled(vec![]) };
    let end = vm.resume_command_turn(TurnId(2), wake).unwrap();
    assert_eq!(step_of(end), Err(input.is_empty().then(|| "quit".into())));
    send.send(()).unwrap();
    rescue.join().unwrap();
    if input.is_empty() {
        assert_eq!(text(&mut vm, "(list (minibuffer-depth) t-dynamic (current-idle-time))"), "(0 outer nil)");
    } else {
        assert_eq!(text(&mut vm, "(list t-other (minibuffer-depth) t-dynamic t-quit)"),
            format!(r#"(("{answer}" inside "t-B") 0 outer {quit})"#));
    }
    assert_eq!(vm.parked_prompt(), None);
    // The timer cuts short the first poll, not the read timeout.
    let mut next = deadline;
    loop {
        assert!(next <= start + std::time::Duration::from_secs(5) && start.elapsed().as_secs() < 5);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        let peer = vm.resume_command_turn(TurnId(1), Woke::Polled(vec![])).unwrap();
        match step_of(peer) {
            Ok(Wait::Poll { deadline: Some(at), fds }) if fds.is_empty() => next = at,
            Err(None) => break,
            other => panic!("unexpected timed read outcome: {other:?}"),
        }
    }
    assert!(start.elapsed() >= std::time::Duration::from_millis(50));
    assert_eq!(text(&mut vm, "(list t-timed t-fired (minibuffer-depth))"), "(nil t 0)");
    assert!(signal.busy_owners().is_empty());
}

/// The prompt's window can disappear during the hand-off. The partial
/// answer must never be accepted, even when the frame deletion itself
/// selects a usable window.
#[test]
fn losing_a_parked_prompt_frame_aborts_its_reader() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = waiting_in_a("(sleep-for 0.02) (delete-frame t-prompt-frame t)");
    text(&mut vm, r#"(progn (setq t-survivor (selected-window) t-prompt-frame (romacs--create-frame nil))
                       (select-frame t-prompt-frame)
                       (switch-to-buffer (get-buffer-create "t-B"))
                       (global-set-key [f11] (lambda () (interactive)
                           (setq t-other (read-string "Keep: ")))))"#);
    keys.press(CommandEvent::Named("f11".into()));
    keys.press(CommandEvent::Character(113));
    assert!(matches!(vm.run_command_turn(TurnId(2)).unwrap(), CommandStep::Waiting(_)));
    assert_eq!(vm.parked_prompt(), Some(TurnId(2)));
    assert_eq!(polled(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, "(frame-live-p t-prompt-frame)"), "nil");
    // A buggy restart of the reader would accept the partial answer.
    keys.press(CommandEvent::Character(13));
    let end = vm.resume_command_turn(TurnId(2), Woke::Polled(vec![])).unwrap();
    let CommandStep::Ended(outcome) = end else { panic!("deleted prompt read again") };
    let signal = outcome.signal.expect("lost prompt reports its window");
    assert_eq!(signal.condition, "error");
    assert_eq!(signal.data, r#"("Window of a waiting command was deleted")"#);
    assert_eq!(text(&mut vm, "(eq t-survivor (selected-window))"), "t");
    assert_eq!(vm.parked_prompt(), None);
    assert_eq!(text(&mut vm, "(list t-other (minibuffer-depth) (current-idle-time))"), "(nil 0 nil)");
}

/// A in t-A waits; B, in t-B's window, has `yank' (F9) and `yank-pop'
/// (F10) and a two-entry kill ring.
fn yanks_beside_a_waiting_command() -> (Vm, Keys) {
    let (mut vm, keys) = two_windows("(sleep-for 0.05)");
    text(&mut vm, "(progn (setq interprogram-paste-function nil interprogram-cut-function nil
                                kill-ring (list \"one\" \"two\") kill-ring-yank-pointer kill-ring)
                         (global-set-key [f9] 'yank) (global-set-key [f10] 'yank-pop))");
    (vm, keys)
}

const LAST_COMMANDS: &str = "(list last-command real-last-command last-repeatable-command)";

/// A command finishing late, after a command in another buffer, leaves
/// the user's `yank` as the predecessor of `yank-pop`.
#[test]
fn a_late_command_preserves_yank_for_yank_pop() {
    let (mut vm, keys) = yanks_beside_a_waiting_command();
    assert_eq!(key_step(&mut vm, &keys, 2, "f9"), Err(None));
    assert_eq!(text(&mut vm, "(list (with-current-buffer \"t-B\" (buffer-string)) last-command real-last-command last-repeatable-command)"),
        "(\"one\" yank yank yank)");
    assert_eq!(polled(&mut vm, 1), Err(None), "A finishes late");
    assert_eq!(text(&mut vm, LAST_COMMANDS), "(yank yank yank)", "A's end left B's yank last");
    assert_eq!(key_step(&mut vm, &keys, 3, "f10"), Err(None));
    assert_eq!(text(&mut vm, "(list (with-current-buffer \"t-B\" (buffer-string)) (with-current-buffer \"t-A\" (buffer-string)))"),
        "(\"two\" \"!xyz\")");
    assert_eq!(text(&mut vm, LAST_COMMANDS), "(yank yank-pop yank-pop)");
}

/// With no intervening command A finishes last. A consecutive `yank`
/// and `yank-pop` also work while A waits.
#[test]
fn a_late_command_with_nothing_typed_meanwhile_is_the_last() {
    let (mut vm, _keys) = yanks_beside_a_waiting_command();
    assert_eq!(polled(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, LAST_COMMANDS), "(t-wait t-wait t-wait)");

    let (mut vm, keys) = yanks_beside_a_waiting_command();
    assert_eq!(key_step(&mut vm, &keys, 2, "f9"), Err(None));
    assert_eq!(key_step(&mut vm, &keys, 3, "f10"), Err(None));
    assert_eq!(text(&mut vm, "(with-current-buffer \"t-B\" (buffer-string))"), "\"two\"");
    assert_eq!(text(&mut vm, LAST_COMMANDS), "(yank yank-pop yank-pop)");
    assert_eq!(polled(&mut vm, 1), Err(None));
}

/// The error report resets both prefix variables in Lisp. Those resets
/// belong to the failed command even when the new prefix is a cons.
#[test]
fn a_late_command_quit_preserves_the_next_prefix() {
    let (mut vm, keys) = yanks_beside_a_waiting_command();
    assert_eq!(key_step(&mut vm, &keys, 2, "f9"), Err(None));
    text(&mut vm, "(setq prefix-arg (list 4) last-prefix-arg 3)");
    assert_eq!(step_of(vm.resume_command_turn(TurnId(1), Woke::Quit).unwrap()), Err(Some("quit".into())));
    assert_eq!(text(&mut vm, "(list prefix-arg last-prefix-arg)"), "((4) 3)");
    assert_eq!(text(&mut vm, LAST_COMMANDS), "(yank yank yank)");
}

/// The user's history remains rooted while A collects. A keeps its own
/// changes across another wait without displacing the newer command.
#[test]
fn a_late_command_keeps_its_context_across_a_second_wait() {
    let (mut vm, keys) = two_windows(
        "(sleep-for 0.05) (setq last-command (list 'mine)) (garbage-collect)
         (sleep-for 0.05) (setq t-seen last-command)");
    assert_eq!(key_step(&mut vm, &keys, 2, "f11"), Err(None));
    text(&mut vm, "(setq last-command (list 'user))");
    assert!(matches!(polled(&mut vm, 1), Ok(Wait::Poll { .. })));
    assert_eq!(text(&mut vm, "(progn (garbage-collect) last-command)"), "(user)");
    assert_eq!(polled(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, "(list t-seen last-command)"), "((mine) (user))");
}

/// B's pre-command hook must see the waiter's command, not the command
/// before it. Otherwise a parked command cannot break an undo chain.
#[test]
fn a_late_command_counts_as_the_predecessor_when_a_key_overtakes_it() {
    let (mut vm, keys, _) = host_in_a("(let ((last-command 'inside) (this-command 'inner) (current-prefix-arg '(4)))
                                      (sleep-for 0.05) (setq t-outer-seen (list last-command this-command current-prefix-arg)))");
    text(&mut vm, "(setq last-command 'undo real-last-command 'undo last-repeatable-command 'undo)");
    wait_in_a(&mut vm, &keys);
    text(&mut vm, r#"(progn (switch-to-buffer (get-buffer-create "t-B"))
                         (add-hook 'pre-command-hook
                           (lambda () (setq t-before (list last-command real-last-command last-repeatable-command last-prefix-arg)))))"#);
    assert_eq!(key_step(&mut vm, &keys, 2, "f11"), Err(None));
    assert_eq!(text(&mut vm, "t-before"), "(t-wait t-wait t-wait nil)");
    assert_eq!(polled(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, "(list t-outer-seen last-command)"), "((inside inner (4)) t-other)");
}

/// What a load binds, and what a turn running outside it sees of it.
const LOAD_STATE: &str = "(list load-in-progress load-file-name current-load-list s1-special (featurep 't-lib) (boundp 't-lib-value))";

/// Write DIR/t-lib.el, a library whose top level runs WAIT as a `defvar's
/// value between once-only effects; return its path, less `.el', quoted.
fn load_library(dir: &std::path::Path, wait: &str) -> String {
    std::fs::write(dir.join("t-lib.el"), format!(";;; -*- lexical-binding: t -*-
(setq t-lib-runs (1+ t-lib-runs))
(defvar t-lib-value (unwind-protect {wait} (setq t-lib-unwound (1+ t-lib-unwound))))
(setq t-lib-seen (list load-in-progress (file-name-nondirectory load-file-name) s1-special))
(provide 't-lib)
")).unwrap();
    format!("{:?}", dir.join("t-lib").display().to_string())
}

/// Like `ffap-c++-path`, read `g++ -v` through `call-process` into a
/// temporary buffer. Here a shell child that waits, at most 30 s, for
/// DIR/go, then logs its run to DIR/runs.
fn compiler_probe(dir: &std::path::Path) -> String {
    let child = format!("{}echo run >> '{}'; printf 'c++ 12.3'", gate(&dir.join("go")), dir.join("runs").display());
    format!("(with-temp-buffer (and (eq 0 (call-process \"sh\" nil t nil \"-c\" {child:?})) (buffer-string)))")
}

/// Resume turn ID from STEP until it ends, its polls answered as the host
/// would and a collection before each resume; at most 20 s. A call-process
/// wait need not carry the deadline `host_wait` needs.
fn run_out(vm: &mut Vm, id: TurnId, mut step: Step) {
    let end = Instant::now() + std::time::Duration::from_secs(20);
    while let Step::Waiting(Wait::Poll { fds, .. }) = &step {
        assert!(Instant::now() < end, "turn {} never ended", id.0);
        let polled = romacs_vm::poll_now(fds).unwrap();
        if polled.iter().all(|&events| events == 0) { std::thread::sleep(std::time::Duration::from_millis(5)); }
        text(vm, "(garbage-collect)");
        step = vm.resume_turn(id, Woke::Polled(polled)).unwrap();
    }
    assert_eq!(step, Step::Done);
}

/// Turn A's CALL (LIB its library's path) parks at WAIT in the middle of
/// the library's top level. Turn B, an ordinary turn, loads a library of
/// its own and sees none of A's load state, a moving collection runs, then
/// RELEASE lets WAIT end and A resumes: its load completes in its own
/// bindings, its effects, cleanup and feature exactly once, CALL returning
/// RETURNED and the `defvar` VALUE.
fn parked_in_load(dir: &std::path::Path, wait: &str, value: &str, call: &str, returned: &str, release: impl FnOnce()) {
    let lib = load_library(dir, wait);
    std::fs::write(dir.join("t-other.el"), ";;; -*- lexical-binding: t -*-
(setq t-other-seen (list load-in-progress (file-name-nondirectory load-file-name) s1-special (featurep 't-lib)))
").unwrap();
    let other = format!("{:?}", dir.join("t-other").display().to_string());
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, "(setq t-lib-runs 0 t-lib-unwound 0)");
    let outside = text(&mut vm, LOAD_STATE);
    assert!(outside.ends_with(" outer nil nil)"), "{outside}");
    let a = TurnId(1);
    let call = call.replace("LIB", &lib);
    let parked = vm.run_turn(a, &format!("(setq t-a (let ((s1-special 'a)) (list {call} s1-special)))")).unwrap();
    assert!(matches!(parked, Step::Waiting(Wait::Poll { .. })), "A parked mid-load: {parked:?}");
    assert_eq!(text(&mut vm, "(list t-lib-runs t-lib-unwound)"), "(1 0)", "A stopped at its wait");

    let b = vm.run_turn(TurnId(2), &format!("(setq t-b (progn (load {other} nil t) {LOAD_STATE}))")).unwrap();
    assert_eq!(b, Step::Done, "B is an ordinary turn");
    assert_eq!(text(&mut vm, "(list t-b t-other-seen)"), format!(r#"({outside} (t "t-other.el" outer nil))"#),
               "B loaded in its own load state, outside A's");
    text(&mut vm, "(garbage-collect)");

    release();
    run_out(&mut vm, a, parked);
    assert_eq!(text(&mut vm, "(list t-a t-lib-value t-lib-seen t-lib-runs t-lib-unwound)"),
               format!(r#"(({returned} a) {value} (t "t-lib.el" a) 1 1)"#), "A's load ran on in its own bindings");
    assert_eq!(text(&mut vm, LOAD_STATE), outside.replace(" outer nil nil)", " outer t t)"), "A's load bindings unwound");
    assert_eq!(text(&mut vm, &format!("(progn (require 't-lib {lib}) (list t-lib-runs t-lib-unwound))")), "(1 1)",
               "a later require finds the feature");
    assert_eq!(text(&mut vm, "(let ((n 0)) (dolist (f features n) (when (eq f 't-lib) (setq n (1+ n)))))"), "1");
    assert_eq!(text(&mut vm, r#"(let (found) (dolist (entry load-history)
                                  (when (and (stringp (car entry)) (string-suffix-p "/t-lib.el" (car entry))) (push entry found)))
                                (list (length found) (and (memq 't-lib-value (cdar found)) t) (and (member '(provide . t-lib) (cdar found)) t)))"#),
               "(1 t t)", "one load-history entry, with A's definitions made after B's load");
}

/// The real path: Org requires ffap, whose `ffap-c++-path` defvar runs
/// `g++ -v` through `call-process` as the file loads.
#[test]
fn a_require_parked_in_call_process_loads_once_in_its_own_load_state() {
    let dir = tempfile::tempdir().unwrap();
    let go = dir.path().join("go");
    parked_in_load(dir.path(), &compiler_probe(dir.path()), r#""c++ 12.3""#, "(require 't-lib LIB)", "t-lib",
                   || std::fs::write(&go, "").unwrap());
    assert_eq!(std::fs::read_to_string(dir.path().join("runs")).unwrap(), "run\n", "the child ran once");
}

#[test]
fn a_load_parked_in_sleep_for_loads_once_in_its_own_load_state() {
    let dir = tempfile::tempdir().unwrap();
    parked_in_load(dir.path(), "(progn (sleep-for 0.02) 'slept)", "slept", "(load LIB nil t)", "t", || ());
}

/// A top-level progn can expand into more top-level forms. The compiler
/// sees a declaration only after its turn and the request runs just once.
#[test]
fn eval_buffer_resumes_between_nested_top_level_forms() {
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, r#"(progn
        (setq t-steps nil)
        (with-current-buffer (get-buffer-create "t-source")
          (insert ";; -*- lexical-binding: t -*-\n(progn
                    (push 'first t-steps)
                    (progn (defvar t-special)
                           (let ((t-special 'inside)) (sleep-for 0.02)
                                (push (symbol-value 't-special) t-steps)))
                    (push 'third t-steps))
                   (push 'last t-steps)")))"#);
    let id = TurnId(25);
    let step = vm.run_turn(id, r#"(eval-buffer "t-source")"#).unwrap();
    assert!(matches!(step, Step::Waiting(_)), "wait during eval-buffer: {step:?}");
    let mut other = Box::new(vm);
    assert_eq!(text(&mut other, "(list t-steps (boundp 't-special) eval-buffer-list)"), "((first) nil nil)");
    assert_eq!(other.run_turn(TurnId(26), "(push 'peer t-steps)").unwrap(), Step::Done);
    finish(&mut other, id, step);
    assert_eq!(text(&mut other, "(list t-steps (boundp 't-special) eval-buffer-list)"),
               "((last third inside peer first) nil nil)");
}

#[test]
fn eval_buffer_abandons_pending_forms_on_every_escape() {
    let mut vm = bootstrap(true, true, 0);
    for (ending, expected) in [("(throw 'away 82)", "82"), ("(signal 'arith-error '(56))", "(arith-error 56)"), ("nil", "quit")] {
        let form = format!(r#"(progn
            (setq t-steps nil)
            (with-temp-buffer
              (insert "(progn (push 'first t-steps)
                               (unwind-protect (progn (sleep-for 0.02) {ending})
                                 (push 'cleanup t-steps))
                               (push 'wrong t-steps))")
              (setq t-result (condition-case e (catch 'away (eval-buffer))
                               (quit 'quit) (arith-error e)))))"#);
        let id = TurnId(27);
        let step = vm.run_turn(id, &form).unwrap();
        assert!(matches!(step, Step::Waiting(_)), "{step:?}");
        text(&mut vm, "(garbage-collect)");
        if expected == "quit" {
            assert_eq!(vm.resume_turn(id, Woke::Quit).unwrap(), Step::Done);
        } else {
            finish(&mut vm, id, step);
        }
        assert_eq!(text(&mut vm, "(list t-result t-steps eval-buffer-list quit-flag)"),
                   format!("({expected} (cleanup first) nil nil)"));
    }
}

#[test]
fn a_resumed_top_level_request_keeps_its_eval_depth() {
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, "(progn (defun t-deep (n) (setq t-n n) (t-deep (1+ n)))
                     (defun t-limit (wait) (when wait (sleep-for 0.01))
                       (let ((max-lisp-eval-depth 200)) (condition-case nil (t-deep 0) (excessive-lisp-nesting t-n)))))");
    let run = "(setq t-r (car (romacs--eval-toplevel '(t-limit t-wait) t t)))";
    text(&mut vm, "(setq t-wait nil)");
    let depth = text(&mut vm, run);
    text(&mut vm, "(setq t-wait t)");
    let id = TurnId(28);
    let step = vm.run_turn(id, run).unwrap();
    assert!(matches!(step, Step::Waiting(_)), "{step:?}");
    finish(&mut vm, id, step);
    assert_eq!(text(&mut vm, "t-r"), depth);
}

#[test]
fn eval_buffer_errors_reach_the_same_lisp_handler_in_a_turn() {
    let mut vm = bootstrap(true, true, 0);
    for source in ["(prog2 1)", "(progn (setq t-ran 1) (prog2 1))", "(progn (setq t-ran 2) (setq x))"] {
        let run = format!(r#"(progn (setq t-ran 0)
          (setq t-result (condition-case e
            (with-temp-buffer (insert ";; -*- lexical-binding: t -*-\n{source}") (eval-buffer) 'unexpected)
            (error (list (car e) (cdr e) t-ran)))))"#);
        let expected = text(&mut vm, &run);
        assert!(expected.starts_with('('), "{source}: {expected}");
        text(&mut vm, "(setq t-result nil)");
        assert_eq!(vm.run_turn(TurnId(29), &run).unwrap(), Step::Done);
        assert_eq!(text(&mut vm, "t-result"), expected);
        assert_eq!(vm.run_turn(TurnId(30), "(setq t-next (romacs--eval-toplevel '(+ 1 2) t t))").unwrap(), Step::Done);
        assert_eq!(text(&mut vm, "(car t-next)"), "3");
    }
}

#[test]
fn expanding_sibling_forms_keeps_the_callers_depth() {
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, "(progn
      (defun t-deep (n) (setq t-n n) (t-deep (1+ n)))
      (defmacro t-reach ()
        (let ((max-lisp-eval-depth 200))
          (condition-case nil (t-deep 0)
            (excessive-lisp-nesting (push t-n t-depths)))) nil))");
    let run = "(progn (setq t-depths nil)
      (romacs--eval-toplevel '(progn (t-reach) (t-reach)) t t) t-depths)";
    let expected = text(&mut vm, run);
    assert_eq!(text(&mut vm, "(and (= 2 (length t-depths)) (apply '= t-depths))"), "t", "{expected}");
    assert_eq!(vm.run_turn(TurnId(31), run).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "t-depths"), expected);
}

#[test]
fn a_failed_parked_require_closes_its_queue_and_report() {
    let dir = tempfile::tempdir().unwrap();
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, "(defalias 't-alias 'cdr)");
    let path = dir.path().join("t-bad.el");
    for (ending, expected) in [("(throw 'away 82)", "82"), ("(signal 'arith-error '(56))", "(arith-error 56)"), ("nil", "quit")] {
        std::fs::write(&path, format!(";;; -*- lexical-binding: t -*-
          (defalias 't-alias 'car)
          (provide 't-before)
          (progn (push 'first t-steps)
                 (unwind-protect (progn (sleep-for 0.02) {ending})
                   (push 'cleanup t-steps))
                 (push 'wrong t-steps))
          (provide 't-bad)")).unwrap();
        let run = format!(r#"(progn
          (setq t-steps nil)
          (string-match "x" "abcx")
          (setq t-result (condition-case e (catch 'away (require 't-bad {:?}))
                           (quit 'quit) (arith-error e))))"#, path.to_str().unwrap());
        let id = TurnId(34);
        let step = vm.run_turn(id, &run).unwrap();
        assert!(matches!(step, Step::Waiting(_)), "{step:?}");
        assert_eq!(text(&mut vm, "(length (romacs--loads-in-progress))"), "1");
        text(&mut vm, "(garbage-collect)");
        if expected == "quit" {
            assert_eq!(vm.resume_turn(id, Woke::Quit).unwrap(), Step::Done);
        } else {
            finish(&mut vm, id, step);
        }
        assert_eq!(text(&mut vm, "(list t-result t-steps (symbol-function 't-alias) (featurep 't-before)
           (featurep 't-bad) load-in-progress (romacs--loads-in-progress) quit-flag (match-data))"),
           format!("({expected} (cleanup first) cdr nil nil nil nil nil (3 4))"));
    }
}

#[test]
fn a_failed_parked_require_keeps_a_peers_features_and_functions() {
    let dir = tempfile::tempdir().unwrap();
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, "(progn (defalias 't-a1 'cdr) (defalias 't-a2 'cdr) (defalias 't-a3 'cdr))");
    let path = dir.path().join("t-rollback.el");
    std::fs::write(&path, ";;; -*- lexical-binding: t -*-
      (defalias 't-a1 'car)
      (defalias 't-a2 'car)
      (defalias 't-a3 'car)
      (provide 't-before)
      (sleep-for 0.02)
      (defalias 't-a2 'cons)
      (provide 't-after)
      (error \"stop\")").unwrap();
    let run = format!("(setq t-result (condition-case e (require 't-rollback {:?}) (error e)))", path.to_str().unwrap());
    let id = TurnId(35);
    let step = vm.run_turn(id, &run).unwrap();
    assert!(matches!(step, Step::Waiting(_)), "{step:?}");
    assert_eq!(vm.run_turn(TurnId(36), "(progn (provide 't-peer)
      (defalias 't-a1 'last) (defalias 't-a2 'last) (garbage-collect))").unwrap(), Step::Done);
    finish(&mut vm, id, step);
    assert_eq!(text(&mut vm, "(list t-result (symbol-function 't-a1) (symbol-function 't-a2)
       (symbol-function 't-a3) (featurep 't-peer) (featurep 't-before) (featurep 't-after))"),
       r#"((error "stop") last last cdr t nil nil)"#);
}

#[test]
fn two_overlapping_failed_requires_roll_back_both_features() {
    let dir = tempfile::tempdir().unwrap();
    let mut vm = bootstrap(true, true, 0);
    for id in [37, 38] {
        let path = dir.path().join(format!("t-{id}.el"));
        std::fs::write(&path, format!("(provide 't-before-{id}) (sleep-for 60) (provide 't-{id})")).unwrap();
        let run = format!("(condition-case nil (require 't-{id} {:?}) (quit nil))", path.to_str().unwrap());
        assert!(matches!(vm.run_turn(TurnId(id), &run).unwrap(), Step::Waiting(_)));
    }
    text(&mut vm, "(garbage-collect)");
    assert_eq!(text(&mut vm, "(list (featurep 't-before-37) (featurep 't-before-38))"), "(t t)");
    assert_eq!(vm.resume_turn(TurnId(37), Woke::Quit).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(list (featurep 't-before-37) (featurep 't-before-38))"), "(nil t)");
    assert_eq!(vm.resume_turn(TurnId(38), Woke::Quit).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(list (featurep 't-before-37) (featurep 't-before-38))"), "(nil nil)");
}

fn unwind_definitions(order: &[u64], successful_peer: Option<&str>) {
    let dir = tempfile::tempdir().unwrap();
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, "(defalias 't-overlap 'cdr)");
    for (id, name) in (41..).zip(["car", "last", "cons"]).take(order.len()) {
        let path = dir.path().join(format!("t-{id}.el"));
        std::fs::write(&path, format!("(defalias 't-overlap '{name}) (sleep-for 60) (provide 't-{id})")).unwrap();
        let run = format!("(condition-case nil (require 't-{id} {:?}) (quit nil))", path.to_str().unwrap());
        assert!(matches!(vm.run_turn(TurnId(id), &run).unwrap(), Step::Waiting(_)));
    }
    if let Some(name) = successful_peer {
        text(&mut vm, &format!("(fset 't-overlap '{name})"));
    }
    for &id in order {
        text(&mut vm, "(garbage-collect)");
        assert_eq!(vm.resume_turn(TurnId(id), Woke::Quit).unwrap(), Step::Done);
    }
    assert_eq!(text(&mut vm, "(symbol-function 't-overlap)"), successful_peer.unwrap_or("cdr"), "{order:?}");
}

#[test]
fn overlapping_definitions_unwind_oldest_first() { unwind_definitions(&[41, 42], None); }

#[test]
fn overlapping_definitions_unwind_newest_first() { unwind_definitions(&[42, 41], None); }

#[test]
fn overlapping_definitions_unwind_middle_first() { unwind_definitions(&[42, 41, 43], None); }

#[test]
fn overlapping_definitions_keep_an_identical_peer_write() { unwind_definitions(&[42, 41], Some("last")); }

#[test]
fn overlapping_definitions_unwind_through_a_second_write_by_the_first_load() {
    let dir = tempfile::tempdir().unwrap();
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, "(defalias 't-overlap 'cdr)");
    let mut begin = |id, source| {
        let path = dir.path().join(format!("t-{id}.el"));
        std::fs::write(&path, source).unwrap();
        let run = format!("(condition-case nil (require 't-{id} {:?}) (quit nil))", path.to_str().unwrap());
        vm.run_turn(TurnId(id), &run).unwrap()
    };
    let a = begin(41, "(defalias 't-overlap 'car) (sleep-for 0.02) (defalias 't-overlap 'cons) (sleep-for 60)");
    let b = begin(42, "(defalias 't-overlap 'last) (sleep-for 60)");
    assert!(matches!(b, Step::Waiting(_)));
    assert!(matches!(vm.resume_turn(TurnId(41), host_wait(&a)).unwrap(), Step::Waiting(_)));
    assert_eq!(text(&mut vm, "(symbol-function 't-overlap)"), "cons");
    assert_eq!(vm.resume_turn(TurnId(42), Woke::Quit).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(progn (garbage-collect) (symbol-function 't-overlap))"), "cons");
    assert_eq!(vm.resume_turn(TurnId(41), Woke::Quit).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(symbol-function 't-overlap)"), "cdr");
}

fn require_together(early: bool, abort: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t-shared.el");
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, "(setq t-runs 0 t-final nil t-observed nil)");
    let early = if early { "(provide 't-shared) (require 't-shared)" } else { "" };
    std::fs::write(&path, format!("(setq t-runs (1+ t-runs)) {early}
        (when (= t-runs 1) (sleep-for 0.02))
        (setq t-final t-runs) (provide 't-shared)")).unwrap();
    let load = format!("(require 't-shared {:?})", path.to_str().unwrap());
    let a = vm.run_turn(TurnId(51), &format!("(condition-case nil {load} (quit nil))")).unwrap();
    assert!(matches!(a, Step::Waiting(Wait::Poll { .. })));
    let b = vm.run_turn(TurnId(52), &format!("(setq t-observed (list {load} t-final))")).unwrap();
    assert_eq!(text(&mut vm, "(list t-runs t-final t-observed)"), "(1 nil nil)", "{b:?}");
    assert!(matches!(b, Step::Waiting(Wait::Claim(ClaimKey::Feature(_)))));
    text(&mut vm, "(garbage-collect)");
    if abort {
        assert_eq!(vm.resume_turn(TurnId(51), Woke::Quit).unwrap(), Step::Done);
    } else {
        finish(&mut vm, TurnId(51), a);
    }
    let [(TurnId(52), key)] = vm.take_handed_turns()[..] else { panic!("require handed to waiter") };
    assert_eq!(vm.resume_turn(TurnId(52), Woke::Claimed(key)).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(list t-runs t-observed (romacs--loads-in-progress))"),
        if abort { "(2 (t-shared 2) nil)" } else { "(1 (t-shared 1) nil)" });
}

#[test]
fn requiring_together_loads_the_feature_once() { require_together(false, false); }

#[test]
fn requiring_together_waits_past_an_early_provide() { require_together(true, false); }

#[test]
fn requiring_together_retries_after_the_owner_quits() { require_together(true, true); }

#[test]
fn the_younger_load_unwinds_a_cycle_between_a_buffer_and_a_feature() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t-cycle.el");
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, "(get-buffer-create \"t-cycle\")");
    std::fs::write(&path, r#"(with-current-buffer "t-cycle" (insert "b")) (provide 't-cycle)"#).unwrap();
    let load = format!("(require 't-cycle {:?})", path.to_str().unwrap());
    let a = vm.run_turn(TurnId(61), &format!(r#"(progn (with-current-buffer "t-cycle" (insert "a"))
       (sleep-for 0.02) (setq t-older {load}))"#)).unwrap();
    let b = vm.run_turn(TurnId(62), &format!("(setq t-younger (condition-case nil {load} (buffer-lock-cycle 'cycle)))")).unwrap();
    assert!(matches!(b, Step::Waiting(Wait::Claim(ClaimKey::Buffer(_)))), "{b:?}");
    let a = vm.resume_turn(TurnId(61), host_wait(&a)).unwrap();
    assert!(matches!(a, Step::Waiting(Wait::Claim(ClaimKey::Feature(_)))), "{a:?}");
    for next in [62, 61] {
        let [(id, key)] = vm.take_handed_turns()[..] else { panic!("waiting for turn {next}") };
        assert_eq!(id, TurnId(next));
        assert_eq!(vm.resume_turn(id, Woke::Claimed(key)).unwrap(), Step::Done);
    }
    assert_eq!(text(&mut vm, r#"(list t-older t-younger (with-current-buffer "t-cycle" (buffer-string)))"#),
        r#"(t-cycle cycle "ab")"#);
}

fn cancel_load_waiter(handed: bool, file: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t-cancel.el");
    let mut vm = bootstrap(true, true, 0);
    std::fs::write(&path, "(sleep-for 0.02) (provide 't-cancel)").unwrap();
    let load = format!("(require 't-cancel {:?})", path.to_str().unwrap());
    let owner = if file { format!("(load {:?} nil t)", path.to_str().unwrap()) } else { load.clone() };
    let a = vm.run_turn(TurnId(71), &owner).unwrap();
    let b = vm.run_turn(TurnId(72), &format!("(condition-case nil {load} (quit (sleep-for 0.02)))")).unwrap();
    let c = vm.run_turn(TurnId(73), &load).unwrap();
    let Step::Waiting(Wait::Claim(expected)) = b else { panic!("expected a load claim") };
    assert!(matches!((file, expected), (true, ClaimKey::File(_)) | (false, ClaimKey::Feature(_))));
    assert_eq!(c, Step::Waiting(Wait::Claim(expected)));
    if handed {
        finish(&mut vm, TurnId(71), a.clone());
        assert_eq!(vm.take_handed_turns(), [(TurnId(72), expected)]);
    }
    let later = vm.resume_turn(TurnId(72), Woke::Quit).unwrap();
    assert!(matches!(later, Step::Waiting(Wait::Poll { .. })));
    if !handed { finish(&mut vm, TurnId(71), a); }
    let [(id, key)] = vm.take_handed_turns()[..] else { panic!("hand the claim to the third turn") };
    assert_eq!(id, TurnId(73));
    assert_eq!(vm.resume_turn(id, Woke::Claimed(key)).unwrap(), Step::Done);
    finish(&mut vm, TurnId(72), later);
    assert!(vm.take_handed_turns().is_empty());
}

#[test]
fn cancelling_a_feature_waiter_that_catches_quit_leaves_the_queue() { cancel_load_waiter(false, false); }

#[test]
fn cancelling_a_feature_waiter_after_handoff_passes_the_claim_on() { cancel_load_waiter(true, false); }

#[test]
fn cancelling_a_file_waiter_that_catches_quit_leaves_the_queue() { cancel_load_waiter(false, true); }

#[test]
fn cancelling_a_file_waiter_after_handoff_passes_the_claim_on() { cancel_load_waiter(true, true); }

#[test]
fn a_feature_wait_closing_a_cycle_names_the_feature() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t-loop.el");
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, "(get-buffer-create \"t-loop\")");
    std::fs::write(&path, r#"(sleep-for 0.02) (with-current-buffer "t-loop" (insert "a")) (provide 't-loop)"#).unwrap();
    let load = format!("(require 't-loop {:?})", path.to_str().unwrap());
    let a = vm.run_turn(TurnId(81), &load).unwrap();
    let b = vm.run_turn(TurnId(82), &format!(r#"(progn (with-current-buffer "t-loop" (insert "b"))
        (setq t-error (condition-case e {load} (buffer-lock-cycle e))))"#)).unwrap();
    assert!(matches!(b, Step::Waiting(Wait::Claim(ClaimKey::Feature(_)))));
    let a = vm.resume_turn(TurnId(81), host_wait(&a)).unwrap();
    assert!(matches!(a, Step::Waiting(Wait::Claim(ClaimKey::Buffer(_)))));
    for next in [82, 81] {
        let [(id, key)] = vm.take_handed_turns()[..] else { panic!("waiting for turn {next}") };
        assert_eq!(id, TurnId(next));
        assert_eq!(vm.resume_turn(id, Woke::Claimed(key)).unwrap(), Step::Done);
    }
    assert_eq!(text(&mut vm, r#"(list t-error (featurep 't-loop) (with-current-buffer "t-loop" (buffer-string)))"#),
        r#"((buffer-lock-cycle t-loop) t "ba")"#);
}

fn waiting_autoload(call: &str, expected: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t-auto.el");
    std::fs::write(&path, ";;; -*- lexical-binding: t -*-
      (setq t-runs (1+ t-runs))
      (sleep-for 0.02)
      (defun t-auto (&rest args) (setq t-calls (cons args t-calls)) args)").unwrap();
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, &format!("(progn (setq t-runs 0 t-calls nil t-hook '(t-auto))
      (autoload 't-auto {:?}) (string-match \"b\" \"abc\"))", path.with_extension("").to_str().unwrap()));
    let step = vm.run_turn(TurnId(91), &format!("(setq t-result {call})")).unwrap();
    assert!(matches!(step, Step::Waiting(Wait::Poll { .. })), "{step:?}");
    assert_eq!(text(&mut vm, "(list t-runs t-calls load-in-progress)"), "(1 nil nil)");
    assert_eq!(vm.run_turn(TurnId(92), "(progn (garbage-collect) (string-match \"a\" \"abc\"))").unwrap(), Step::Done);
    finish(&mut vm, TurnId(91), step);
    assert_eq!(text(&mut vm, "(list t-runs t-result t-calls (match-data) (romacs--loads-in-progress))"), expected);
}

#[test]
fn explicit_autoload_parks_then_returns_the_new_definition() {
    waiting_autoload("(funcall (autoload-do-load (symbol-function 't-auto) 't-auto) 7)", "(1 (7) ((7)) (1 2) nil)");
}

#[test]
fn an_implicit_autoload_parks_then_retries_apply_once() {
    waiting_autoload("(apply #'t-auto (list (list 'a) (list 'b)))", "(1 ((a) (b)) (((a) (b))) (1 2) nil)");
}

#[test]
fn an_implicit_autoload_from_a_hook_parks_then_retries_once() {
    waiting_autoload("(run-hooks 't-hook)", "(1 nil (nil) (1 2) nil)");
}

#[test]
fn an_implicit_autoload_keeps_the_call_depth_and_backtrace_across_a_park() {
    check_autoload_trace(true);
    check_autoload_trace(false);
}

fn check_autoload_trace(profile: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t-inspect.el");
    std::fs::write(&path, ";;; -*- lexical-binding: t -*-
      (sleep-for 0.02)
      (setq t-loading (t-inspect))
      (defun t-observe (arg) (list arg (t-inspect)))").unwrap();
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, "(progn
      (defun t-depth (i) (setq t-i i) (t-depth (1+ i)))
      (defun t-inspect ()
        (let ((max-lisp-eval-depth 200) (count 0) (loaders 0))
          (dolist (frame (backtrace-frames))
            (when (eq (cadr frame) 't-observe) (setq count (1+ count)))
            (when (memq (cadr frame) (list 'autoload-do-load (symbol-function 'autoload-do-load)))
              (setq loaders (1+ loaders))))
          (list count loaders (condition-case nil (t-depth 0) (excessive-lisp-nesting t-i))))))");
    let reset = format!("(progn (fset 't-observe nil) (autoload 't-observe {:?}))",
        path.with_extension("").to_str().unwrap());
    let run = "(setq t-r (t-observe 7))";
    let observe = "(list t-loading t-r)";
    if profile { text(&mut vm, "(profiler-memory-start)"); }
    text(&mut vm, &reset);
    text(&mut vm, run);
    let expected = text(&mut vm, observe);
    assert_eq!(text(&mut vm, "(list (car t-loading) (car (cadr t-r)))"), "(1 1)", "{expected}");
    text(&mut vm, &reset);
    let step = vm.run_turn(TurnId(93), run).unwrap();
    assert!(matches!(step, Step::Waiting(_)));
    finish(&mut vm, TurnId(93), step);
    assert_eq!(text(&mut vm, observe), expected, "profile={profile}");
}

#[test]
fn cancelling_an_implicit_autoload_restores_the_original_for_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t-again.el");
    std::fs::write(&path, "(setq t-runs (1+ t-runs))
      (defun t-again () t-runs) (sleep-for 0.01)").unwrap();
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, &format!("(progn (setq t-runs 0) (autoload 't-again {:?})
        (setq t-original (symbol-function 't-again)))", path.with_extension("").to_str().unwrap()));
    let run = "(setq t-result (condition-case nil (t-again) (quit 'stopped)))";
    let first = vm.run_turn(TurnId(94), run).unwrap();
    assert!(matches!(first, Step::Waiting(_)));
    assert_eq!(vm.resume_turn(TurnId(94), Woke::Quit).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(list t-result (eq t-original (symbol-function 't-again)) (romacs--loads-in-progress))"),
        "(stopped t nil)");
    let second = vm.run_turn(TurnId(95), run).unwrap();
    assert!(matches!(second, Step::Waiting(_)));
    finish(&mut vm, TurnId(95), second);
    assert_eq!(text(&mut vm, "(list t-runs t-result)"), "(2 2)");
}

/// Peer autoload and require names can differ while the source is one
/// file. A successful load satisfies both, a failed one leaves a retry.
fn sharing_a_library(peer: &str, abort: bool, result: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t-shared.el");
    let alias = dir.path().join("t-alias.el");
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    std::fs::write(&path, "(setq t-runs (1+ t-runs))
        (when (= t-runs 1) (sleep-for 0.02))
        (defun t-auto (x) (list x t-runs))
        (provide 't-peer) (provide 't-owner)").unwrap();
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, &format!("(progn (setq t-runs 0 t-observed nil t-path {:?})
        (autoload 't-auto {:?}))", alias.to_str().unwrap(), alias.with_extension("").to_str().unwrap()));
    let load = format!("(condition-case nil (require 't-owner {:?}) (quit nil))", path.to_str().unwrap());
    let a = vm.run_turn(TurnId(101), &load).unwrap();
    assert!(matches!(a, Step::Waiting(Wait::Poll { .. })));
    let b = vm.run_turn(TurnId(102), &format!("(setq t-observed {peer})")).unwrap();
    assert_eq!(text(&mut vm, "(list t-runs t-observed)"), "(1 nil)", "{b:?}");
    assert!(matches!(b, Step::Waiting(Wait::Claim(_))));
    text(&mut vm, "(garbage-collect)");
    if abort {
        assert_eq!(vm.resume_turn(TurnId(101), Woke::Quit).unwrap(), Step::Done);
    } else {
        finish(&mut vm, TurnId(101), a);
    }
    let [(TurnId(102), key)] = vm.take_handed_turns()[..] else { panic!("file handed to waiter") };
    assert_eq!(vm.resume_turn(TurnId(102), Woke::Claimed(key)).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(list t-runs t-observed (romacs--loads-in-progress))"), result);
}

#[test]
fn an_autoload_waits_for_a_peer_loading_the_same_file() {
    sharing_a_library("(t-auto 'once)", false, "(1 (once 1) nil)");
    sharing_a_library("(t-auto 'retry)", true, "(2 (retry 2) nil)");
}

#[test]
fn requiring_a_second_feature_waits_for_a_peer_loading_the_same_file() {
    sharing_a_library("(require 't-peer t-path)", false, "(1 t-peer nil)");
    sharing_a_library("(require 't-peer t-path)", true, "(2 t-peer nil)");
}

#[test]
fn an_explicit_load_waits_for_a_peer_loading_the_same_file_then_loads_again() {
    sharing_a_library("(load t-path nil t)", false, "(2 t nil)");
}

#[test]
fn the_first_macro_after_file_handoff_expands_at_the_callers_depth() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t-depth.el");
    std::fs::write(&path, "(t-reach) (sleep-for 0.02) (t-reach)").unwrap();
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, "(progn
      (defvar t-n 0) (defvar t-depths nil)
      (defun t-deep (n) (setq t-n n) (t-deep (1+ n)))
      (defmacro t-reach ()
        (let ((max-lisp-eval-depth 200))
          (condition-case nil (t-deep 0)
            (excessive-lisp-nesting (push t-n t-depths)))) nil))");
    let run = format!("(load {:?} nil t)", path.to_str().unwrap());
    let a = vm.run_turn(TurnId(103), &run).unwrap();
    let b = vm.run_turn(TurnId(104), &run).unwrap();
    assert!(matches!(b, Step::Waiting(Wait::Claim(ClaimKey::File(_)))));
    finish(&mut vm, TurnId(103), a);
    let [(TurnId(104), key)] = vm.take_handed_turns()[..] else { panic!("no file handoff") };
    let b = vm.resume_turn(TurnId(104), Woke::Claimed(key)).unwrap();
    assert!(matches!(b, Step::Waiting(Wait::Poll { .. })));
    finish(&mut vm, TurnId(104), b);
    let depths = text(&mut vm, "t-depths");
    assert_eq!(text(&mut vm, "(and (= 4 (length t-depths)) (apply '= t-depths))"), "t", "{depths}");
}

#[test]
fn an_early_provide_during_load_keeps_require_waiting_for_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t-multi.el");
    std::fs::write(&path, "(provide 't-early) (sleep-for 0.02) (setq t-final 42)").unwrap();
    let mut vm = bootstrap(true, true, 0);
    text(&mut vm, "(setq t-final nil t-observed nil)");
    let a = vm.run_turn(TurnId(105), &format!("(load {:?} nil t)", path.to_str().unwrap())).unwrap();
    assert!(matches!(a, Step::Waiting(Wait::Poll { .. })));
    let b = vm.run_turn(TurnId(106), "(setq t-observed (list (require 't-early) t-final))").unwrap();
    assert_eq!(text(&mut vm, "t-observed"), "nil", "{b:?}");
    assert!(matches!(b, Step::Waiting(Wait::Claim(ClaimKey::Feature(_)))));
    finish(&mut vm, TurnId(105), a);
    let [(TurnId(106), key)] = vm.take_handed_turns()[..] else { panic!("no feature handoff") };
    assert_eq!(vm.resume_turn(TurnId(106), Woke::Claimed(key)).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "t-observed"), "(t-early 42)");
}

#[test]
fn an_after_load_hook_parks_before_require_returns_and_releases_the_feature() {
    for cancel in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t-after.el");
        std::fs::write(&path, "(provide 't-after)").unwrap();
        let mut vm = bootstrap(true, true, 0);
        text(&mut vm, "(progn
          (setq t-runs 0 t-return nil t-hook-end nil)
          (add-hook 'after-load-functions
            (lambda (path)
              (when (equal (file-name-nondirectory path) \"t-after.el\")
                (setq t-runs (1+ t-runs))
                (unwind-protect (sleep-for 0.02)
                  (setq t-hook-end (list s1-special load-in-progress)))))))");
        let run = format!("(let ((s1-special 'a))
          (setq t-return (condition-case nil (require 't-after {:?}) (quit 'stopped))))", path.to_str().unwrap());
        let a = vm.run_turn(TurnId(110), &run).unwrap();
        assert!(matches!(a, Step::Waiting(Wait::Poll { .. })), "{a:?}");
        assert_eq!(text(&mut vm, "(list t-runs t-return t-hook-end s1-special load-in-progress)"),
            "(1 nil nil outer nil)");
        let b = vm.run_turn(TurnId(111), "(setq t-b (require 't-after nil t))").unwrap();
        assert!(matches!(b, Step::Waiting(Wait::Claim(ClaimKey::Feature(_)))));
        text(&mut vm, "(garbage-collect)");
        if cancel {
            assert_eq!(vm.resume_turn(TurnId(110), Woke::Quit).unwrap(), Step::Done);
        } else {
            finish(&mut vm, TurnId(110), a);
        }
        let [(TurnId(111), key)] = vm.take_handed_turns()[..] else { panic!("no feature handoff") };
        assert_eq!(vm.resume_turn(TurnId(111), Woke::Claimed(key)).unwrap(), Step::Done);
        assert_eq!(text(&mut vm, "(list t-runs t-hook-end t-return t-b (featurep 't-after)
          load-in-progress s1-special (romacs--loads-in-progress))"),
          if cancel { "(1 (a t) stopped nil nil nil outer nil)" } else { "(1 (a t) t-after t-after t nil outer nil)" });
    }
}

/// A's point adjustment setting travels across both waits. B keeps
/// the keyboard while its unfinished library owns an early provide.
#[test]
fn requiring_a_library_that_is_reading_from_the_minibuffer() {
    use romacs_vm::{CommandEvent, CommandStep};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t-question.el");
    std::fs::write(&path, r#"(provide 't-question)
        (setq t-runs (1+ t-runs) t-answer (read-string "Answer: "))"#).unwrap();
    let (mut vm, keys) = two_windows(
        "(setq disable-point-adjustment t) (sleep-for 0.02)
         (setq t-before (list (minibuffer-depth) disable-point-adjustment load-in-progress))
         (require 't-question)
         (setq t-seen (list t-answer disable-point-adjustment (minibuffer-depth)))");
    text(&mut vm, &format!("(progn (setq t-runs 0 t-answer nil)
        (defun t-other-command () (interactive)
            (setq t-peer-setting disable-point-adjustment)
            (require 't-question {:?}))
        (global-set-key [f11] 't-other-command))", path.to_str().unwrap()));
    keys.press(CommandEvent::Named("f11".into()));
    keys.press(CommandEvent::Character(113));
    let (send, rescue) = rescue_prompt(&keys);
    assert!(matches!(vm.run_command_turn(TurnId(2)).unwrap(), CommandStep::Waiting(_)));
    assert_eq!(vm.parked_prompt(), Some(TurnId(2)));
    let Ok(Wait::Claim(feature @ ClaimKey::Feature(_))) = polled(&mut vm, 1) else {
        panic!("A must wait for the rest of B's library");
    };
    assert_eq!(text(&mut vm, "(list t-before t-peer-setting t-answer)"), "((1 t nil) nil nil)");
    text(&mut vm, "(garbage-collect)");
    for key in typed("z\r") { keys.press(key); }
    assert_eq!(polled(&mut vm, 2), Err(None));
    send.send(()).unwrap();
    rescue.join().unwrap();
    assert_eq!(vm.parked_prompt(), None);
    // GNU leaves exit-minibuffer as the last command after a read in
    // the command body. A's late return must preserve all three cells.
    let last = "(exit-minibuffer exit-minibuffer exit-minibuffer)";
    assert_eq!(text(&mut vm, LAST_COMMANDS), last);
    assert_eq!(vm.take_handed_turns(), [(TurnId(1), feature)]);
    assert_eq!(step_of(vm.resume_command_turn(TurnId(1), Woke::Claimed(feature)).unwrap()), Err(None));
    assert_eq!(text(&mut vm, LAST_COMMANDS), last);
    assert_eq!(text(&mut vm, "(list t-runs t-seen (romacs--loads-in-progress))"),
               r#"(1 ("qz" t 0) nil)"#);
}

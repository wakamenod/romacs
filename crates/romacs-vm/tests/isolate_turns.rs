//! `isolate-await` in a host turn (`park.rs`): the turn parks while its
//! worker computes and other turns edit meanwhile; it wakes on its answer
//! even when another wait read that answer first; its timeout and a C-g
//! end it at the wait; a zero wait, or one not at an await's pump, never
//! parks. Each job waits for a gate file the test makes, so the worker is
//! still computing while it looks.
//!
//! Linux's: worker VMs need `SOCK_SEQPACKET` and pidfds, and refuse to start
//! elsewhere (src/host/isolate.rs).
#![cfg(target_os = "linux")]
use romacs_core::{Step, TurnId, Wait, Woke};
use romacs_vm::Vm;
use tempfile::TempDir;
use std::time::{Duration, Instant};

fn vm() -> Vm {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    text(&mut vm, &format!("(setq isolate-worker-program {:?} isolate-pool-size 2)", env!("CARGO_BIN_EXE_romacs-vm-isolate")));
    vm
}

fn text(vm: &mut Vm, form: &str) -> String {
    vm.eval_source(form).and_then(romacs_vm::Local::display).unwrap()
}

/// A file the worker job `gated` waits for, absent until `release`.
fn gate(name: &str) -> TempDir {
    tempfile::Builder::new().prefix(name).tempdir().unwrap()
}

fn release(gate: &TempDir) {
    std::fs::write(gate.path().join("go"), b"").unwrap();
}

/// Each (VARIABLE VALUE GATE) a job set to VARIABLE, answering VALUE once
/// GATE exists. Drain each worker's hello and preparation reply first.
fn spawn(vm: &mut Vm, jobs: &[(&str, &str, &TempDir)]) {
    for (variable, value, gate) in jobs {
        text(vm, &format!("(progn (setq {variable} (isolate-spawn '(lambda (f v) (while (not (file-exists-p f)) (sleep-for 0.01)) v) {:?} '{value})) nil)",
                          gate.path().join("go").display().to_string()));
    }
    // The hello can arrive before the reply to romacs--isolate-prepare.
    // Only the gated job may still be pending when we sample readiness.
    let ready: Vec<_> = jobs.iter().map(|(variable, _, _)| {
        format!("(let ((worker (isolate-future-isolate {variable}))) (and (aref worker 9) (= (isolate-pending worker) 1)))")
    }).collect();
    let settled = format!("(progn (romacs--isolate-pump 0.05) (and {} t))", ready.join(" "));
    let end = Instant::now() + Duration::from_secs(20);
    while text(vm, &settled) != "t" { assert!(Instant::now() < end, "workers never finished preparation"); }
}

fn poll_fds(step: &Step) -> (Vec<(i32, i16)>, Option<Instant>) {
    let Step::Waiting(Wait::Poll { fds, deadline }) = step else { panic!("a turn waits on a poll: {step:?}") };
    (fds.clone(), *deadline)
}

/// The host's side of a parked turn's wait: its descriptors polled until
/// one is ready or its deadline passes.
fn host_wait(step: &Step) -> Woke {
    let (fds, deadline) = poll_fds(step);
    let end = deadline.unwrap_or_else(|| Instant::now() + Duration::from_secs(10));
    loop {
        let polled = romacs_vm::poll_now(&fds).unwrap();
        if polled.iter().any(|&r| r != 0) || Instant::now() >= end { return Woke::Polled(polled); }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Resume ID until it ends: how many resumes it took.
fn finish(vm: &mut Vm, id: TurnId, mut step: Step) -> usize {
    let (mut resumes, end) = (0, Instant::now() + Duration::from_secs(20));
    while step != Step::Done {
        assert!(Instant::now() < end, "turn {id:?} never ended");
        step = vm.resume_turn(id, host_wait(&step)).unwrap();
        resumes += 1;
    }
    resumes
}

#[test]
fn a_turn_awaiting_a_worker_parks_and_other_turns_edit_meanwhile() {
    let mut vm = vm();
    let g = gate("edit");
    spawn(&mut vm, &[("t-f", "computed", &g)]);
    let a = TurnId(1);
    let step = vm.run_turn(a, "(setq t-a (isolate-await t-f 10))").unwrap();
    assert!(matches!(step, Step::Waiting(Wait::Poll { .. })), "the await parked its turn: {step:?}");
    let other = vm.run_turn(TurnId(2), r#"(with-current-buffer (get-buffer-create "other") (insert "typed"))"#).unwrap();
    assert_eq!(other, Step::Done, "an edit ran while the worker computed");
    assert_eq!(text(&mut vm, r#"(list (with-current-buffer "other" (buffer-string)) (boundp 't-a))"#), "(\"typed\" nil)");
    release(&g);
    finish(&mut vm, a, step);
    assert_eq!(text(&mut vm, "t-a"), "computed");
    text(&mut vm, "(progn (isolate-kill-all) nil)");
}

#[test]
fn overlapping_awaits_wake_when_another_wait_took_their_answers() {
    let mut vm = vm();
    let (ga, gc) = (gate("overlap-a"), gate("overlap-c"));
    spawn(&mut vm, &[("t-fa", "one", &ga), ("t-fc", "two", &gc)]);
    let (a, c) = (TurnId(1), TurnId(2));
    let step_a = vm.run_turn(a, "(setq t-a (isolate-await t-fa 10))").unwrap();
    let step_c = vm.run_turn(c, "(setq t-c (isolate-await t-fc 10))").unwrap();
    let (fds_a, fds_c) = (poll_fds(&step_a).0, poll_fds(&step_c).0);
    assert_eq!(fds_a, fds_c, "overlapping waits share their wake descriptor");
    release(&gc);
    release(&ga);
    // An idle wait delivers both answers while both turns are parked.
    let end = Instant::now() + Duration::from_secs(10);
    while text(&mut vm, "(progn (romacs--isolate-idle) (and (isolate-future-done-p t-fa) (isolate-future-done-p t-fc)))") != "t" {
        assert!(Instant::now() < end, "the answers never came");
        std::thread::sleep(Duration::from_millis(5));
    }
    let woke_a = romacs_vm::poll_now(&fds_a).unwrap();
    let woke_c = romacs_vm::poll_now(&fds_c).unwrap();
    assert!(woke_a.iter().any(|&r| r != 0), "A's wait woke before its deadline: {woke_a:?}");
    assert!(woke_c.iter().any(|&r| r != 0), "C's wait woke before its deadline: {woke_c:?}");
    assert_eq!(vm.resume_turn(c, Woke::Polled(woke_c)).unwrap(), Step::Done);
    assert_eq!(vm.resume_turn(a, Woke::Polled(woke_a)).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(list t-a t-c)"), "(one two)");
    text(&mut vm, "(progn (isolate-kill-all) nil)");
}

#[test]
fn a_parked_await_times_out_at_its_deadline_without_spinning() {
    let mut vm = vm();
    let g = gate("timeout");
    spawn(&mut vm, &[("t-f", "late", &g)]);
    let t = TurnId(1);
    let begun = Instant::now();
    let step = vm.run_turn(t, "(setq t-t (condition-case nil (isolate-await t-f 0.3) (isolate-timeout 'timed-out)))").unwrap();
    let (_, deadline) = poll_fds(&step);
    assert!(deadline.is_some_and(|d| d <= begun + Duration::from_millis(600)), "the wait keeps its timeout: {deadline:?}");
    let resumes = finish(&mut vm, t, step);
    assert_eq!(text(&mut vm, "t-t"), "timed-out");
    assert!(begun.elapsed() >= Duration::from_millis(300), "it waited out its timeout");
    assert!(resumes <= 8, "a parked await wakes on news or its deadline, not in a loop: {resumes}");
    release(&g);
    text(&mut vm, "(progn (isolate-kill-all) nil)");
}

#[test]
fn a_quit_at_a_parked_await_quits_the_turn() {
    let mut vm = vm();
    let g = gate("quit");
    spawn(&mut vm, &[("t-f", "never", &g)]);
    let q = TurnId(1);
    let step = vm.run_turn(q, "(setq t-q (condition-case nil (isolate-await t-f 10) (quit 'quit)))").unwrap();
    assert!(matches!(step, Step::Waiting(Wait::Poll { .. })), "{step:?}");
    assert_eq!(vm.resume_turn(q, Woke::Quit).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "t-q"), "quit");
    release(&g);
    text(&mut vm, "(progn (isolate-kill-all) nil)");
}

#[test]
fn a_zero_wait_never_parks() {
    let mut vm = vm();
    let g = gate("zero");
    spawn(&mut vm, &[("t-f", "zero", &g)]);
    assert_eq!(vm.run_turn(TurnId(1), "(progn (romacs--isolate-wait 0) (romacs--isolate-pump 0) nil)").unwrap(), Step::Done);
    // A wait that does not ask to park (a kill's, at teardown) waits here.
    assert_eq!(vm.run_turn(TurnId(2), "(romacs--isolate-wait 0.05)").unwrap(), Step::Done);
    assert_eq!(vm.run_turn(TurnId(3), "(romacs--isolate-pump 0.02)").unwrap(), Step::Done);
    vm.leave_busy();
    assert_eq!(vm.run_turn(TurnId(4), "(romacs--isolate-pump 0.02 t)").unwrap(), Step::Done);
    vm.enter_busy();
    release(&g);
    assert_eq!(text(&mut vm, "(isolate-await t-f 10)"), "zero", "outside a turn the await waits in place");
    text(&mut vm, "(progn (isolate-kill-all) nil)");
}

#[test]
fn an_await_whose_resume_takes_another_s_answer_wakes_that_other() {
    let mut vm = vm();
    let (ga, gc) = (gate("taken-a"), gate("taken-c"));
    spawn(&mut vm, &[("t-fa", "one", &ga), ("t-fc", "two", &gc)]);
    let (a, c) = (TurnId(1), TurnId(2));
    let step_a = vm.run_turn(a, "(setq t-a (isolate-await t-fa 10))").unwrap();
    let step_c = vm.run_turn(c, "(setq t-c (isolate-await t-fc 10))").unwrap();
    let (fds_a, fds_c) = (poll_fds(&step_a).0, poll_fds(&step_c).0);
    release(&gc);
    release(&ga);
    // Both answers in their sockets, read by no one yet.
    let end = Instant::now() + Duration::from_secs(10);
    let woke_a = loop {
        let polled = romacs_vm::poll_now(&fds_a).unwrap();
        if polled.iter().filter(|&&r| r != 0).count() >= 2 { break polled; }
        assert!(Instant::now() < end, "the answers never came: {polled:?}");
        std::thread::sleep(Duration::from_millis(2));
    };
    // A's resume reads both answers, C's among them.
    assert_eq!(vm.resume_turn(a, Woke::Polled(woke_a)).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(list t-a (isolate-future-done-p t-fc) (boundp 't-c))"), "(one t nil)");
    let woke_c = romacs_vm::poll_now(&fds_c).unwrap();
    assert!(woke_c.iter().any(|&r| r != 0), "C's wait woke though A read its answer: {woke_c:?}");
    assert_eq!(vm.resume_turn(c, Woke::Polled(woke_c)).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "t-c"), "two");
    text(&mut vm, "(progn (isolate-kill-all) nil)");
}

/// A future resolved with no frame read for it (a queued job cancelled by
/// another turn) still wakes the turn parked awaiting it.
#[test]
fn a_cancel_from_another_turn_wakes_the_parked_await() {
    let mut vm = vm();
    let g = gate("cancel");
    text(&mut vm, "(setq isolate-pool-size 1)");
    spawn(&mut vm, &[("t-f", "first", &g)]);
    text(&mut vm, "(progn (setq t-queued (isolate-spawn 'list 'queued)) nil)");
    assert_eq!(text(&mut vm, "(isolate-future-isolate t-queued)"), "nil", "the second job waits for room");
    let a = TurnId(1);
    let step = vm.run_turn(a, "(setq t-a (condition-case nil (isolate-await t-queued 10) (quit 'cancelled)))").unwrap();
    let (fds, _) = poll_fds(&step);
    // Worker traffic may already be readable. The last descriptor is
    // the shared notification for these waiters, independent of traffic.
    let notification = &fds[fds.len() - 1..];
    assert_eq!(romacs_vm::poll_now(notification).unwrap(), [0]);
    assert_eq!(vm.run_turn(TurnId(2), "(isolate-future-cancel t-queued)").unwrap(), Step::Done);
    let woke = romacs_vm::poll_now(&fds).unwrap();
    assert_eq!(woke.last(), Some(&libc::POLLIN), "the cancel woke the parked await: {woke:?}");
    assert_eq!(vm.resume_turn(a, Woke::Polled(woke)).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "t-a"), "cancelled");
    let later = vm.run_turn(TurnId(3), "(isolate-await t-f 10)").unwrap();
    let later_fds = poll_fds(&later).0;
    assert_eq!(romacs_vm::poll_now(&later_fds).unwrap().last(), Some(&0), "a new await starts clear");
    release(&g);
    finish(&mut vm, TurnId(3), later);
    text(&mut vm, "(progn (isolate-kill-all) nil)");
}

#[test]
fn an_independent_evaluation_survives_queueing_and_collection() {
    let mut vm = vm();
    text(&mut vm, "(setq isolate-pool-size 1)");
    let g = gate("compute");
    spawn(&mut vm, &[("t-f", "first", &g)]);
    let id = TurnId(1);
    let step = vm.run_turn(id, "(setq t-result (romacs-compute-eval
        '(let ((i 0)) (while (< i 300000) (setq i (1+ i))) i)))").unwrap();
    assert!(matches!(step, Step::Waiting(Wait::Poll { .. })));
    assert_eq!(text(&mut vm, "(length romacs--isolate-waiting)"), "1");
    assert_eq!(vm.run_turn(TurnId(2), "(progn (garbage-collect) (setq t-other 7))").unwrap(), Step::Done);
    release(&g);
    finish(&mut vm, id, step);
    assert_eq!(text(&mut vm, "(list (isolate-await t-f 0) t-other t-result)"), "(first 7 300000)");
    text(&mut vm, "(isolate-kill-all)");
}

//! Launchable VM2 editor; --wayland retains the JSON-line oracle transport.
use romacs_display_protocol::FrameGlyphBuffer;
use romacs_display_protocol::submission::{SubmissionReceipt, SubmittedWindow};
use romacs_display_runtime::paint_host::{PaintHost, PaintSender};
use romacs_display_runtime::render_thread::DisplaySelection;
use romacs_display_runtime::thread_comm::InputEvent;
use romacs_vm::{Vm, cursor_colour, placed_animations};
use serde_json::{Value as Json, json};
use std::io::{BufRead, Write};
use std::time::Instant;
static TRACE_LATENCY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SCENE_DUMPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
fn tracing() -> bool { TRACE_LATENCY.load(std::sync::atomic::Ordering::Relaxed) }
static DIAGNOSTICS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// Per-paint lines (`paint', `paint-submitted', `cursor-publication',
/// `prompt-paint'), echo-area messages and the loadup tables on stderr:
/// what harnesses read, never a daily session's log (a message or a prompt
/// can hold what the user typed). On under ROMACS_DIAGNOSTICS=1, the trace
/// flags, and the --wayland oracle transport.
fn diagnostics() -> bool { DIAGNOSTICS.load(std::sync::atomic::Ordering::Relaxed) }
/// Write VALUE to stderr as one line, handed over as one complete buffer
/// (`stderr::line`).
/// `eprintln!("{}", value)` hands serde's pieces to unbuffered stderr a
/// syscall apiece: thousands for a scene dump, which under load held the
/// evaluator for seconds a paint.
fn diagnostic_line(value: &serde_json::Value) {
    romacs_vm_gui::stderr::line(&value.to_string());
}

use romacs_vm_gui::{browser_service, bundled_fonts, command, echo, fonts, grammars, host_wait, live_image, loading, loadup, measure, native, presentation, quit, startup, terminal};
mod latency;
mod title;
mod selected_window;
mod trigger;
mod prompt;
mod roots;
mod batch;
mod user_init;
use fonts::residency;
mod defun_census;
mod timers;
mod world;
mod isolate_worker;
mod documents;
mod exit;
mod client;
mod restart;
mod snapshot_dump;
#[cfg(test)]
#[path = "../tests/support/home.rs"]
mod test_home;
// The unit tests' loadup from a world: the library's module (lib.rs), for
// this executable's tests too.
#[cfg(test)]
mod test_world;

/// Every allocation in the world arena, so a world image can be this
/// process's heap (`romacs_vm::world::arena`).
#[global_allocator]
static ALLOCATOR: romacs_vm::world::arena::Arena = romacs_vm::world::arena::Arena;

const SCENE: &str = include_str!("../scene.el");

// GNU's widest real forms (cus-start.el:86, 208 operands at 45b0f7699df;
// comp-common.el:71, 270) overflow a default 2 MiB thread in unoptimized
// builds; optimized builds overflow 2 MiB near 1750 operands. Keep the
// evaluator off the default stack. Guarded by evaluator_stack_tests (R209).
const EVALUATOR_STACK_SIZE: usize = 64 * 1024 * 1024;

/// `kill-emacs''s exit status, unwinding the live evaluator (`evaluate').
struct SessionEnd(i32);

/// How the evaluator's RESULT ends the session, and whether it failed (a
/// failed startup's screen then holds, `failed_screen`): an error, or a
/// panic other than `kill-emacs`'s unwinding, which ends it as a panic.
fn evaluator_end(result: std::thread::Result<Result<exit::Exit, String>>) -> (exit::Exit, bool) {
    match result {
        Ok(Ok(end)) => (end, false),
        Ok(Err(error)) => {
            eprintln!("romacs: evaluator stopped: {error}");
            (exit::Exit::new("evaluator-error", error, 1), true)
        }
        Err(payload) => if let Ok(end) = payload.downcast::<SessionEnd>() {
            (exit::Exit::new("kill-emacs", "", end.0), false)
        } else {
            // Reported by the panic hook as it happened (exit.rs); said as
            // an error's end is, which a harness watches for.
            let end = exit::panicked("evaluator");
            eprintln!("romacs: evaluator stopped: {}", end.detail);
            (end, true)
        },
    }
}

#[cfg(test)]
mod evaluator_end_tests {
    use super::*;

    #[test]
    fn an_error_or_a_panic_fails_and_kill_emacs_ends() {
        let ended = |status| exit::Exit::new("kill-emacs", "", status);
        assert_eq!(evaluator_end(Ok(Ok(ended(0)))), (ended(0), false));
        assert_eq!(evaluator_end(Ok(Err("boom".into()))), (exit::Exit::new("evaluator-error", "boom", 1), true));
        assert_eq!(evaluator_end(Err(Box::new(SessionEnd(3)))), (ended(3), false));
        let (end, failed) = evaluator_end(Err(Box::new("a bug")));
        assert_eq!((end.reason, end.status, failed), ("panic", 101, true));
    }
}

fn spawn_evaluator<F, T>(evaluate: F) -> Result<std::thread::JoinHandle<T>, String>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    std::thread::Builder::new()
        .name("romacs-evaluator".into())
        .stack_size(EVALUATOR_STACK_SIZE)
        .spawn(evaluate)
        .map_err(|error| format!("spawn evaluator: {error}"))
}

#[cfg(test)]
mod native_wake_tests {
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    /// A terminal host whose drain lasts until a background command completes:
    /// the completion lands between the drain and the readiness check of an
    /// order that checks readiness first.
    struct SlowDrain(Receiver<()>);

    impl romacs_vm::TerminalHost for SlowDrain {
        fn create(&mut self, _: &str, _: &str, _: u16, _: u16) -> Result<u64, String> { Err("no terminals".into()) }
        fn send(&mut self, _: u64, _: &[u8]) -> Result<(), String> { Err("no terminals".into()) }
        fn resize(&mut self, _: u64, _: u16, _: u16) -> Result<(), String> { Err("no terminals".into()) }
        fn input_state(&mut self, _: u64) -> Result<romacs_vm::TerminalInputState, String> { Err("no terminals".into()) }
        fn changed_sessions(&mut self) -> Vec<u64> {
            self.0.recv_timeout(Duration::from_secs(10)).expect("background command completed");
            vec![]
        }
        fn publication(&mut self, _: u64) -> Result<romacs_vm::TerminalPublication, String> { Ok(romacs_vm::TerminalPublication::Pending) }
        fn close(&mut self, _: u64) -> Result<(), String> { Err("no terminals".into()) }
    }

    /// A completion whose wake the terminal drain consumes is still dispatched.
    #[test]
    fn a_completion_during_the_terminal_drain_is_dispatched() {
        let mut vm = romacs_vm::Vm::new();
        let (completed, drain) = channel();
        let completed = std::sync::Mutex::new(completed);
        vm.set_background_wake(std::sync::Arc::new(move || { let _ = completed.lock().unwrap().send(()); }));
        vm.set_terminal_host(Some(Box::new(SlowDrain(drain)))).unwrap();
        vm.eval_source("(defun romacs-process-dispatch-ready () (setq dispatched (romacs--process-ready)))
                        (romacs--process-start '(\"sleep\" \"0.2\") \"\" \"/\" 5)").unwrap();
        let native = super::service_native(&mut vm).unwrap();
        assert!(native.shown && native.ran, "a non-nil dispatch asks for a frame");
        assert_eq!(vm.eval_source("dispatched").unwrap().display().unwrap(), "(1)");
        assert!(!vm.background_processes_ready());
    }

    /// A callback that returns nil still ran: the redisplay trigger asks
    /// whether what it did left the frame stale.
    #[test]
    fn a_nil_dispatch_still_ran() {
        let mut vm = romacs_vm::Vm::new();
        let (completed, done) = channel();
        let completed = std::sync::Mutex::new(completed);
        vm.set_background_wake(std::sync::Arc::new(move || { let _ = completed.lock().unwrap().send(()); }));
        vm.eval_source("(defun romacs-process-dispatch-ready () (romacs--process-ready) nil)
                        (romacs--process-start '(\"true\") \"\" \"/\" 5)").unwrap();
        done.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        let native = super::service_native(&mut vm).unwrap();
        assert!(native.ran && !native.shown, "ran, and asked for no frame itself");
    }
}

#[cfg(test)]
mod lent_tests {
    use super::*;

    /// Lisp the outer loop runs (a command, a timer) reads with the loop's
    /// presentation state, and what its reads did comes back.
    #[test]
    fn a_read_inside_lisp_sees_and_returns_the_loops_presentation_state() {
        let host = std::rc::Rc::new(std::cell::RefCell::new(prompt::Shared::default()));
        host.borrow_mut().presentation = 7;
        let mut live = presentation::Presentation::default();
        live.submitted(7, Instant::now());
        let (mut width, mut height) = (10, 20);
        queue(&host).push_back(InputEvent::WindowClose { emacs_frame_id: 0 });
        let lent = Lent { live: &mut live, width: &mut width, height: &mut height };
        let (seen, closed) = lent.run(&host, |_| {
            let mut shared = host.borrow_mut();
            let seen = (shared.presentation, shared.in_flight.map(|(p, _)| p), shared.pending.len());
            // What a prompt's drawn redisplay does: settle the loop's frame, submit its own.
            shared.settled = shared.in_flight.take().map(|(p, _)| p);
            shared.presentation += 1;
            shared.size = Some((30, 40));
            shared.closed = true;
            seen
        });
        assert_eq!(seen, (7, Some(7), 1), "the read starts from the loop's state");
        assert!(closed);
        let queued = queue(&host).len();
        assert_eq!((queued, host.borrow().presentation, width, height), (1, 8, 30, 40));
        assert!(live.in_flight().is_none(), "the settled presentation is no longer in flight");
        assert_eq!(host.borrow().in_flight, None);
    }

    /// A key a read took from the channel outside any Lisp the loop runs
    /// (an `input-pending-p` in a redisplay, the look at the host a
    /// collection takes when it ends) stays queued: the next Lisp the loop
    /// runs (`Lent`) reads it, and the loop then dispatches it. Each run
    /// used to replace the host's queue with the loop's own, so keys typed
    /// during a collection in a redisplay never reached the command loop.
    #[test]
    fn a_key_a_read_took_between_lisp_runs_stays_queued() {
        use romacs_display_runtime::host_types::FrontendKey;
        let host = std::rc::Rc::new(std::cell::RefCell::new(prompt::Shared::default()));
        let key = |c| InputEvent::Key { key: FrontendKey::Character(c), modifiers: 0, pressed: true, emacs_frame_id: 1 };
        queue(&host).push_back(key('a'));
        let (mut live, mut width, mut height) = (presentation::Presentation::default(), 10, 20);
        let lent = Lent { live: &mut live, width: &mut width, height: &mut height };
        let (seen, _) = lent.run(&host, |_| {
            let mut queue = queue(&host);
            let seen = queue.len();
            queue.push_back(key('b'));
            seen
        });
        assert_eq!(seen, 1, "the lent Lisp reads the key taken before it");
        let remaining: Vec<_> = queue(&host).drain(..).filter_map(crate::native::translate).collect();
        assert_eq!(remaining, [romacs_vm::CommandEvent::Character('a' as i64), romacs_vm::CommandEvent::Character('b' as i64)]);
    }

    /// A prompt settles the loop's paint and leaves its own undrawn: that
    /// one is the loop's in flight, and its render retires it.
    #[test]
    fn a_prompts_undrawn_paint_becomes_the_loops_in_flight() {
        let host = std::rc::Rc::new(std::cell::RefCell::new(prompt::Shared::default()));
        let now = Instant::now();
        let mut live = presentation::Presentation::default();
        host.borrow_mut().presentation = 7;
        live.submitted(7, now);
        let (mut width, mut height) = (10, 20);
        let lent = Lent { live: &mut live, width: &mut width, height: &mut height };
        lent.run(&host, |_| {
            let mut shared = host.borrow_mut();
            shared.settled = shared.in_flight.take().map(|(p, _)| p);
            shared.presentation = 8;
            shared.in_flight = Some((8, now));
        });
        assert_eq!(live.in_flight(), Some((8, now)), "the prompt's undrawn paint is the loop's now");
        live.completed(8);
        assert!(live.in_flight().is_none());
    }

    /// A prompt that painted into a window the compositor does not draw
    /// leaves the loop's undrawn paint in flight: the stall goes on counting,
    /// and the prompt's render when the window shows settles it.
    #[test]
    fn an_undrawn_prompt_paint_leaves_the_loops_in_flight() {
        let host = std::rc::Rc::new(std::cell::RefCell::new(prompt::Shared::default()));
        let since = Instant::now();
        let mut live = presentation::Presentation::default();
        host.borrow_mut().presentation = 7;
        live.submitted(7, since);
        let (mut width, mut height) = (10, 20);
        let lent = Lent { live: &mut live, width: &mut width, height: &mut height };
        lent.run(&host, |_| {
            let mut shared = host.borrow_mut();
            shared.presentation += 1;
            shared.in_flight = Some((shared.presentation, shared.in_flight.unwrap().1));
        });
        assert_eq!(live.in_flight(), Some((7, since)));
        live.completed(8);
        assert!(live.in_flight().is_none(), "the prompt's render retired the loop's paint");
        assert!(live.ready(), "the prompt's paint leaves the frame to repaint");
    }

    /// A prompt read inside any Lisp the loop runs (a timer, a background
    /// callback) and dismissed without changing anything still covered the
    /// last paint: the loop must repaint, and compare against the prompt's
    /// presentation, not a copy taken before it.
    #[test]
    fn a_prompt_inside_any_entry_leaves_the_frame_to_repaint() {
        let mut vm = romacs_vm::Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        crate::startup::initialize(&mut vm).unwrap();
        let host = std::rc::Rc::new(std::cell::RefCell::new(prompt::Shared::default()));
        host.borrow_mut().presentation = 3;
        let shown = Shown { frame: frame(&mut vm, false, 1200, 800).unwrap(), ends: vec![], presentation: 3, tab_bar: vec![] };
        let mut live = presentation::Presentation::default();
        let (mut width, mut height) = (10, 20);
        let lent = Lent { live: &mut live, width: &mut width, height: &mut height };
        // The callback's prompt: one presentation, then a dismissal that changes nothing.
        lent.run(&host, |_| host.borrow_mut().presentation += 1);
        assert!(live.ready(), "the prompt's presentation left no repaint scheduled");
        let next = frame(&mut vm, false, 1200, 800).unwrap();
        assert!(changed_frame(&mut vm, &shown, next, host.borrow().presentation, false).unwrap().is_some(),
            "the prompt-covered paint was kept");
    }
}

#[cfg(test)]
mod evaluator_stack_tests {
    use std::os::unix::process::ExitStatusExt;

    const CHILD: &str = "ROMACS_GUI_EVALUATOR_STACK_CHILD";
    const COMPLETE: &str = "romacs-evaluator-stack-workload-complete";
    /// GNU's widest real forms, byte-exact from the pinned oracle tree
    /// 45b0f7699df (our lisp/cus-start.el is edited in place and is one
    /// operand narrower, so it is not the fixture). Operand counts were
    /// measured by GNU 32.0.50 `read`.
    const GNU_WIDEST: [(&str, &str, usize); 2] = [
        ("lisp/cus-start.el:86", include_str!("../tests/fixtures/gnu-45b0f7699df-cus-start-86.el"), 208),
        ("lisp/emacs-lisp/comp-common.el:71", include_str!("../tests/fixtures/gnu-45b0f7699df-comp-common-71.el"), 270),
    ];
    /// Optimized code spends roughly an order of magnitude less native stack
    /// per operand than debug code, so GNU's real forms alone fit in 2 MiB
    /// there (measured: 2 MiB overflows at ~1750 operands). Ten times GNU's
    /// widest form keeps the same guard meaningful in optimized builds.
    const OPTIMIZED_WIDTH: usize = 2700;

    fn workload() {
        let mut vm = romacs_vm::Vm::new();
        for (origin, source, operands) in GNU_WIDEST {
            vm.compile_source(source)
                .unwrap_or_else(|error| panic!("compile GNU {origin} on the evaluator: {error}"));
            // Compiling is the stack-hungry step. Executing would need the rest
            // of cus-start.el's environment, so the form is compiled, not run.
            let counted = vm.eval_source(&format!(
                "(let ((form (quote {source}))) (length (car (cdr (if (eq (car form) 'defconst) (car (cdr (cdr form))) form)))))"))
                .unwrap_or_else(|error| panic!("count GNU {origin}: {error}"));
            assert_eq!(counted.display().unwrap(), operands.to_string(), "fixture {origin} is not GNU's form");
        }
        if !cfg!(debug_assertions) {
            let source = format!("(and {}42)", "t ".repeat(OPTIMIZED_WIDTH));
            let value = vm.eval_source(&source).expect("compile 10x GNU's widest form on the evaluator");
            assert_eq!(value.display().unwrap(), "42");
        }
        println!("{COMPLETE}");
    }

    /// R209: the GUI evaluator's 64 MiB reservation is load-bearing. Remove
    /// it (or shrink it to the 2 MiB default) and this child dies of stack
    /// overflow, so the parent assertion below fails.
    #[test]
    fn evaluator_compiles_wider_than_gnu_startup_forms() {
        if std::env::var_os(CHILD).is_some() {
            super::spawn_evaluator(workload)
                .expect("spawn evaluator")
                .join()
                .expect("evaluator completed");
            return;
        }
        // Stack overflow aborts the process, so run the production helper in a child.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "evaluator_stack_tests::evaluator_compiles_wider_than_gnu_startup_forms", "--nocapture"])
            .env(CHILD, "1")
            .env_remove("RUST_MIN_STACK")
            .output()
            .expect("run evaluator stack regression child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && output.status.signal().is_none() && stdout.contains(COMPLETE),
            "evaluator could not compile GNU's widest forms on its reserved stack \
             (status {}, signal {:?}, overflow {})\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status, output.status.signal(), stderr.contains("has overflowed its stack"),
        );
    }
}

#[cfg(test)]
mod frame_tests {
    /// The live loop skips a repaint whose frame equals the last one painted,
    /// so equality must change exactly when the paint would.
    #[test]
    fn frames_differ_exactly_when_the_paint_would() {
        let mut vm = romacs_vm::Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        crate::startup::initialize(&mut vm).unwrap();
        vm.eval_source("(insert \"(a b)\") (goto-char 1)").unwrap();
        let frame = |vm: &mut romacs_vm::Vm| super::frame(vm, false, 1200, 800).unwrap();
        let first = frame(&mut vm);
        assert!(first.selected.is_some());
        assert!(frame(&mut vm) == first, "an unchanged frame repaints");
        // A timer that changes nothing on screen, though restoring point
        // moves the VM's conservative display revision.
        let version = vm.display_version();
        vm.eval_source("(save-excursion (forward-char 1)) (setq romacs-test-probe (buffer-substring 1 3))").unwrap();
        assert!(vm.display_version() > version);
        assert!(frame(&mut vm) == first, "a timer that changes nothing repaints");
        vm.eval_source("(forward-char 1)").unwrap();
        let moved = frame(&mut vm);
        assert!(moved != first, "point motion must repaint");
        vm.eval_source("(select-window (next-window))").unwrap();
        let selected = frame(&mut vm);
        assert!(selected.selected != moved.selected && selected != moved, "selecting another window must repaint");
        // Opacity alone, the frame's or a child frame's, repaints.
        let mut translucent = frame(&mut vm);
        std::rc::Rc::make_mut(&mut translucent.snapshot).background_alpha = 0.8;
        assert!(translucent != selected, "a new `alpha-background' must repaint");
        vm.eval_source("(romacs--create-frame `((parent-frame . ,(selected-frame)) (width . 10) (height . 3)))").unwrap();
        let child = frame(&mut vm);
        let mut translucent = frame(&mut vm);
        std::rc::Rc::make_mut(&mut translucent.snapshot).children[0].background_alpha = 0.5;
        assert!(translucent != child, "a child's new `alpha-background' must repaint");
    }

    /// Lisp may select a window no paint shows: one on a hidden child
    /// frame, or the minibuffer window while the child frame hosting it is
    /// hidden. The frame then shows none selected, never failing the
    /// redisplay, and shows the selection again once a shown window has it.
    #[test]
    fn a_selected_window_no_paint_shows_is_painted_unselected() {
        let mut vm = romacs_vm::Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        crate::startup::initialize(&mut vm).unwrap();
        let selected = |vm: &mut romacs_vm::Vm| super::frame(vm, false, 1200, 800).map(|f| f.selected);
        let root = selected(&mut vm).unwrap();
        assert!(root.is_some());
        vm.eval_source("(setq probe-root (selected-window) \
                        probe-child (romacs--create-frame `((parent-frame . ,(selected-frame)) (width . 20) (height . 3) (visibility . nil))))").unwrap();
        vm.eval_source("(select-frame probe-child)").unwrap();
        assert_eq!(selected(&mut vm), Ok(None), "a window on a hidden child frame");
        vm.eval_source("(select-window probe-root)").unwrap();
        assert_eq!(selected(&mut vm), Ok(root));
        vm.eval_source("(romacs--host-minibuffer probe-child) (select-window (minibuffer-window))").unwrap();
        assert_eq!(selected(&mut vm), Ok(None), "a minibuffer hosted by a hidden child frame");
        vm.eval_source("(select-window probe-root)").unwrap();
        assert_eq!(selected(&mut vm), Ok(root));
    }

    /// A prompt read mid-command presents over the last paint; finishing it
    /// without changing the editor (switching to the shown buffer) must still
    /// repaint, or the prompt stays on screen.
    #[test]
    fn a_prompt_presented_since_the_last_paint_forces_the_next_one() {
        let mut vm = romacs_vm::Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        crate::startup::initialize(&mut vm).unwrap();
        let shown = super::Shown { frame: super::frame(&mut vm, false, 1200, 800).unwrap(), ends: vec![], presentation: 4, tab_bar: vec![] };
        let same = super::frame(&mut vm, false, 1200, 800).unwrap();
        assert!(super::changed_frame(&mut vm, &shown, same, 4, false).unwrap().is_none(), "an unchanged frame still on screen repaints");
        let same = super::frame(&mut vm, false, 1200, 800).unwrap();
        assert!(super::changed_frame(&mut vm, &shown, same, 5, false).unwrap().is_some(), "a prompt's presentation left the frame unrepainted");
    }

    /// A button over the painted tab bar runs its binding with the column
    /// of the character under the pointer; anywhere else it is no tab bar
    /// click.
    #[test]
    fn a_click_over_the_tab_bar_names_its_column() {
        use romacs_display_runtime::thread_comm::{InputEvent, PointerAction, PointerPosition, PointerTarget, PositionedPointerInput};
        let mut vm = romacs_vm::Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        crate::startup::initialize(&mut vm).unwrap();
        let mut painted = super::frame(&mut vm, false, 1200, 800).unwrap();
        std::rc::Rc::make_mut(&mut painted.snapshot).tab_bar = Some(romacs_layout_input::TabBarSnapshot { height: 20, face: Default::default(), faces: vec![],
            text: romacs_layout_input::TextSlice { extends: vec![], utf8: "ab".into(), face_runs: vec![], raw: vec![] } });
        let shown = super::Shown { frame: painted, ends: vec![], presentation: 1, tab_bar: vec![(0.0, 10.0), (10.0, 12.0)] };
        let click = |x, y, button, pressed| super::tab_bar_click(&shown, &InputEvent::PositionedPointer(PositionedPointerInput {
            position: PointerPosition { x, y, target_frame_id: 1 }, target: PointerTarget::Unpresented,
            action: PointerAction::Button { button, pressed, modifiers: 0 } }));
        assert_eq!(click(15.0, 5.0, 1, true).as_deref(), Some("(romacs--tab-bar-click 1 'down-mouse-1)"));
        assert_eq!(click(3.0, 5.0, 2, false).as_deref(), Some("(romacs--tab-bar-click 0 'mouse-2)"));
        assert_eq!(click(500.0, 5.0, 1, false).as_deref(), Some("(romacs--tab-bar-click 2 'mouse-1)"));
        assert_eq!(click(15.0, 25.0, 1, true), None, "below the tab bar");
    }

    /// The stock theme's own faces reach a launch without Custom, the bare
    /// workspace, as they reach one with it.
    #[test]
    fn the_workspace_has_the_stock_theme_s_own_faces() {
        let mut vm = romacs_vm::Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        crate::startup::initialize(&mut vm).unwrap();
        let attribute = |vm: &mut romacs_vm::Vm, face: &str, key: &str| {
            vm.eval_source(&format!("(internal-get-lisp-face-attribute '{face} {key})")).unwrap().display().unwrap()
        };
        assert_eq!(attribute(&mut vm, "mode-line-active", ":overline"), "\"#2e2922\"");
        assert_eq!(attribute(&mut vm, "mode-line", ":background"), "\"#1b1814\"");
        assert_eq!(attribute(&mut vm, "font-lock-variable-use-face", ":foreground"), "\"#d4c5a0\"");
        assert_eq!(attribute(&mut vm, "org-document-title", ":weight"), "bold");
    }

    /// A frame differing only in one chrome value paints differently, for
    /// the paint and the prompt host alike: its cursor's colour, a pane's
    /// corners or dimming, or a token of its style.
    #[test]
    fn a_chrome_value_alone_repaints() {
        let mut vm = romacs_vm::Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        crate::startup::initialize(&mut vm).unwrap();
        let painted = super::frame(&mut vm, false, 1200, 800).unwrap();
        assert!(super::frames_alike(&painted.snapshot, &painted.snapshot.clone()));
        let changes: [fn(&mut romacs_layout_input::FrameChrome); 5] = [
            |c| c.cursor = Some([1, 2, 3]), |c| c.radius += 1, |c| c.dim += 0.01,
            |c| c.style.band_radius += 1.0, |c| c.style.layer_radius += 1.0,
        ];
        for change in changes {
            let mut other = (*painted.snapshot).clone();
            change(&mut other.chrome);
            assert!(!super::frames_alike(&painted.snapshot, &other));
        }
        vm.eval_source("(let ((r (selected-frame))) (setq c (romacs--create-frame `((parent-frame . ,r) (cursor-color . \"#dc8a78\") (width . 30) (height . 2) (left . 10) (top . 10)))) (select-frame c))").unwrap();
        let before = super::frame(&mut vm, false, 1200, 800).unwrap();
        vm.eval_source("(modify-frame-parameters c '((cursor-color . \"#8839ef\")))").unwrap();
        let after = super::frame(&mut vm, false, 1200, 800).unwrap();
        assert!(!super::frames_alike(&before.snapshot, &after.snapshot));
    }

    /// A frame differing only in a pane header or its tab bar paints
    /// differently: a band's text alone repaints.
    #[test]
    fn a_frame_band_alone_repaints() {
        use romacs_layout_input::{PaneHeaderSnapshot, PaneHeaders, TabBarSnapshot, TextSlice};
        let mut vm = romacs_vm::Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        crate::startup::initialize(&mut vm).unwrap();
        let painted = super::frame(&mut vm, false, 1200, 800).unwrap();
        let text = |utf8: &str| TextSlice { extends: vec![], utf8: utf8.into(), face_runs: vec![], raw: vec![] };
        let bar = |utf8: &str| Some(PaneHeaders { faces: vec![], headers: vec![PaneHeaderSnapshot { window: 1, x: 0, y: 0, width: 1200, height: 20,
            text: text(utf8), face: Default::default(), marks: Default::default(), shape: romacs_layout_input::HeaderShape::Pill, rule: None, accent: None }] });
        let tabs = |utf8: &str| Some(TabBarSnapshot { height: 20, text: text(utf8), face: Default::default(), faces: vec![] });
        let mut base = (*painted.snapshot).clone();
        (base.pane_headers, base.tab_bar) = (bar(" main.rs  L1"), tabs("*scratch*"));
        let changes: [fn(&mut romacs_layout_input::FrameSnapshot); 4] = [
            |f| f.pane_headers.as_mut().unwrap().headers[0].text.utf8 = " main.rs  L2".into(),
            |f| f.pane_headers = None,
            |f| f.tab_bar.as_mut().unwrap().text.utf8 = "*Messages*".into(),
            |f| f.tab_bar = None,
        ];
        assert!(super::frames_alike(&base, &base.clone()));
        for change in changes {
            let mut other = base.clone();
            change(&mut other);
            assert!(!super::frames_alike(&base, &other));
        }
    }

    /// Selecting the buffer a window already shows resets its end, though its
    /// frame stays equal; keeping the paint must keep `window-end' too.
    #[test]
    fn a_kept_paint_keeps_its_window_ends() {
        let mut vm = romacs_vm::Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        crate::startup::initialize(&mut vm).unwrap();
        vm.eval_source("(erase-buffer) (let ((i 0)) (while (< i 300) (insert \"a long line of text\\n\") (setq i (1+ i)))) (goto-char 1)").unwrap();
        let painted = super::frame(&mut vm, false, 1200, 800).unwrap();
        let cursor = painted.selected.map(|id| (id, super::cursor_colour(&painted.snapshot)));
        let (_, ends) = romacs_layout::LayoutEngine::new().unwrap().layout_frame(&painted.snapshot, 1, cursor).unwrap();
        vm.display_apply_layout(&ends).unwrap();
        let end = vm.eval_source("(window-end)").unwrap().display().unwrap();
        assert_ne!(end, vm.eval_source("(point-max)").unwrap().display().unwrap(), "the window shows part of the buffer");
        let shown = super::Shown { frame: painted, ends, presentation: 1, tab_bar: vec![] };
        vm.eval_source("(romacs-select-buffer (current-buffer))").unwrap();
        let next = super::frame(&mut vm, false, 1200, 800).unwrap();
        assert!(super::changed_frame(&mut vm, &shown, next, 1, false).unwrap().is_none(), "the frame did not change");
        assert_eq!(vm.eval_source("(window-end)").unwrap().display().unwrap(), end);
    }
}

/// What one paint shows: the windows and which of them has the cursor.
struct Frame {
    /// Shared with the prompt host's record of what is on screen
    /// (`record_painted`).
    snapshot: std::rc::Rc<romacs_layout_input::FrameSnapshot>,
    selected: Option<u64>,
    /// The text animations drawn over it (`Vm::text_animations').
    animations: Vec<(u64, romacs_display_protocol::text_animation::TextAnimation)>,
}

/// Equal frames paint identically, so an equal one needs no repaint.
/// `buffer_version` is left out: it is the VM's conservative redraw signal,
/// which also moves when nothing shown changed (a `save-excursion` restoring
/// point), and layout never reads it.
impl PartialEq for Frame {
    fn eq(&self, other: &Self) -> bool {
        self.selected == other.selected && frames_alike(&self.snapshot, &other.snapshot)
            && self.animations == other.animations
    }
}

/// Whether frames A and B paint identically; the prompt host (prompt.rs)
/// asks it too.
pub(crate) fn frames_alike(a: &romacs_layout_input::FrameSnapshot, b: &romacs_layout_input::FrameSnapshot) -> bool {
    let windows_alike = |a: &[romacs_layout_input::PlacedWindowSnapshot], b: &[romacs_layout_input::PlacedWindowSnapshot]| a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| (a.x, a.y, a.buffer_id) == (b.x, b.y, b.buffer_id) && paints_alike(&a.snapshot, &b.snapshot));
    a.id == b.id && a.font_selection == b.font_selection
        && a.font_alternatives == b.font_alternatives && a.fontsets == b.fontsets && (a.width, a.height, a.background_alpha) == (b.width, b.height, b.background_alpha)
        && a.no_font == b.no_font
        && a.chrome == b.chrome
        // The frame's own bands: the pane headers and the tab bar.
        && a.pane_headers == b.pane_headers && a.tab_bar == b.tab_bar
        && windows_alike(&a.windows, &b.windows)
        && a.children.len() == b.children.len()
        && a.children.iter().zip(&b.children).all(|(a, b)| (a.id, a.x, a.y, a.width, a.height, a.border, a.border_color, a.background, a.background_alpha, a.radius)
            == (b.id, b.x, b.y, b.width, b.height, b.border, b.border_color, b.background, b.background_alpha, b.radius)
            && a.selection == b.selection && a.cursor_color == b.cursor_color && windows_alike(&a.windows, &b.windows))
}

fn paints_alike(a: &romacs_layout_input::WindowSnapshot, b: &romacs_layout_input::WindowSnapshot) -> bool {
    a.lays_out_like(b) && a.cursor_off == b.cursor_off
}

/// What the live loop last painted: the frame, the window ends its layout
/// reported, and the presentation that showed it.
struct Shown {
    frame: Frame,
    ends: Vec<romacs_vm::WindowEnd>,
    presentation: u64,
    /// The painted tab bar's characters: each one's left edge and width.
    tab_bar: Vec<(f32, f32)>,
}

/// The frame to paint after a batch, or None when the paint on screen still
/// shows it: equal, and still the latest presentation. A prompt read in the
/// middle of a command presents over that paint and advances PRESENTATION,
/// so the frame after the prompt is painted even when nothing else changed.
/// A kept paint's window ends are applied again: a command can drop them
/// without changing the frame (`set-window-buffer' to the buffer shown), and
/// the same frame lays out to the same ends.
fn changed_frame(vm: &mut Vm, shown: &Shown, next: Frame, presentation: u64, force: bool) -> Result<Option<Frame>, String> {
    if force || shown.presentation != presentation || shown.frame != next { return Ok(Some(next)); }
    vm.display_apply_layout(&shown.ends)?;
    Ok(None)
}

/// Service ready process output and ripe non-idle timers when an unread batch
/// yields its budget, without entering Emacs idle mode or blocking.
fn service_non_idle(vm: &mut Vm, waits: &mut romacs_vm_gui::turn_waits::TurnWaits) -> Result<bool, String> {
    vm.timer_stop_idle();
    let process_ran = !vm.eval_source("(and (fboundp 'romacs--process-idle) (romacs--process-idle))")?.is_nil();
    // Ensure a process filter cannot leave idleness active before running ordinary timers.
    vm.timer_stop_idle();
    let timer_ran = if vm.next_timer_deadline()?.is_some_and(|left| left.is_zero()) {
        timers::timer_turns(vm, waits)?
    } else {
        false
    };
    Ok(process_ran || timer_ran)
}

/// Run non-command Lisp (idle pass, timers, or unread-yield servicing) with
/// `Lent` presentation handoff and non-command busy state. Returns `Ok(None)`
/// when a native window close ended the session during the pass.
fn run_non_command<T>(
    vm: &mut Vm,
    host: &std::rc::Rc<std::cell::RefCell<prompt::Shared>>,
    lent: Lent<'_>,
    sender: &PaintSender,
    run: impl FnOnce(&mut Vm) -> Result<T, String>,
) -> Result<Option<Result<T, String>>, String> {
    let Lent { live, width, height } = lent;
    let (result, closed) = Lent { live, width, height }.run(host, |_| {
        vm.enter_non_command_busy();
        let result = run(vm);
        leave_evaluator_busy(vm, sender);
        result
    });
    if closed && close_window(vm, host, Lent { live, width, height })? {
        return Ok(None);
    }
    Ok(Some(result))
}

/// Service ready process output and ripe ordinary timers after an unread
/// batch spent its budget, syncing echo and redisplay state. Returns an exit
/// if a window close or `romacs-gui-quit-requested` ended the session.
fn service_unread_yield(
    vm: &mut Vm,
    host: &std::rc::Rc<std::cell::RefCell<prompt::Shared>>,
    lent: Lent<'_>,
    waits: &mut romacs_vm_gui::turn_waits::TurnWaits,
    trigger: &mut trigger::Trigger,
    previous: &Shown,
    sender: &PaintSender,
) -> Result<Option<exit::Exit>, String> {
    let Lent { live, width, height } = lent;
    let Some(serviced) = run_non_command(vm, host, Lent { live, width, height }, sender, |vm| {
        service_non_idle(vm, waits)
    })? else {
        return Ok(Some(exit::Exit::new("window-close", "", 0)));
    };
    let ran = serviced.unwrap_or_else(|error| {
        let _ = echo::show(vm, &format!("Timer: {error}"));
        true
    });
    if ran {
        echo::sync_current_message(vm)?;
        trigger.after_lisp(vm, false, live, previous, sender, host)?;
    }
    if vm.variable_non_nil("romacs-gui-quit-requested") == Some(true) {
        return Ok(Some(exit::Exit::new("gui-quit", "", 0)));
    }
    Ok(None)
}

fn frame(vm: &mut Vm, g1: bool, width: u32, height: u32) -> Result<Frame, String> {
    let snapshot = snapshot(vm, g1, width, height)?;
    snapshot_dump::dump(&snapshot);
    let selected = selected_window::id(vm, &snapshot)?;
    let animations = if g1 { vec![] } else { vm.text_animations()? };
    Ok(Frame { snapshot: std::rc::Rc::new(snapshot), selected, animations })
}

fn snapshot(vm: &mut Vm, g1: bool, width: u32, height: u32) -> Result<romacs_layout_input::FrameSnapshot, String> {
    if g1 {
        // Preserve G1's explicitly full-height legacy selected-window fixture.
        Ok(romacs_layout_input::FrameSnapshot { font_selection: vm.font_selection_state(),
            font_alternatives: vm.font_alternative_state()?, fontsets: vm.fontset_state(), no_font: Default::default(),
            id: 1, width: 400, height: 300,
            background_alpha: 1.0, children: vec![], tab_bar: None, chrome: Default::default(), pane_headers: None, windows: vec![romacs_layout_input::PlacedWindowSnapshot {
                buffer_id: None,
                x: 0, y: 0, snapshot: vm.display_snapshot(400, 300)?,
            }],
        })
    } else { vm.frame_snapshot(width, height) }
}

/// `--help`.
const USAGE: &str = "\
usage: romacs-vm-gui [--loadup | --gnu-lisp | --no-gnu-lisp] [OPTION...] [FILE...]
  --version             print the Romacs release and exit
  --loadup              run GNU's loadup chain; a live launch boots from its world
  --world-store DIR     keep worlds in DIR (default $XDG_CACHE_HOME/romacs/worlds)
  --world-build         prepare the live and batch worlds without opening
                        a window, then exit. Before --batch, prepare only
                        the batch world in the selected store.
  --world-census        print what the base world of a live --loadup launch
                        holds, kind by kind (JSON), reading the store only
  --world-reset         forget the store's failed builds and what builds could
                        not capture, so the next launch builds again
  --world-reset=all     remove the store's worlds and files altogether
  --geometry WxH        the window's size
  -Q, -q, --no-init     do not load the user's init file
  -l, --load FILE       load FILE after the init, in order with the files
  -f, --funcall FUNC    call FUNC (as a command when it is one) there
  --eval EXPR           evaluate EXPR there
  --restore IMAGE       restore the session image IMAGE (`romacs-restart') there
  --batch ARG...        GNU's `emacs --batch ARG...', from a batch world of its own
                        once one is prepared in an existing store
  --compile-lisp FILE   compile FILE into the compiled-Lisp store (what a
                        compiled load runs on a miss)
  --compile-lisp-tree [--jobs N]  compile the installation's Lisp into its
                        compiled-Lisp store ahead of use, N at a time (default 4)
  ROMACS_WORLD=off      boot from source, without a world
  ROMACS_COMPILED_LISP=on|off  load GNU-compiled-kind files through compiled
                        artifacts (default: on in a live session, off in --batch)
  ROMACS_DIAGNOSTICS=1  print each paint, message, the render thread's frame counters
                        and the loadup tables on stderr (harnesses)
  ROMACS_SNAPSHOT_DUMP=FILE  append each frame redisplay publishes to FILE, one
                        line, face handles resolved (harnesses comparing builds)
  ROMACS_RENDER_STALL_MS=N  call a paint the window has not drawn in N ms
                        stalled (default 2000): editing goes on, once told
";

/// A session marks on several threads. Only sessions ask: an isolate worker
/// and the tools may fork, and must hold no thread.
fn use_collector_threads() {
    romacs_vm::set_gc_workers(std::thread::available_parallelism().map_or(1, |n| n.get()).min(8));
}

fn main() {
    // The Vulkan driver reads it when the display makes its instance.
    if let Some(perftest) = romacs_renderer_wgpu::gpu_policy::radv_perftest(std::env::var("RADV_PERFTEST").ok().as_deref()) {
        // SAFETY: main's first statement, so no thread this program
        // starts exists yet. Of what runs before main, only the
        // allocator's constructor can start a thread: it reads its
        // configuration from the environment on this thread and returns,
        // and the purge thread it can be asked to start
        // (`background_thread`) never reads or writes the environment.
        // So nothing touches it concurrently.
        unsafe { std::env::set_var("RADV_PERFTEST", perftest) };
    }
    let isolate = std::env::args_os().nth(1).is_some_and(|arg| arg == "--isolate");
    romacs_vm::set_document_host(Box::new(documents::Host::new(isolate)));
    // Its workers, and itself as one, are this build (`ROMACS_BUILD_ID`,
    // build.rs): a worker whose hello names another is refused.
    romacs_vm::isolate_set_build_id(env!("ROMACS_BUILD_ID"));
    // A session's every end says why (exit.rs); other modes keep their own.
    let end = match std::panic::catch_unwind(run) {
        Ok(Ok(None)) => return,
        Ok(Ok(Some(end))) => end,
        Ok(Err(error)) if exit::installed() => exit::Exit::new("startup-error", error, 1),
        Ok(Err(error)) => {
            eprintln!("romacs-vm-gui: {error}");
            std::process::exit(1);
        }
        Err(_) if exit::installed() => exit::panicked("main thread"),
        Err(payload) => std::panic::resume_unwind(payload),
    };
    exit::finish(end)
}
/// The session's end, when this process ran one.
fn run() -> Result<Option<exit::Exit>, String> {
    // `--server NAME': a client of that server (client.rs), not a session.
    let argv: Vec<String> = std::env::args().skip(1).filter(|arg| !romacs_vm::host::launch_services_argument(arg)).collect();
    if client::selected(&argv) { std::process::exit(client::main(&argv)); }
    if argv.first().map(String::as_str) == Some("--server-exited") { std::process::exit(client::exited(&argv)); }
    if argv.first().map(String::as_str) == Some("--restart-supervise") { std::process::exit(restart::supervise(&argv)); }
    romacs_vm::host::catch_user_signals().map_err(|e| format!("user signals: {e}"))?;
    grammars::register();
    // Fontconfig's configuration loads and the bundled fonts register on a
    // helper while the window and the world open; each font resolver waits
    // for them (`bundled_fonts::bundled_fonts_registered`).
    bundled_fonts::register_bundled_fonts_soon();
    let mut args = argv.into_iter();
    let mut serve = None;
    let mut serve_frame = false;
    let mut serve_landing = false;
    let mut socket = None;
    let mut floor = None;
    let mut force_gc = false;
    let mut g1 = false;
    let mut geometry = None;
    let mut live = true;
    let mut trace_latency = false;
    let mut trace_scene = false;
    let mut load_user_init = true;
    let mut quick = false;
    // Default: VM2's workspace, but Romacs.app's, started with no arguments, runs GNU's Lisp as bin/romacs does.
    // Running loadup.el by default was measured and reverted: launch-to-ready 0.13s -> 0.95s (median of 5)
    // with zero journey steps gained and zero journey keys taken over by GNU (evidence/loadup/LOADUP.md).
    let mut launch = if romacs_vm::host::in_app_bundle() { startup::Launch::Loadup } else { startup::Launch::Workspace };
    let mut world_store = None;
    let mut world_reset = None;
    let mut world_build = false;
    let mut world_census = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--world-build" => world_build = true,
            "--world-census" => world_census = true,
            // The server a client started (client.rs): no window until a client asks.
            // It is GNU's daemon (`--fg-daemon=NAME') from here: `daemonp'.
            "--serve" => {
                let name = client::server_name(&args.next().ok_or("--serve needs a NAME")?)?;
                romacs_vm::host::set_daemon(&name);
                serve = Some(name);
            }
            // The client that starts a server and asks for its window: the
            // window comes up while the world restores, as a session's does.
            "--serve-frame" => serve_frame = true,
            // Its client has nothing to visit: the first paint is the landing.
            "--serve-landing" => serve_landing = true,
            "--world-store" => world_store = Some(std::path::absolute(args.next().ok_or("missing world store")?).map_err(|e| e.to_string())?),
            // Waiting for a missing world to build is what a launch does
            // now; the flag stays accepted for the scripts that passed it.
            "--world-wait" => {}
            "--world-reset" => world_reset = Some(false),
            "--world-reset=all" => world_reset = Some(true),
            "--help" => { print!("{USAGE}"); return Ok(None); }
            "--version" => { println!("Romacs {}", env!("CARGO_PKG_VERSION")); return Ok(None); }
            "--wayland" => { socket = Some(args.next().ok_or("missing socket")?); live = false; },
            "--geometry" => geometry = Some(parse_geometry(&args.next().ok_or("missing geometry WIDTHxHEIGHT")?)?),
            "--live" => live = true,
            "-Q" => (quick, load_user_init) = (true, false),
            "--no-init" | "-q" | "-no-init-file" | "--no-init-file" => load_user_init = false,
            "--trace-latency" => trace_latency = true,
            "--trace-scene" => trace_scene = true,
            "--gc-floor" => {
                let value = args.next().ok_or("missing GC floor")?;
                floor = Some(value.parse::<usize>().map_err(|e| e.to_string())?);
            }
            "--gc-between-snapshot-and-paint" => force_gc = true,
            "--g1" => g1 = true,
            "--gnu-lisp" => launch = startup::Launch::GnuOnly,
            "--loadup" => launch = startup::Launch::Loadup,
            "--no-gnu-lisp" => launch = startup::Launch::Workspace,
            "--loadup-report" => return loadup_report(args.collect()).map(|()| None),
            "--batch" if world_build => {
                if romacs_vm::world::store::disabled() { return Err("--world-build with ROMACS_WORLD=off".into()); }
                let store = world_store.or_else(|| world::default_store(|name| std::env::var_os(name))).ok_or("no world store")?;
                return batch::prepare(store).map(|()| None);
            }
            "--batch" => {
                use_collector_threads();
                return batch::run(args.collect(), quick, world_store).map(|()| None);
            }
            "--compile-lisp-tree" => {
                let jobs = match (args.next().as_deref(), args.next()) {
                    (None, _) => 4,
                    (Some("--jobs"), Some(n)) => n.parse::<usize>().map_err(|e| format!("--jobs: {e}"))?,
                    _ => return Err("usage: --compile-lisp-tree [--jobs N]".into()),
                };
                return batch::compile_lisp_tree(jobs).map(|()| None);
            }
            "--compile-lisp" => {
                let file = args.next().ok_or("--compile-lisp needs a FILE")?;
                return batch::compile_lisp(file.into(), world_store).map(|()| None);
            }
            // A worker's own end is its spawner's to report; its failure says why here.
            // The versions of terminal helper this build's sessions read: what
            // a session about to restart into this build asks first.
            "--terminal-versions" => {
                let versions = romacs_vm_gui::terminal::proto::VERSIONS;
                println!("{} {}", versions.start(), versions.end());
                return Ok(None);
            }
            // A terminal's helper process (terminal/helper.rs): no VM, no display.
            "--terminal-helper" => return Ok(romacs_vm_gui::terminal::helper::run(&args.next().unwrap_or_default()).err()
                                              .map(|error| exit::Exit::new("terminal-helper-error", error, 1))),
            "--isolate" => return Ok(isolate_worker::run(std::iter::once(arg).chain(args).collect()).err()
                                     .map(|error| exit::Exit::new("isolate-error", error, 1))),
            "--" => {
                startup::visit_at_startup("--");
                for file in args.by_ref() { startup::visit_at_startup(&file); }
            },
            option if startup::StartupOption::parse(option).is_some() => {
                startup::visit_at_startup(option);
                startup::visit_at_startup(&args.next().ok_or_else(|| format!("{option} needs an argument"))?);
            }
            // GNU's `--OPTION=VALUE' spelling of the same options.
            packed if packed.split_once('=').is_some_and(|(o, _)| o.starts_with("--") && startup::StartupOption::parse(o).is_some()) => {
                let (option, value) = packed.split_once('=').unwrap();
                startup::visit_at_startup(option);
                startup::visit_at_startup(value);
            }
            file if !file.starts_with('-') => startup::visit_at_startup(file),
            _ => return Err(format!("unknown option {arg}")),
        }
    }
    if let Some(everything) = world_reset {
        let store = world_store.or_else(|| world::default_store(|name| std::env::var_os(name))).ok_or("no world store to reset")?;
        let removed = romacs_vm::world::store::reset(&store, everything).map_err(|e| e.to_string())?;
        romacs_vm::host::event_line("romacs-world", &serde_json::json!({"event": "reset", "store": store, "everything": everything, "removed": removed}));
        return Ok(None);
    }
    use_collector_threads();
    TRACE_LATENCY.store(trace_latency, std::sync::atomic::Ordering::Relaxed);
    SCENE_DUMPS.store(!live || trace_scene, std::sync::atomic::Ordering::Relaxed);
    DIAGNOSTICS.store(!live || trace_scene || trace_latency || std::env::var_os("ROMACS_DIAGNOSTICS").is_some_and(|v| v == "1"),
                      std::sync::atomic::Ordering::Relaxed);
    // Batch and the isolates keep GNU's `noninteractive' messages on stderr.
    romacs_vm::host::set_messages_to_stderr(diagnostics());
    // A frame's cost in instructions, said per frame on the render thread.
    if std::env::var_os("ROMACS_DIAGNOSTICS").is_some_and(|v| v == "1") {
        romacs_display_protocol::meter::install(romacs_vm::host::instruction_count);
    }
    if trace_latency { romacs_display_runtime::paint_host::enable_key_latency_trace(); }
    // Startup phases, on the clock of this process's exec, under the trace.
    let mut phases = trace_latency.then(startup::Phases::from_exec);
    if let Some(phases) = &mut phases { phases.mark("main"); }
    let (width, height) = geometry.unwrap_or(if live { (1600, 1000) } else { (400, 300) });
    // --world-census: what the base world of this launch holds, kind by
    // kind, as JSON on standard output; the store is only read.
    if world_census {
        if !(live && launch == startup::Launch::Loadup) { return Err("--world-census needs a live --loadup launch".into()); }
        // As a launch finds its world: the store named, else the
        // installation's when it holds this launch's, else the user's.
        let user = || world::default_store(|name| std::env::var_os(name)).ok_or_else(|| "no world store".to_owned())
            .and_then(|store| world::census(&store));
        let census = match world_store {
            Some(store) => world::census(&store),
            None => world::installed_store().map(|store| world::census(&store)).filter(Result::is_ok).unwrap_or_else(user),
        };
        println!("{}", census?);
        return Ok(None);
    }
    // --world-build: the world this launch would boot from, made usable
    // (built here, or waited for), with no window, and a batch session's
    // beside it (batch.rs); then exit. What an installer runs so a user's
    // first launch and first batch session restore.
    if world_build {
        if !(live && launch == startup::Launch::Loadup) { return Err("--world-build needs a live --loadup launch".into()); }
        if romacs_vm::world::store::disabled() { return Err("--world-build with ROMACS_WORLD=off".into()); }
        let store = world_store.or_else(|| world::default_store(|name| std::env::var_os(name))).ok_or("no world store")?;
        world::prepare(&world::open(store.clone())?)?;
        batch::prepare_beside(store);
        return Ok(None);
    }
    // A live --loadup launch boots from its world, in --world-store or by
    // default in the user's cache (world::default_store), unless
    // ROMACS_WORLD=off. Its builder builds here, before any window; a launch
    // opens and maps the world on the evaluator's thread while this one
    // brings up the window and the GPU.
    let named_store = world_store.clone();
    let from_installed = named_store.is_none();
    let world_store = match (live && launch == startup::Launch::Loadup, romacs_vm::world::store::disabled()) {
        (true, false) => world_store.or_else(|| world::default_store(|name| std::env::var_os(name))),
        (true, true) => {
            romacs_vm::host::event_line("romacs-world", &serde_json::json!({"mode": "source", "reason": "ROMACS_WORLD=off"}));
            None
        }
        (false, _) => None,
    };
    if let Some(store) = world_store.as_ref().filter(|_| romacs_vm::world::store::building()) {
        world::build_here(&world::open(store.clone())?)?;
    }
    if live && launch == startup::Launch::Loadup && !romacs_vm::world::store::building() {
        batch::configure_compiled_lisp(named_store.as_deref(), true, None);
    }
    // The session from here: its every end says why.
    exit::install();
    let display = DisplaySelection::from_env(socket.as_deref().map(std::ffi::OsStr::new))?;
    if serve.is_some() && !live { return Err("--serve needs a live session".into()); }
    // A server runs GNU's server.el and its own Lisp on GNU's (romacs-server.el).
    if serve.is_some() && launch == startup::Launch::Workspace {
        return Err("--serve needs GNU's Lisp: --loadup or --gnu-lisp".into());
    }
    let title = if live { "romacs — VM" } else { "VM G1a" };
    let input_epoch = Instant::now();
    let (mut host, sender) = PaintHost::new(&display, width, height, title.into(), serve.is_some())?;
    // X11 window managers place the default size as asked, larger than a
    // small screen: with no size given, it fills the screen instead.
    if live && geometry.is_none() && display.wayland_socket().is_none() { host.maximize_primary(); }
    // A live session's C-g quits a busy evaluator out of band (quit.rs).
    let quit = live.then(|| std::sync::Arc::new(romacs_vm::QuitSignal::new()));
    if let Some(quit) = &quit { host.set_input_interrupt(std::sync::Arc::new(quit::QuitHook(quit.clone(), sender.input_cutoff().clone()))); }
    if let Some(phases) = &mut phases { phases.mark("window"); }
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let start = phases.as_ref().map(startup::Phases::start);
    let serving = serve.is_some();
    let mut early_window = match &serve {
        Some(_) if serve_frame => Some(sender.realize(romacs_display_runtime::paint_host::INITIAL_FRAME, width, height, "romacs".into())?),
        _ => None,
    };
    let worker = spawn_evaluator(move || {
        if let Some(start) = start { startup::begin_phases(start); }
        // The main VM's one-second rule, watched from its start (watchdog.rs).
        if live && let Some(threshold) = romacs_vm_gui::watchdog::threshold() { romacs_vm_gui::watchdog::start(threshold, input_epoch); }
        let sender = std::sync::Arc::new(sender);
        // The launch screen, from the window's first moment until the
        // session's first frame (loading.rs), in the font the session's
        // default face will have; a server shows it in the window a client
        // asked for at its start. Its painter says whether its first frame
        // painted; the world opens meanwhile.
        let loading = if live && (!serving || serve_frame) {
            let started = loading::start(sender.clone(), width, height, world::LaunchFont::session().screen(), loading::profile_path());
            if let Err(error) = &started {
                romacs_vm::host::event_line("romacs-world", &serde_json::json!({"event": "loading-frame", "painted": false, "error": error}));
            }
            started.ok()
        } else { None };
        // The installation's world serves first, unless a store was named:
        // its installer built it, and a launch only reads it (world::installed).
        let (installed, installed_vm) = match world_store.as_ref().filter(|_| from_installed).and_then(|_| world::installed()) {
            Some((world, vm, carry)) => (Some(world), Some((vm, carry))),
            None => (None, None),
        };
        // A store that cannot be used boots from source, and says so once
        // the session is up (`world::store_warning_form`).
        let mut store_problem = None;
        let world = world_store.filter(|_| installed.is_none()).and_then(|store| match world::open(store) {
            Ok(world) => Some(world),
            Err(reason) => {
                romacs_vm::host::event_line("romacs-world", &serde_json::json!({"mode": "source", "reason": reason}));
                store_problem = Some(reason);
                None
            }
        });
        startup::mark_phase("world-open");
        let restored = installed_vm.or_else(|| world.as_ref().and_then(|world| world::launch(world, |reason| {
            // Said on stderr too, so a launcher sees it whether or not a
            // window can, with why the world was not usable.
            romacs_vm::host::event_line("romacs-world", &serde_json::json!({"event": "preparing", "message": loading::FIRST_START, "reason": reason}));
            loading::step("world-build", loading::FIRST_START);
        })));
        // The world this launch booted from, which its worker isolates adopt.
        let isolate_world = installed.as_ref().or(world.as_ref())
            .map(|w| (w.store.clone(), w.key.iter().map(|b| format!("{b:02x}")).collect::<String>()));
        // Bounding the store waits for the first frame, on a thread of its own.
        let prune = world.map(|current| move || { std::thread::spawn(move || {
            if let Ok(deleted) = current.prune() && !deleted.is_empty() {
                romacs_vm::host::event_line("romacs-world", &serde_json::json!({"event": "pruned", "worlds": deleted}));
            }
        }); });
        startup::mark_phase(if restored.is_some() { "world-restored" } else { "world-none" });
        // What both loops share (prompt.rs), the launch screen with it: a
        // startup that fails keeps its screen (`hold_failed_startup`).
        let host = std::rc::Rc::new(std::cell::RefCell::new(prompt::Shared { presentation: 1, loading, ..Default::default() }));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            evaluate(&sender, &display, floor, force_gc, g1, live, launch, width, height, load_user_init, quick, restored,
                     isolate_world, store_problem, &host, quit, prune, serve, serve_landing, &mut early_window)
        }));
        let (end, failed) = evaluator_end(result);
        let error = failed.then(|| end.detail.clone());
        // The end goes first: dropping the sender closes the window, and
        // the window's end lets the main thread look for it.  A failed
        // startup's screen waits for its window and holds after it, so a
        // display that ends meanwhile still ends the session with it.
        let screen = send_end_then(&result_tx, Ended { held: failed, end },
                                   || error.and_then(|error| failed_screen(&host, &mut early_window, &error)));
        if let Some(screen) = screen { hold_failed_startup(screen, &sender, &host); }
        // A screen still up stops before the window goes: its painter holds it.
        drop(host);
        drop(sender);
    })?;
    host.run(Box::new(move |host| end_session(host, &result_rx, worker)))
}

/// End the session whose event loop ended as HOST. An end the evaluator
/// caused was sent on RESULT_RX before the loop could end; any other leaves
/// it running. Native startup failure must not join an evaluator blocked in
/// stdin; an ended one, WORKER, is joined, as its VM's drop kills its children.
fn end_session(host: exit::LoopEnd, result_rx: &std::sync::mpsc::Receiver<Ended>, worker: std::thread::JoinHandle<()>) -> std::convert::Infallible {
    let wait = if exit::evaluator_ended(&host) { std::time::Duration::from_secs(2) } else { std::time::Duration::ZERO };
    let verdict = match result_rx.recv_timeout(wait) {
        Ok(Ended { end, held: true }) => exit::Verdict::Ended(end),
        Ok(Ended { end, held: false }) => worker.join().map_or(exit::Verdict::Panicked, |()| exit::Verdict::Ended(end)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => exit::Verdict::Panicked,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => exit::Verdict::Running,
    };
    exit::finish(exit::session(host, verdict))
}

/// The evaluator's end, as the main thread gets it.
struct Ended {
    end: exit::Exit,
    /// A failed startup's, sent before its screen waits for its window and
    /// holds (`hold_failed_startup`): its thread, which has no VM left to
    /// drop and may wait on the user, is not joined.
    held: bool,
}

/// Send END to the main thread, then WAIT (a failed startup's screen
/// waiting for its window): the end is there whatever ends the display
/// during the wait.
fn send_end_then<T>(result_tx: &std::sync::mpsc::Sender<Ended>, end: Ended, wait: impl FnOnce() -> T) -> T {
    let _ = result_tx.send(end);
    wait()
}

#[cfg(test)]
mod send_end_tests {
    use super::*;

    #[test]
    fn a_failed_startup_s_end_is_sent_before_its_screen_waits() {
        let (sent, ends) = std::sync::mpsc::channel();
        let end = Ended { held: true, end: exit::Exit::new("evaluator-error", "x", 1) };
        let found = send_end_then(&sent, end, || ends.try_recv().ok());
        let found = found.expect("the end was there when the wait began");
        assert!(found.held);
        assert_eq!(found.end, exit::Exit::new("evaluator-error", "x", 1));
    }

    #[test]
    fn non_idle_service_runs_ordinary_timers_and_process_output_without_idling() {
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(non_idle_service_body)
            .unwrap()
            .join()
            .unwrap();
    }

    fn non_idle_service_body() {
        let (mut vm, loadup) = test_world::chain(test_world::Boot {
            echo_area: true,
            ..test_world::Boot::GNU_ONLY
        });
        test_home::private_home(&mut vm, "non-idle-service");
        startup::resume_loadup(&mut vm, startup::Launch::GnuOnly, loadup).unwrap();
        vm.set_host_parking(true);
        let printed = |vm: &mut Vm, source: &str| vm.eval_source(source).unwrap().display().unwrap();
        printed(
            &mut vm,
            "(setq timer-list nil timer-idle-list nil probe nil proc-out nil
                   unread-command-events (list ?a))
             (run-with-timer 0 nil (lambda () (push 'ordinary probe)))
             (run-with-idle-timer 0 nil (lambda () (push 'idle probe)))
             (make-process :name \"non-idle-echo\"
                           :command '(\"sh\" \"-c\" \"printf hi\")
                           :filter (lambda (_ s) (push s proc-out)))",
        );
        let mut waits = romacs_vm_gui::turn_waits::TurnWaits::default();
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let mut ran_any = false;
        while printed(&mut vm, "proc-out") == "nil" && Instant::now() < deadline {
            if service_non_idle(&mut vm, &mut waits).unwrap() {
                ran_any = true;
            } else {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        assert!(ran_any, "ordinary timer and/or process output should run");
        assert_eq!(printed(&mut vm, "probe"), "(ordinary)", "only non-idle timer ran");
        assert_eq!(printed(&mut vm, "proc-out"), "(\"hi\")", "ready process output ran");
        assert_eq!(printed(&mut vm, "(current-idle-time)"), "nil", "must not enter idle mode");
        assert!(vm.unread_pending(), "unread events remain queued");

        // Once unread drains and the normal idle path runs, the idle timer fires.
        vm.clear_unread_events();
        let _ = timers::idle(&mut vm, false).unwrap();
        assert!(timers::timer_turns(&mut vm, &mut waits).unwrap());
        assert_eq!(printed(&mut vm, "probe"), "(idle ordinary)");
    }
}

/// How often a failed startup's screen looks for a termination signal,
/// whose wake went with the session.
const FAILED_SIGNAL_LOOK: std::time::Duration = std::time::Duration::from_millis(250);

/// Startup failed with ERROR: its launch screen, taken from HOST and saying
/// so.  There is one before the session's first paint takes the window,
/// and only while that window shows: a server's window that Lisp hid
/// shows nothing, and no close would come for it.  A server's window asked
/// for at its start (`early_window`, not yet taken while the screen is
/// up) is waited for as the session waits for it: one never made shows
/// nothing either.
fn failed_screen(host: &std::cell::RefCell<prompt::Shared>, early_window: &mut Option<crossbeam_channel::Receiver<Result<(), String>>>,
                 error: &str) -> Option<loading::Loading> {
    // No screen to show: no wait for a window to show it in.
    host.borrow().loading.as_ref().filter(|loading| loading.shown())?;
    // A window asked for at the start is not yet shown, only being made.
    let early = early_window.take().map(|ready| made(&ready));
    if early == Some(false) { return None; }
    let screen = { let mut shared = host.borrow_mut(); if early.is_some() || shared.window_shown() { shared.loading.take() } else { None } }?;
    loading::fail(error, startup::first_noted_lisp_error().as_deref());
    Some(screen)
}

/// Whether the window READY answers for was made within the 30 s the
/// session would wait; a termination signal ends the wait.
fn made(ready: &crossbeam_channel::Receiver<Result<(), String>>) -> bool {
    let deadline = Instant::now() + std::time::Duration::from_secs(30);
    while Instant::now() < deadline && romacs_vm::host::termination_signal(true).is_none() {
        match ready.recv_timeout(FAILED_SIGNAL_LOOK) {
            Ok(made) => return made.is_ok(),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return false,
        }
    }
    false
}

/// Keep a failed startup's SCREEN until the user closes the window, a
/// termination signal comes, or the display goes.  Nothing is retried.
fn hold_failed_startup(screen: loading::Loading, sender: &PaintSender, host: &std::cell::RefCell<prompt::Shared>) {
    let mut closed = { let shared = host.borrow(); shared.closed || shared.pending.iter().any(prompt::closes) };
    while !closed && romacs_vm::host::termination_signal(true).is_none() {
        closed = match host_wait::wait(sender.input(), &crossbeam_channel::never(), Some(FAILED_SIGNAL_LOOK), &[]) {
            host_wait::Wake::Input(event) => prompt::closes(&event),
            host_wait::Wake::Closed => true,
            host_wait::Wake::Native | host_wait::Wake::Process | host_wait::Wake::Timeout => false,
        };
    }
    drop(screen);
}
/// `--loadup-report [EXPR...]`: run `--loadup`'s GNU Lisp chain exactly as
/// the GUI's startup does, on the same 64 MiB evaluator, with no window; print
/// the per-site table, then each EXPR evaluated in that VM and its printed value.
fn loadup_report(exprs: Vec<String>) -> Result<(), String> {
    spawn_evaluator(move || -> Result<(), String> {
        let mut vm = Vm::new();
        let report = startup::drive_loadup(&mut vm, &startup::lisp_dir())?;
        print!("{}", report.table());
        eprintln!("romacs: {} ({:.1}s); GNU's dump would stop at {}", report.status(), report.seconds,
                  report.gnu_would_stop().unwrap_or_else(|| "nothing".into()));
        for expr in exprs {
            let printed = vm.eval_source(&expr).and_then(|v| v.display());
            println!("eval\t{expr}\t{}", match printed { Ok(p) => p, Err(e) => format!("ERROR {e}") });
        }
        Ok(())
    })?.join().map_err(|_| "evaluator panicked".to_owned())?
}
/// A command's end: its bell, and under diagnostics its reply, a harness
/// protocol (a daily session's log keeps no record of its commands, signals
/// or messages).
fn report_command(outcome: romacs_vm::CommandOutcome, presentation: u64) -> Result<(), String> {
    if outcome.bell { eprint!("\x07"); }
    if !diagnostics() { return Ok(()); }
    if let Some(message) = &outcome.message { eprintln!("{message}"); }
    reply(json!({"native_command":outcome.command,"signal":outcome.signal.map(|s|json!({"condition":s.condition,"data":s.data})),
        "bell":outcome.bell,"message":outcome.message,"presentation":presentation}))
}
fn reply(value: Json) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{value}").map_err(|e| e.to_string())?;
    out.flush().map_err(|e| e.to_string())
}
/// The loop's one input queue, the prompt host's (`prompt::Shared`): every
/// read takes its keys from here and leaves what it does not use here, so
/// none is lost wherever the Lisp that reads runs. Borrowed for one step,
/// never across Lisp.
fn queue(host: &std::cell::RefCell<prompt::Shared>) -> std::cell::RefMut<'_, std::collections::VecDeque<InputEvent>> {
    std::cell::RefMut::map(host.borrow_mut(), |shared| &mut shared.pending)
}
fn activate(sender: &PaintSender, presentation: u64, host: &std::cell::RefCell<prompt::Shared>) -> Result<(), String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let wait = deadline.saturating_duration_since(std::time::Instant::now());
        match sender
            .input()
            .recv_timeout(wait)
            .map_err(|e| e.to_string())?
        {
            InputEvent::PresentationActivated {
                presentation: actual,
                ..
            } if actual == presentation => return Ok(()),
            InputEvent::WindowClose { .. } => return Err("window closed".into()),
            event => queue(host).push_back(event),
        }
    }
}
/// How a paint waits for its render before it says so.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// Every live paint. The evaluator never waits for drawing.
    No,
    /// Nonselected window. Its paint has no input receipt.
    Peer,
    /// The oracle transport promises a drawn frame within 30 seconds.
    Rendered,
}

/// `--gc-between-snapshot-and-paint`: collect before PRESENTATION's paint
/// and check a rooted witness survived and moved.
fn collect_with_witness(vm: &mut Vm, presentation: u64, floor: Option<usize>) -> Result<(), String> {
    // Only this explicit root is retained. The snapshot has no heap handles.
    vm.set_collection_floor(1_000_000);
    let witness = vm.eval_source("(progn (vector 9) (copy-sequence \"g1a-gc-witness\"))")?;
    // Debug prints the tagged bits: observable, never usable as a handle.
    let bits = format!("{witness:?}");
    let witness = witness.root();
    let before = vm.heap_stats().collections;
    vm.collect_garbage();
    let after = vm.heap_stats().collections;
    vm.set_collection_floor(floor.unwrap_or(1_000_000));
    let current = witness.get(vm)?;
    let moved = format!("{current:?}") != bits;
    if after <= before || !moved || current.display()? != "\"g1a-gc-witness\"" {
        return Err("forced collector did not preserve the rooted witness".into());
    }
    crate::diagnostic_line(&json!({"diagnostic":"gc-between-snapshot-and-paint","presentation":presentation,
        "collections_before":before,"collections_after":after,"witness_moved":moved})
    );
    Ok(())
}

/// What every paint of a session shares.
#[derive(Clone, Copy)]
struct Paints<'a> {
    sender: &'a PaintSender, images: &'a residency::Shared, host: &'a std::cell::RefCell<prompt::Shared>,
    force_gc: bool, floor: Option<usize>,
}

fn hex(color: romacs_display_protocol::Color) -> String {
    let channel = romacs_display_protocol::Color::linear_component_to_srgb_u8;
    format!("#{:02x}{:02x}{:02x}", channel(color.r), channel(color.g), channel(color.b))
}

fn paint(engine: &mut romacs_layout::LayoutEngine, vm: &mut Vm, paints: Paints, presentation: u64, shown: Frame, wait: Wait,
         timings: &mut Option<latency::Paint>) -> Result<Shown, String> {
    let Paints { sender, images, host, force_gc, floor } = paints;
    if force_gc { collect_with_witness(vm, presentation, floor)?; }
    let layout_start = Instant::now();
    let (snapshot, selected) = (&shown.snapshot, shown.selected);
    let cursor = selected.map(|selected| (selected, cursor_colour(snapshot)));
    let (frame, mut ends) = engine.layout_frame(snapshot, presentation, cursor)?;
    let (children, child_ends) = engine.layout_children(snapshot, presentation, cursor)?;
    ends.extend(child_ends);
    let layout_ns = layout_start.elapsed().as_nanos();
    let diagnostic_start = Instant::now();
    let resolved_fonts = frame.fonts.len();
    if diagnostics() { crate::diagnostic_line(&json!({"diagnostic":"cursor-publication", "presentation":presentation,
        "cursors":frame.window_cursors.iter().map(|c| json!({"window":c.window_id.get(),"x":c.x,"y":c.y,"active":c.active,"color":hex(c.color)})).collect::<Vec<_>>(),
        // Point as a buffer byte: a window publishes its text from a base byte.
        "points":snapshot.windows.iter().map(|w| json!({"id":w.snapshot.id,"point_byte":vm.published_buffer_byte(w.snapshot.id, w.snapshot.point_byte)})).collect::<Vec<_>>() })); }
    let glyphs: Vec<_> = std::iter::once(&frame).chain(&children).filter(|_| SCENE_DUMPS.load(std::sync::atomic::Ordering::Relaxed)).flat_map(|frame| {
        let (id, origin) = (frame.frame_placement.frame().get(), frame.frame_placement.outer_in_parent());
        frame.glyphs().filter_map(move |glyph| {
            if let romacs_display_protocol::FrameGlyph::Char { char, composed, row_role, face_id, x, y, clip_rect, .. } = &glyph {
                let face = &frame.faces[face_id];
                Some(json!({"char":char,"composed":composed,"role":format!("{row_role:?}"),"foreground":hex(face.foreground),
                    "background":hex(face.background),"x":x + origin.x(),"y":y + origin.y(),"clip":clip_rect,"frame":id}))
            } else { None }
        })
    }).collect();
    let diagnostics_prepare_ns = diagnostic_start.elapsed().as_nanos();
    let tab_bar = romacs_layout::tab_bar_extents(&frame);
    let submit_start = Instant::now();
    images.borrow_mut().publish(sender, std::iter::once(&frame).chain(&children))?;
    if wait == Wait::Peer {
        sender.submit_scene(frame, children, placed_animations(&shown.animations, &ends), false)?;
    } else {
        vm.typing_submitted(&submit_scene_receipt(sender, (vm.typing_picture(snapshot).as_ref(), vm.typing_awaits_frame()), &ends, (frame, children), &shown.animations, presentation)?);
    }
    images.borrow_mut().retire_surfaces(sender)?;
    let submit_ns = submit_start.elapsed().as_nanos();
    let activation_start = Instant::now();
    if wait == Wait::Rendered { activate(sender, presentation, host)?; }
    let activation_ns = activation_start.elapsed().as_nanos();
    let wait_start = Instant::now();
    let render = || sender.wait_for_render(snapshot.id, presentation, std::time::Duration::from_secs(30));
    let diagnostic = match wait {
        Wait::No | Wait::Peer => None,
        Wait::Rendered => Some(render()?),
    };
    let wait_render_ns = wait_start.elapsed().as_nanos();
    let diagnostic_write_start = Instant::now();
    if diagnostics() { crate::diagnostic_line(&json!({"diagnostic":if diagnostic.is_some() { "paint" } else { "paint-submitted" },"presentation":presentation,
        "buffer_versions":snapshot.windows.iter().map(|w|w.snapshot.buffer_version).collect::<Vec<_>>(),"resolved_fonts":resolved_fonts,
        "unresolved_face_text_total":diagnostic.map(|sample| sample.unresolved_face_text_total)})
    ); }
    if SCENE_DUMPS.load(std::sync::atomic::Ordering::Relaxed) { crate::diagnostic_line(&json!({"diagnostic":"submitted-scene","frame":snapshot.id, "presentation":presentation,
        "vscroll_px":snapshot.windows.first().map(|w|w.snapshot.vscroll_px),"glyphs":glyphs})
    ); }
    if tracing() {
        crate::diagnostic_line(&json!({"diagnostic":if diagnostic.is_some() { "latency-paint" } else { "latency-submit" }, "presentation":presentation, "units":"ns",
            "layout_ns":layout_ns,"diagnostics_prepare_ns":diagnostics_prepare_ns,"submit_ns":submit_ns,
            "activation_ns":activation_ns,"wait_render_ns":wait_render_ns,
            "activation_and_render_ns":activation_ns + wait_render_ns,
            "diagnostics_write_ns":diagnostic_write_start.elapsed().as_nanos(),
            "render_semantics":"renderer-successful-submit-not-compositor-present",
            "timing_scope":"activation/wait split is scheduler-dependent; diagnostics_prepare includes cursor log; key total includes diagnostic writes and layout apply"}));
    }
    let diagnostics_write_ns = diagnostic_write_start.elapsed().as_nanos();
    let apply_start = tracing().then(Instant::now);
    vm.display_apply_layout(&ends)?;
    let layout_apply_ns = apply_start.map(|start| start.elapsed().as_nanos()).unwrap_or(0);
    let mode_line_start = tracing().then(Instant::now);
    for message in vm.take_display_diagnostics() {
        crate::diagnostic_line(&json!({"diagnostic":"mode-line","presentation":presentation,"message":message})
        );
    }
    if tracing() {
        *timings = Some(latency::Paint { layout_ns,
            diagnostic_ns: diagnostics_prepare_ns + diagnostics_write_ns + mode_line_start.unwrap().elapsed().as_nanos(),
            submit_ns, layout_apply_ns });
    }
    let shown = Shown { frame: shown, ends, presentation, tab_bar };
    Ok(if wait == Wait::Peer { shown } else { record_painted(&mut host.borrow_mut(), shown) })
}

/// SHOWN, which the loop just painted, recorded as what a prompt's
/// redisplay finds on screen (`prompt::Shared::unchanged`).
fn record_painted(shared: &mut prompt::Shared, shown: Shown) -> Shown {
    let frame = &shown.frame;
    shared.painted = Some((std::rc::Rc::clone(&frame.snapshot), frame.selected, shown.presentation, shown.ends.clone(), frame.animations.clone()));
    shown
}

/// EVENT as the command loop's input: the event to queue for the Lisp
/// reader, if LIVE, and the key or pointer it stands for. A pointer's is
/// nothing without a host keyboard, or outside the windows of PAINTED, where
/// the loop's own clicks have run; but a release ends a PRESSED one anywhere.
fn command_input(event: InputEvent, live: bool, painted: &romacs_layout_input::FrameSnapshot, pressed: bool) -> (Option<InputEvent>, Option<romacs_vm::CommandEvent>) {
    let read = native::reaches_reader(&event, Some(painted), pressed);
    if matches!(event, InputEvent::PositionedPointer(_)) && !(live && read) { return (None, None); }
    let raw = match &event {
        &InputEvent::Key { ref key, modifiers, pressed, emacs_frame_id } if live =>
            Some(InputEvent::Key { key: *key, modifiers, pressed, emacs_frame_id }),
        InputEvent::PositionedPointer(_) => Some(event.clone()),
        _ => None,
    };
    (raw, native::translate(event))
}

/// A mouse button event over the root frame's tab bar as the Lisp that
/// runs its binding (`romacs--tab-bar-click'): the column of the painted
/// character under the pointer, past the last one when none is.
fn tab_bar_click(shown: &Shown, event: &InputEvent) -> Option<String> {
    let InputEvent::PositionedPointer(romacs_display_runtime::thread_comm::PositionedPointerInput {
        position, action: romacs_display_runtime::thread_comm::PointerAction::Button { button, pressed, .. }, ..
    }) = event else { return None };
    let height = shown.frame.snapshot.tab_bar.as_ref()?.height as f32;
    if position.target_frame_id != shown.frame.snapshot.id || position.y < 0.0 || position.y >= height || !(1..=3).contains(button) { return None; }
    let column = shown.tab_bar.iter().position(|&(x, width)| position.x >= x && position.x < x + width).unwrap_or(shown.tab_bar.len());
    let kind = if *pressed { "down-mouse" } else { "mouse" };
    Some(format!("(romacs--tab-bar-click {column} '{kind}-{button})"))
}

struct PromptPaint {
    glyphs: usize,
    ends: Vec<romacs_vm::WindowEnd>,
    receipt: SubmissionReceipt,
    tab_bar: Vec<(f32, f32)>,
}

/// Lay out and submit a frame for a prompt waiting inside a command
/// (prompt.rs). The same cursor policy as `paint`; no VM access, because the
/// evaluator is suspended in Lisp and redisplay already ran in its own engine.
fn paint_prompt(
    engine: &mut romacs_layout::LayoutEngine,
    sender: &PaintSender,
    images: &residency::Shared,
    presentation: u64,
    (frame, snapshot): (Option<&romacs_vm::HostFrame<'_>>, &std::rc::Rc<romacs_layout_input::FrameSnapshot>),
) -> Result<PromptPaint, String> {
    let cursor = frame.map(|f| (f.selected, cursor_colour(snapshot)));
    let (glyphs, mut ends) = engine.layout_frame(snapshot, presentation, cursor)?;
    let (children, child_ends) = engine.layout_children(snapshot, presentation, cursor)?;
    ends.extend(child_ends);
    let count = glyphs.len();
    let observed = SCENE_DUMPS.load(std::sync::atomic::Ordering::Relaxed).then(|| {
        std::iter::once(&glyphs).chain(&children).flat_map(|frame| {
            let (id, origin) = (frame.frame_placement.frame().get(), frame.frame_placement.outer_in_parent());
            frame.glyphs().filter_map(move |glyph| {
                if let romacs_display_protocol::FrameGlyph::Char { char, row_role, x, y, clip_rect, .. } = &glyph {
                    Some(json!({"char":char,"role":format!("{row_role:?}"),"x":x + origin.x(),"y":y + origin.y(),"clip":clip_rect,"frame":id}))
                } else { None }
            })
        }).collect::<Vec<_>>()
    });
    images.borrow_mut().publish(sender, std::iter::once(&glyphs).chain(&children))?;
    let tab_bar = if frame.is_none() { romacs_layout::tab_bar_extents(&glyphs) } else { Vec::new() };
    let key = frame.map_or((None, false), |f| (f.typing.as_ref(), f.input));
    let receipt = submit_scene_receipt(sender, key, &ends, (glyphs, children), frame.map_or(&[], |f| &f.text_animations[..]), presentation)?;
    images.borrow_mut().retire_surfaces(sender)?;
    if let Some(observed) = observed {
        crate::diagnostic_line(&json!({"diagnostic":"submitted-scene","frame":snapshot.id,"presentation":presentation,"glyphs":observed}));
    }
    Ok(PromptPaint { glyphs: count, ends, receipt, tab_bar })
}

/// What the scene of FRAME and CHILDREN, laid out as ENDS, showed of the
/// window PICTURE names: its painted bytes, and its cursor where the scene
/// drew the selected window's (typing.rs `TypingPicture::painted`).
fn submitted_window(picture: Option<&romacs_vm::TypingPicture>, ends: &[romacs_vm::WindowEnd],
                    (frame, children): (&FrameGlyphBuffer, &[FrameGlyphBuffer])) -> Option<SubmittedWindow> {
    let picture = picture?;
    ends.iter().find_map(|end| {
        let cursor = std::iter::once(frame).chain(children).flat_map(|frame| &frame.window_cursors)
            .any(|cursor| cursor.active && u64::try_from(cursor.window_id.get()) == Ok(end.id));
        picture.painted(end, cursor)
    })
}

/// Submit the scene, and its receipt once the render thread took it: stamped
/// here, on the evaluator thread, as `submit_scene` returns. PICTURE is the
/// pending step's window, INPUT whether the scene is a key's first.
fn submit_scene_receipt(
    sender: &PaintSender,
    (picture, input): (Option<&romacs_vm::TypingPicture>, bool),
    ends: &[romacs_vm::WindowEnd],
    (frame, children): (FrameGlyphBuffer, Vec<FrameGlyphBuffer>),
    animations: &[(u64, romacs_display_protocol::text_animation::TextAnimation)],
    presentation: u64,
) -> Result<SubmissionReceipt, String> {
    let window = submitted_window(picture, ends, (&frame, &children));
    sender.submit_scene(frame, children, placed_animations(animations, ends), input)?;
    let submitted_at = romacs_display_protocol::frame_time::observe_platform_now();
    Ok(SubmissionReceipt { presentation, submitted_at, window })
}
/// Keep a native key's delivery until the command loop reads it, which
/// takes its receipt, with the instant the platform delivered it.
fn native_admission(event: InputEvent)
    -> (InputEvent, Option<romacs_display_protocol::input_progress::InputDelivery>, Option<romacs_display_protocol::frame_time::EventTime>) {
    let (event, delivery) = match event {
        InputEvent::Tracked { event, delivery } => (command::unwrap_event(*event), Some(delivery)),
        event => (event, None),
    };
    let ingress = delivery.as_ref().and_then(romacs_display_protocol::input_progress::InputDelivery::ingress);
    // Each pressed key's ingress on CLOCK_MONOTONIC, for latency to a
    // point outside the editor (terminal_latency_live.py).
    if tracing() && matches!(event, InputEvent::Key { .. }) && let Some(at) = ingress {
        crate::diagnostic_line(&json!({"diagnostic":"key-ingress","monotonic_ns":latency::monotonic_ns(at.into_instant())}));
    }
    (event, delivery, ingress)
}

/// EVENT as the command loop reads it: tracked by DELIVERY when it has one.
fn tracked(event: InputEvent, delivery: Option<romacs_display_protocol::input_progress::InputDelivery>) -> InputEvent {
    match delivery {
        Some(delivery) => InputEvent::Tracked { event: Box::new(event), delivery },
        None => event,
    }
}

/// A live redisplay cycle ended: SUBMITTED, its paint's snapshot start and
/// time and presentation, now in flight for LIVE and traced with TIMINGS;
/// or None, the frame on screen unchanged.
fn cycle_ended(submitted: Option<(Instant, u128, u64)>, live: &mut presentation::Presentation, vm: &mut Vm,
               host: &std::cell::RefCell<prompt::Shared>, timings: &mut Option<latency::Paint>) {
    let Some((snapshot_start, snapshot_ns, presentation)) = submitted else {
        live.unchanged();
        vm.typing_unchanged();
        return;
    };
    live.submitted(presentation, Instant::now());
    if let Some(trace) = &mut host.borrow_mut().trace {
        trace.submitted(presentation, timings.take().expect("traced paint"), snapshot_start, snapshot_ns);
    }
    if tracing() {
        crate::diagnostic_line(&json!({"diagnostic":"latency-snapshot","presentation":presentation,
            "units":"ns","snapshot_ns":snapshot_ns}));
    }
}

/// OUTCOMES, keys the evaluator settled, as TRACE's records when tracing:
/// the loop's after each pass, a prompt's as its reads settle them
/// (romacs-vm typing.rs, `GuiHost::typing_settled`).
fn settle_typing(outcomes: Vec<romacs_vm::KeyOutcome>, trace: &mut Option<latency::Trace>) {
    if let Some(trace) = trace {
        for sample in trace.settled(outcomes) { eprintln!("{sample}"); }
    }
}

/// What a pass of the loop leaves: the keys it settled as TRACE's records
/// (`settle_typing`), and what the windows now show unchecked sent to the
/// spell thread, whose answer wakes the loop (romacs-vm `spell_frames.rs`).
fn pass_done(vm: &mut Vm, trace: &mut Option<latency::Trace>) {
    settle_typing(vm.take_typing_outcomes(), trace);
    vm.dispatch_spell();
}

fn install_display_host(
    vm: &mut Vm,
    display: &DisplaySelection,
    sender: &std::sync::Arc<PaintSender>,
    images: residency::Shared,
    wake: std::sync::Arc<dyn Fn() + Send + Sync>,
) -> Result<(), String> {
    let alpha_sender = sender.clone();
    let visual_sender = sender.clone();
    let lose_sender = sender.clone();
    vm.eval_source(&format!("(setq romacs-pgtk--display-class {:?})", display.pgtk_display_class()))?;
    vm.set_display_host(Some(Box::new(fonts::Display::new()?.with_name(display.name().to_string_lossy().into_owned())
        .with_images(images).with_wake(wake)
        .with_alpha_hook(move |frame, alpha, limit| {
            // Only a closed window refuses, and then nothing shows it.
            let _ = alpha_sender.set_frame_alpha(frame, alpha, limit);
        })
        .with_visual_hook(move |config| {
            // Only a closed render thread refuses, and then nothing paints.
            let _ = visual_sender.set_visual_config(config.clone());
        })
        .with_lose_device_hook(move || lose_sender.debug_lose_device().unwrap_or(false))
        .with_models(sender.clone()))));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn evaluate(
    sender: &std::sync::Arc<PaintSender>,
    display: &DisplaySelection,
    floor: Option<usize>,
    force_gc: bool,
    g1: bool,
    live: bool,
    launch: startup::Launch,
    mut width: u32,
    mut height: u32,
    load_user_init: bool,
    quick: bool,
    restored: Option<(Box<Vm>, world::Carry)>,
    isolate_world: Option<(std::path::PathBuf, String)>,
    // Why the world store could not be used, when it could not: said once
    // the session is up.
    store_problem: Option<String>,
    // What both loops share, the launch screen with it: the caller keeps
    // a failed startup's screen (`hold_failed_startup`).
    shared: &std::rc::Rc<std::cell::RefCell<prompt::Shared>>,
    quit: Option<std::sync::Arc<romacs_vm::QuitSignal>>,
    after_first_frame: Option<impl FnOnce() + 'static>,
    serve: Option<String>,
    serve_landing: bool,
    // A server's window asked for at its start, ready when this answers:
    // the caller's, taken by whichever waits for it (a window made after
    // its waiter is dropped is destroyed), so a failed startup's screen
    // can wait for it too.
    early_window: &mut Option<crossbeam_channel::Receiver<Result<(), String>>>,
) -> Result<exit::Exit, String> {
    let (mut vm, carry) = match restored {
        Some((vm, carry)) => {
            let mut vm = *vm;
            vm.world_reinit();
            // Its build's first Lisp error, first, whatever fails after it.
            if let Err(error) = startup::first_noted_from_world(&mut vm) { eprintln!("romacs: world Lisp errors: {error}"); }
            (vm, Some(carry))
        }
        None => (Vm::new(), None),
    };
    if let Some(quit) = quit { vm.share_quit_signal(quit); }
    startup::mark_phase("vm");
    // How this VM booted, which its worker isolates repeat (lisp/vm/isolate.el).
    match (&carry, isolate_world, launch) {
        (Some(_), Some((store, key)), _) => {
            let compiled = romacs_vm::compiled_lisp::store_dir()
                .map_or("nil".to_owned(), |dir| startup::lisp_string(&dir.display().to_string()));
            vm.eval_source(&format!("(setq isolate-boot 'world isolate-world (cons {} {:?}) isolate-compiled-store {compiled})",
                                    startup::lisp_string(&store.display().to_string()), key))?;
        }
        (_, _, startup::Launch::Loadup | startup::Launch::GnuOnly) => { vm.eval_source("(setq isolate-boot 'source)")?; }
        _ => { vm.eval_source("(setq isolate-boot 'bare)")?; }
    }
    // After the world's first Lisp error is taken: an engine that fails to
    // start ends a session whose screen shows that error first.
    let engine = std::rc::Rc::new(std::cell::RefCell::new(bundled_fonts::layout_engine()?));
    startup::mark_phase("layout-engine");
    // Measuring primitives ask the engine that paints (VM2-WTPS1).
    vm.set_layout_host(Some(Box::new(measure::Host { engine: engine.clone() })));
    // The window's session ends with `kill-emacs': its hook has run, so the
    // host unwinds the evaluator to the worker, which drops the VM (killing
    // its children, as shut_down_emacs does) and exits with the status.
    if live { vm.set_session_host(Some(Box::new(|code| std::panic::resume_unwind(Box::new(SessionEnd(code)))))); }
    let images = residency::Shared::default();
    let (native_ready, waker) = { let w = host_wait::HostWake::default(); (w.ready(), w.waker()) };
    install_display_host(&mut vm, display, sender, images.clone(), waker.clone())?;
    if live {
        sender.on_render(waker.clone()); vm.set_background_wake(waker.clone()); vm.set_echo_area_host(true);
        romacs_vm::host::catch_termination_signals(waker.clone()).map_err(|e| e.to_string())?;
        vm.set_browser_host(Some(Box::new(browser_service::Service::new(waker.clone()).with_frames(sender.clone()))));
        vm.set_terminal_host(Some(Box::new(terminal::service::Service::with_wake(waker))))?;
    }
    if let Some(floor) = floor {
        vm.set_collection_floor(floor);
    }
    // The frame's geometry is this process's: a world holds the chain's on
    // GNU batch's initial frame.
    let (line_height, column_width) = romacs_layout::frame_metrics(&vm.display_default_face()?)?;
    vm.set_frame_geometry(width, height, line_height, column_width)?;
    // A live GUI has a keyboard: prompts read it mid-command (prompt.rs).
    let host = shared.clone();
    let last_presentation = || host.borrow().presentation;
    if live {
        vm.set_host_input(Some(Box::new(prompt::GuiHost { shared: host.clone(), sender: sender.clone(), engine: engine.clone(), images: images.clone(), native_ready: native_ready.clone(), processes: vec![] })));
    }
    if live {
        if launch != startup::Launch::GnuOnly && carry.is_none() {
            vm.eval_source(world::INTERPROGRAM)?;
        }
        // The launch font's face, as source: declared BEFORE GNU's Lisp, so
        // GNU's own `defface' (custom.el) leaves the declared face alone, and
        // after the workspace's own faces otherwise, exactly as before. A
        // restored session sets it first, as no world holds it.
        let font = world::LaunchFont::from_env()?;
        let started = if launch == startup::Launch::Workspace {
            let started = startup::initialize(&mut vm)?;
            if let Some(font) = &font { vm.eval_source(&font.declaration())?; }
            started
        } else if let Some(carry) = carry {
            if let Some(font) = &font { vm.eval_source(&font.restored())?; }
            // As a fresh process takes the per-process startup steps.
            vm.eval_source("(romacs-world-restart)")?;
            startup::mark_phase("world-restart");
            startup::resume_loadup(&mut vm, launch, carry.loadup)?
        } else {
            startup::initialize_loadup(&mut vm, launch, font.as_ref().map(world::LaunchFont::declaration).as_deref())?
        };
        startup::mark_phase("session-lisp");
        if let Err(error) = echo::install(&mut vm) { eprintln!("romacs: echo area: {error}"); }
        // This process's command log, from before the init (lisp/session/romacs-usage-log.el).
        if launch == startup::Launch::Loadup && let Err(error) = vm.eval_source("(romacs-usage-log-start)") {
            eprintln!("romacs: usage log: {error}");
        }
        startup::before_init(&mut vm, launch, quick)?;
        // The user's settings, packages, init and what runs after it are
        // Lisp that may not end: C-g quits it, as GNU's startup lets it
        // (the evaluator is busy to the input thread until its first wait).
        // Each step goes on past a quit; Romacs's own defaults before them
        // are not quit (a C-g then waits as a key).
        if live { vm.enter_busy(); }
        if load_user_init && launch != startup::Launch::GnuOnly && let Some(path) = user_init::path() {
            // `load-path' before the packages and the init add to it: a
            // directory they add may shadow a library loaded already
            // (lisp/session/romacs-user-shadows.el).
            if let Err(error) = vm.eval_source("(setq romacs--load-path-at-start load-path)") {
                eprintln!("romacs: user shadows: {error}");
            }
            if let Err(error) = user_init::identify(&mut vm, &path) {
                eprintln!("romacs: init name: {error}");
            }
            // GNU's step before the init (startup.el:1560): installed
            // packages activate.
            if let Err(error) = vm.eval_source("(romacs--activate-packages)") {
                eprintln!("romacs: packages: {error}");
            }
            if let Err(error) = user_init::load(&mut vm, &path) {
                eprintln!("romacs: init failed: {error}");
                // As GNU's startup says it (startup.el `startup--load-user-init-file'):
                // a *Warnings* buffer the first frame shows, with the
                // backtrace a button away, and the launch screen's init
                // stage failed (lisp/session/romacs-init-load.el).
                let warned = vm.eval_source(&format!("(romacs-init-failed {})", startup::lisp_string(&error)));
                if warned.is_err() { let _ = echo::show(&mut vm, "Error loading init.el; see stderr for details"); }
            }
            // A user's copy of a library loaded before the init wins, as
            // in a session that first loaded it now.
            if let Err(error) = vm.eval_source("(progn (require 'romacs-user-shadows) (romacs--load-user-shadows romacs--load-path-at-start))") {
                eprintln!("romacs: user shadows: {error}");
            }
        }
        startup::mark_phase("user-init");
        if let Some(reason) = &store_problem && let Err(error) = vm.eval_source(&world::store_warning_form(reason)) {
            eprintln!("romacs: world store warning: {error}");
        }
        // Romacs's own Lisp that failed to load, which the launch went on without.
        if let Err(error) = startup::report_lisp_errors(&mut vm) {
            eprintln!("romacs: Lisp errors: {error}");
        }
        let finished = match launch {
            startup::Launch::Loadup => startup::finish_loadup(&mut vm, &started),
            startup::Launch::Workspace => startup::finish_workspace(&mut vm, &started),
            startup::Launch::GnuOnly => Ok(()),
        };
        // The startup Lisp a C-g could quit has run: one typed late waits
        // for the first read.
        if live { leave_evaluator_busy(&mut vm, sender); }
        // As GNU's command loop reports an error that ends `command-line-1';
        // else startup's own message is shown, as GNU's first redisplay
        // shows it before the command loop's first timer runs.
        match finished {
            Err(error) => {
                eprintln!("romacs: startup after init failed: {error}");
                // Shown with the first Lisp error startup went past, often its cause.
                let shown = startup::first_noted_lisp_error().map_or_else(|| error.clone(),
                    |first| format!("Romacs Lisp failed: {first}; then: {error}"));
                let _ = echo::show(&mut vm, &shown);
            }
            Ok(()) => {
                // A session that came up degraded says why first.
                if let Some(first) = startup::first_noted_lisp_error() {
                    let _ = echo::show(&mut vm, &format!("Romacs Lisp failed: {first}"));
                // Not fatal: a quit typed late (`quit-flag') may end it.
                } else if let Err(error) = echo::show_current_message(&mut vm) {
                    eprintln!("romacs: startup message: {error}");
                }
            }
        }
        startup::mark_phase("finish-loadup");
        eprintln!("romacs: {}", started.status());
        if let Some(loadup) = started.loadup.as_ref().filter(|_| diagnostics()) {
            for line in loadup.table().lines() { eprintln!("romacs-loadup: {line}"); }
        }
        // Per journey key: whose command it runs. The journey judge reads these
        // so a reply can never pass a stand-in off as GNU's command.
        for (key, gnu, romacs) in startup::STAND_INS.into_iter().filter(|_| diagnostics()) {
            if let Some(b) = started.bindings.iter().find(|b| b.key == key) {
                eprintln!("romacs-binding: {key}\t{gnu}\t{}", if b.gnu_defined { gnu } else { romacs });
            }
        }
        let face = vm.display_default_face()?;
        if let Some(font) = font {
            eprintln!("romacs: font family={} points={} pixels={}", face.family, font.points, face.pixel_size);
        } else {
            eprintln!("romacs: font family={} pixels={}", face.family, face.pixel_size);
        }
        let (lh, cw) = romacs_layout::frame_metrics(&face)?;
        if vm.selected_root_id() != romacs_display_runtime::paint_host::INITIAL_FRAME {
            (width, height) = vm.root_size(vm.selected_root_id()).unwrap_or((width, height));
        }
        vm.set_frame_geometry(width, height, lh, cw)?;
    } else {
        vm.eval_source(if g1 { include_str!("../g1.el") } else { SCENE })?;
    }
    // A server listens before its first window, which a client asks for
    // (lisp/session/romacs-server.el); one that cannot listen ends here.
    if let Some(name) = &serve {
        host.borrow_mut().server = Some(prompt::ServerWindow { shown: false, size: (width, height), title: "romacs".into() });
        vm.eval_source(&format!("(progn (require 'romacs-server) (romacs-server-start {}))", startup::lisp_string(name)))
            .map_err(|error| format!("server {name}: {error}"))?;
        // `daemonp' kept startup from showing the screen, and the window
        // paints before the client that asked for it is served.
        if serve_landing && let Err(error) = vm.eval_source("(romacs-server--landing)") {
            eprintln!("romacs: landing: {error}");
        }
        startup::mark_phase("server");
    }
    let mut live_presentation = presentation::Presentation::default();
    let initial = frame(&mut vm, g1, width, height)?;
    (width, height) = (initial.snapshot.width, initial.snapshot.height);
    startup::mark_phase("initial-frame");
    let mut paint_timings = None;
    host.borrow_mut().trace = tracing().then(latency::Trace::default);
    // A window asked for at the server's start is the session's first: it
    // gets the first paint, as a session's window does.
    let early = early_window.take().map(|ready| ready.recv_timeout(std::time::Duration::from_secs(30)).map_err(|e| e.to_string()).and_then(|r| r));
    if let Some(Err(error)) = &early { eprintln!("romacs: server window: {error}"); }
    if let (Some(Ok(())), Some(server)) = (&early, host.borrow_mut().server.as_mut()) { server.shown = true; }
    // The session's first paint takes the window from the launch screen.
    host.borrow_mut().end_loading();
    let paints = Paints { sender, images: &images, host: &host, force_gc, floor };
    if live { roots::synchronize(&mut vm, paints, &mut live_presentation, (&mut width, &mut height))?; }
    let shown = host.borrow().window_shown() && host.borrow().roots.visible(initial.snapshot.id);
    let mut previous = if shown {
        let id = if host.borrow().painted.is_some() { next_presentation(&host)? } else { last_presentation() };
        paint(&mut engine.borrow_mut(), &mut vm, paints, id, initial, if live { Wait::No } else { Wait::Rendered }, &mut paint_timings)?
    } else {
        Shown { frame: initial, ends: Vec::new(), presentation: last_presentation(), tab_bar: Vec::new() }
    };
    title::consider(&mut vm, sender, &host);
    let mut trigger = trigger::Trigger::new(&mut vm, host.borrow().window_shown())?;
    if live && shown { live_presentation.submitted(previous.presentation, Instant::now()); }
    if live && host.borrow().roots.active() { live_presentation.changed(); }
    let first = previous.presentation;
    host.borrow_mut().on_launch(first, after_first_frame);
    if live_presentation.first_settled(first) { host.borrow_mut().report_ready()?; }
    let (input_tx, input_rx) = std::sync::mpsc::sync_channel(1);
    // A live command's wait parks its turn, which this loop resumes when
    // the wait ends: other buffers stay live meanwhile.
    if live { vm.set_host_parking(true); }
    let mut turn_waits = romacs_vm_gui::turn_waits::TurnWaits::default();
    if !live { std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            if input_tx.send(line).is_err() {
                break;
            }
        }
    }); }
    loop {
        if live {
            terminate(&mut vm, &host, Lent { live: &mut live_presentation, width: &mut width, height: &mut height })?;
            // Background callbacks are Lisp the loop runs, and may prompt.
            let lent = Lent { live: &mut live_presentation, width: &mut width, height: &mut height };
            let (native, closed) = lent.run(&host, |_| service_native(&mut vm));
            let native = native?;
            if native.ran { sender.evaluator_idle(); }
            if native.shown || native.ran { trigger.after_lisp(&mut vm, native.shown, &mut live_presentation, &previous, sender, &host)?; }
            if closed && close_window(&mut vm, &host, Lent { live: &mut live_presentation, width: &mut width, height: &mut height })? {
                return shutdown_editor(&mut vm, sender, exit::Exit::new("window-close", "", 0));
            }
            // Parked commands whose waits ended, or a C-g in their buffers quit.
            let (quits, handed) = (vm.take_turn_quits(), vm.take_handed_turns());
            for (id, woke) in turn_waits.take_ready(Instant::now(), &quits, &handed) {
                let lent = Lent { live: &mut live_presentation, width: &mut width, height: &mut height };
                let (outcome, closed) = lent.run(&host, |live| live.resume_command_turn(&mut vm, id, woke, &mut turn_waits));
                leave_evaluator_busy(&mut vm, sender);
                match outcome {
                    Ok(Some(outcome)) => report_command(outcome, last_presentation())?,
                    Ok(None) => {}
                    Err(error) => echo::show(&mut vm, &error)?,
                }
                trigger.after_lisp(&mut vm, true, &mut live_presentation, &previous, sender, &host)?;
                if closed && close_window(&mut vm, &host, Lent { live: &mut live_presentation, width: &mut width, height: &mut height })? {
                    return shutdown_editor(&mut vm, sender, exit::Exit::new("window-close", "", 0));
                }
                if vm.variable_non_nil("romacs-gui-quit-requested") == Some(true) {
                    return shutdown_editor(&mut vm, sender, exit::Exit::new("gui-quit", "", 0));
                }
            }
        }
        // This pass handles the input that arrived before it, and any a read
        // inside it took from the channel; later input waits for the next.
        let available = sender.input().len();
        romacs_vm_gui::watchdog::input_taken();
        presentation::admit(&mut queue(&host), sender.input().try_iter().take(available).filter(|event| !sender.input_discarded(event)), available);
        let mut unread_budget = presentation::UNREAD_PER_PASS;
        loop {
            let event = match presentation::next_pass_input(&mut vm, live, &mut queue(&host), &mut unread_budget) {
                presentation::PassInput::Unread => None,
                presentation::PassInput::Host(event) => Some(event),
                presentation::PassInput::Yield => break,
            };
            let (received, command_start);
            // A command to run, and the host key starting it if one does.
            let translated: Option<Option<romacs_vm::CommandEvent>> = if let Some(event) = event {
                let root = native::event_root(&event).filter(|id| *id != 0).unwrap_or_else(|| vm.selected_root_id());
                if live && root != vm.selected_root_id() && vm.root_size(root).is_none()
                    && !native::releases(&event) { continue; }
                if prompt::closes(&event) {
                    if live && root != 0 && roots::close(&mut vm, root)? {
                        live_presentation.changed();
                        continue;
                    }
                    // A server's closed window may report its end twice.
                    if !host.borrow().window_shown() { continue; }
                    if !live || close_window(&mut vm, &host, Lent { live: &mut live_presentation, width: &mut width, height: &mut height })? {
                        return shutdown_editor(&mut vm, sender, exit::Exit::new("window-close", "", 0));
                    }
                    continue;
                }
                let (event, delivery, ingress) = native_admission(event);
                received = ingress;
                // read_char's timer_stop_idle: Emacs is idle until a key arrives.
                if live && timers::ends_idle(&event, Some(&previous.frame.snapshot)) { vm.timer_stop_idle(); }
                command_start = Instant::now();
                if live && roots::window_event(&mut vm, &host, &event, root, (&mut width, &mut height))? {
                    live_presentation.changed();
                    continue;
                }
                // A click on the tab bar runs its binding there and then; a
                // window's press, a pane header's among them, ends in its release.
                let held = host.borrow().pressed && native::releases(&event);
                let click = if live && !held { tab_bar_click(host.borrow().roots.shown(root, &previous), &event) } else { None };
                if let Some(click) = click {
                    if let Err(error) = vm.select_root(root).and_then(|()| vm.eval_source(&click)) { echo::show(&mut vm, &error)?; }
                    live_presentation.changed();
                    continue;
                }
                // A surface's special event (`prompt::surface_special`) runs its binding, then the
                // frame repaints. Its callbacks may read input: the keys queued ahead.
                if live && prompt::surface_special(&event) {
                    let lent = Lent { live: &mut live_presentation, width: &mut width, height: &mut height };
                    if run_surface_event(&mut vm, &host, lent, &event, (sender, &mut trigger, &previous))? {
                        return shutdown_editor(&mut vm, sender, exit::Exit::new("window-close", "", 0));
                    }
                    continue;
                }
                // A key the command loop would only send to the selected
                // terminal is handled now (`Vm::terminal_passthrough_key'):
                // the keymaps decide, without the loop's cost per key.
                if live && root == vm.selected_root_id() && matches!(event, InputEvent::Key { pressed: true, .. })
                    && let Some(key) = native::translate(event.clone()) {
                    let fast_start = Instant::now();
                    let fast = vm.terminal_passthrough_key(&key);
                    if tracing() {
                        crate::diagnostic_line(&json!({"diagnostic":"terminal-passthrough","taken":fast == Ok(true),"ns":fast_start.elapsed().as_nanos()}));
                    }
                    match fast {
                        Ok(true) => {
                            if let Some(ingress) = ingress { romacs_vm_gui::watchdog::key_taken(ingress); }
                            continue;
                        }
                        Ok(false) => {}
                        Err(error) => echo::show(&mut vm, &error)?,
                    }
                }
                // The Lisp command loop reads the key itself, from the host
                // keyboard's queue.
                let (raw, key) = command_input(event, live, &host.borrow().roots.shown(root, &previous).frame.snapshot, held);
                if let (Some(_), Some(raw)) = (&key, raw) { queue(&host).push_front(tracked(raw, delivery)); }
                key.map(Some)
            } else {
                vm.timer_stop_idle();
                (received, command_start) = (None, Instant::now());
                Some(None)
            };
            if let Some(first) = translated {
                trigger.command();
                let outcome = if live {
                    let lent = Lent { live: &mut live_presentation, width: &mut width, height: &mut height };
                    let (outcome, closed) = lent.run(&host, |live| live.host_command_turn(&mut vm, first.as_ref(), &mut turn_waits));
                    leave_evaluator_busy(&mut vm, sender);
                    if closed && close_window(&mut vm, &host, Lent { live: &mut live_presentation, width: &mut width, height: &mut height })? {
                        return shutdown_editor(&mut vm, sender, exit::Exit::new("window-close", "", 0));
                    }
                    outcome
                } else {
                    // No host keyboard here: each key is one complete
                    // sequence, whose read ends at once past it.
                    vm.eval_source("(set-buffer (window-buffer (selected-window)))")?;
                    vm.command_event(first.expect("a host key")).map(Some)
                };
                if live && vm.variable_non_nil("romacs-gui-quit-requested") == Some(true) {
                    return shutdown_editor(&mut vm, sender, exit::Exit::new("gui-quit", "", 0));
                }
                let command_ns = command_start.elapsed().as_nanos();
                let snapshot_ns = if !live {
                    let snapshot_start = Instant::now();
                    let next = frame(&mut vm, g1, width, height)?;
                    title::consider(&mut vm, sender, &host);
                    let snapshot_ns = snapshot_start.elapsed().as_nanos();
                    let presentation = next_presentation(&host)?;
                    previous = paint(&mut engine.borrow_mut(), &mut vm, paints, presentation, next, Wait::Rendered, &mut paint_timings)?;
                    Some(snapshot_ns)
                } else { None };
                if tracing() && !live {
                    crate::diagnostic_line(&json!({"diagnostic":"latency-key","presentation":last_presentation(),"units":"ns",
                        "queue_ns":received.map(|t| command_start.duration_since(t.into_instant()).as_nanos()),
                        "command_ns":command_ns,"snapshot_ns":snapshot_ns,
                        "key_to_paint_complete_ns":if live { None } else { received.map(|t| t.into_instant().elapsed().as_nanos()) },
                        "key_to_command_complete_ns":received.map(|t| t.into_instant().elapsed().as_nanos()),
                        "presentation_pending":live,
                        "evaluator_total_ns":command_start.elapsed().as_nanos(),
                        "force_gc":force_gc,"gc_floor":floor,"scene_dumps":SCENE_DUMPS.load(std::sync::atomic::Ordering::Relaxed)}));
                }
                let diagnostic_start = tracing().then(Instant::now);
                let mut reply_ns = 0;
                match outcome {
                    Ok(Some(outcome)) => {
                        let reply_start = diagnostic_start.map(|_| Instant::now());
                        report_command(outcome, last_presentation())?;
                        reply_ns = reply_start.map(|start| start.elapsed().as_nanos()).unwrap_or(0);
                    }
                    Ok(None) => {},
                    Err(error) => {
                        let reply_start = diagnostic_start.map(|_| Instant::now());
                        reply(json!({"native_error":error,"presentation":last_presentation()}))?;
                        reply_ns = reply_start.map(|start| start.elapsed().as_nanos()).unwrap_or(0);
                    },
                }
                if live && let (Some(trace), Some(ingress)) = (&mut host.borrow_mut().trace, received) {
                    let ready = Instant::now();
                    trace.delivered(ingress, latency::Stages { start: command_start, ready,
                        command_ns, diagnostic_ns: ready.duration_since(diagnostic_start.unwrap()).as_nanos() - reply_ns, reply_ns });
                }
            }
        }
        if live {
            // A paint retired this pass lets the idle auto-save in, though a
            // repainting timer has already submitted the next.
            roots::synchronize(&mut vm, paints, &mut live_presentation, (&mut width, &mut height))?;
            let retired = roots::retire_selected(paints, &mut live_presentation, &previous);
            if live_presentation.first_settled(first) { host.borrow_mut().report_ready()?; }
            // Pixels landed, a parse a window waits on did, a spell check
            // changed what a window marks, a publication left images to
            // send, or the renderer lost its images (a device reset woke
            // this wait): paint again.
            if vm.land_images()? || vm.land_treesit() || vm.land_spell() || images.borrow().behind(sender.as_ref()) { live_presentation.changed(); }
            if live_presentation.after_batch(host.borrow().roots.independent()) && host.borrow().window_shown() {
                let snapshot_start = Instant::now();
                roots::prepare(&mut vm, &mut turn_waits, paints, &mut live_presentation, (&mut width, &mut height))?;
                let root = vm.selected_root_id();
                roots::peers(&mut vm, &host, &engine, paints)?;
                let result = if host.borrow().roots.visible(root) {
                    let Some(next) = roots::selected(&mut vm, paints, root, g1, width, height)? else {
                        vm.redisplay_done(snapshot_start.elapsed());
                        live_presentation.changed();
                        continue;
                    };
                    let snapshot_ns = snapshot_start.elapsed().as_nanos();
                    let lost = images.borrow().must_repaint(sender.as_ref(), next.snapshot.id);
                    let painted_id = host.borrow().painted.as_ref().map_or(0, |p| p.2);
                    if let Some(next) = changed_frame(&mut vm, &previous, next, painted_id, lost)? {
                        trigger.changed(&mut vm, &live_presentation);
                        let presentation = next_presentation(&host)?;
                        previous = paint(&mut engine.borrow_mut(), &mut vm, paints, presentation, next, Wait::No, &mut paint_timings)?;
                        Some((snapshot_start, snapshot_ns, presentation))
                    } else { None }
                } else { None };
                trigger.accept(&mut vm)?;
                // The evaluator's part: the frame's snapshot, layout and
                // submission; the render thread draws it meanwhile.
                vm.redisplay_done(snapshot_start.elapsed());
                cycle_ended(result, &mut live_presentation, &mut vm, &host, &mut paint_timings);
            }
            pass_done(&mut vm, &mut host.borrow_mut().trace);
            // A frame left work for the next: built at once when nothing in
            // flight will wake the loop (a kept frame that matched the last).
            if vm.deferred_parse_done() && live_presentation.owe() { continue; }
            if queue(&host).is_empty() && sender.input().is_empty() && !vm.unread_pending() {
                // read_char: with no key to read, idle and run ripe timers;
                // after any ran, check again before blocking, redisplaying
                // if it left the frame stale (trigger.rs).
                // A timer may read input (`read-event' with a timeout, a
                // prompt) as a command may, so it gets the same handoff.
                let auto_save = retired || live_presentation.in_flight().is_none()
                    || live_presentation.stalled(presentation::render_stall());
                let lent = Lent { live: &mut live_presentation, width: &mut width, height: &mut height };
                // Timers run non-command Lisp: the first C-g queues as an
                // ordinary key (like GNU's inhibit-quit), and a second C-g
                // while the same pass is still running force-quits it.
                let Some(idle) = run_non_command(&mut vm, &host, lent, sender, |vm| {
                    timers::idle_turns(vm, &mut turn_waits, auto_save)
                })? else {
                    return shutdown_editor(&mut vm, sender, exit::Exit::new("window-close", "", 0));
                };
                let idle = idle.unwrap_or_else(|error| {
                    let _ = echo::show(&mut vm, &format!("Timer: {error}"));
                    timers::Idle { ran: true, message: false, delay: None }
                });
                // After any ran, check again before blocking.
                if idle.ran || idle.message {
                    if idle.message { echo::sync_current_message(&mut vm)?; }
                    // What the message changed on screen (its toast, the
                    // echo area's text) the trigger's check sees; a message
                    // sent again shows as it was and asks for no cycle.
                    trigger.after_lisp(&mut vm, false, &mut live_presentation, &previous, sender, &host)?;
                    continue;
                }
                // An event the idle pass took from the channel to see it
                // (`input-pending-p', an idle collection giving way to a
                // key) is queued here now: read it rather than wait.
                if !queue(&host).is_empty() { continue; }
                // A C-g typed in a waiting command's buffer, or a claim handed
                // to one, resumes it at the top.
                if vm.turn_wakes_pending() { continue; }
                // read_char's wait_reading_process_output also selects on
                // the processes: one ready wakes the loop to read it.
                let mut processes = vm.process_wait_fds();
                processes.extend(turn_waits.fds());
                // A termination signal whose wake other work took: back to the top.
                if romacs_vm::host::termination_signal(true).is_some() { continue; }
                // A user signal `debug-on-event' names sets `quit-flag': its
                // quit key runs into the debugger.
                vm.take_debug_event();
                if vm.take_quit_key() { queue(&host).push_back(quit::quit_key(vm.selected_root_id())); continue; }
                // A live image's pass steps here first, while nothing else is due.
                match live_image::wait(&mut vm, sender.input(), &native_ready, timers::sooner(timers::sooner(live_presentation.wait(presentation::render_stall()), idle.delay),
                    turn_waits.deadline().map(|deadline| deadline.saturating_duration_since(Instant::now()))), &processes) {
                    host_wait::Wake::Input(event) => if !sender.input_discarded(&event) { queue(&host).push_back(event); },
                    host_wait::Wake::Closed => return Ok(exit::Exit::new("host-input-closed", "", 1)),
                    host_wait::Wake::Native | host_wait::Wake::Process | host_wait::Wake::Timeout => {},
                }
            } else if unread_budget == 0 && vm.unread_pending() {
                // An unread batch spent its budget: service ready process
                // output and ripe non-idle timers without entering idle mode.
                let lent = Lent { live: &mut live_presentation, width: &mut width, height: &mut height };
                if let Some(end) = service_unread_yield(&mut vm, &host, lent, &mut turn_waits, &mut trigger, &previous, sender)? {
                    return shutdown_editor(&mut vm, sender, end);
                }
            }
            continue;
        }
        let line = match input_rx.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(line) => line.map_err(|e| e.to_string())?,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let result = serde_json::from_str::<Json>(&line)
            .map_err(|e| e.to_string())
            .and_then(|request| {
                if request.get("apply_journal").and_then(Json::as_bool) == Some(true) {
                    Ok(json!({"journal_applied":vm.display_apply_journal()}))
                } else {
                    vm.submit(&request)
                }
            });
        // An evaluation may mutate before signalling; its error must not hide that paint.
        vm.land_images()?;
        let next = frame(&mut vm, g1, width, height)?;
        title::consider(&mut vm, sender, &host);
        // Asked apart: a borrow in the condition would outlive it into paint's publication.
        let lost = images.borrow().must_repaint(sender.as_ref(), next.snapshot.id);
        if let Some(next) = changed_frame(&mut vm, &previous, next, last_presentation(), lost)? {
            let presentation = next_presentation(&host)?;
            previous = paint(&mut engine.borrow_mut(), &mut vm, paints, presentation, next, Wait::Rendered, &mut paint_timings)?;
        }
        match result {
            Err(error) => reply(json!({"error":error,"presentation":last_presentation()}))?,
            Ok(result) => reply(json!({"result":result,"presentation":last_presentation()}))?,
        }
    }
    shutdown_editor(&mut vm, sender, exit::Exit::new("stdin-closed", "", 0))
}

/// Number the next presentation. The loop and every prompt read inside the
/// Lisp it runs advance this one counter (prompt::Shared), so neither numbers
/// or compares a paint from a stale copy.
fn next_presentation(host: &std::rc::Rc<std::cell::RefCell<prompt::Shared>>) -> Result<u64, String> {
    let mut shared = host.borrow_mut();
    shared.presentation = shared.presentation.checked_add(1).ok_or("presentation exhausted")?;
    Ok(shared.presentation)
}

fn leave_evaluator_busy(vm: &mut Vm, sender: &PaintSender) {
    vm.leave_busy();
    sender.evaluator_idle();
}

/// Run a model's, document's, key edge's, surface pointer's or surface stream end's special event; whether to shut down. An edge or pointer handler that changed nothing shown (a game forwarding input) asks no frame (trigger.rs).
fn run_surface_event(
    vm: &mut Vm,
    host: &std::rc::Rc<std::cell::RefCell<prompt::Shared>>,
    lent: Lent<'_>,
    event: &InputEvent,
    (sender, trigger, previous): (&PaintSender, &mut trigger::Trigger, &Shown),
) -> Result<bool, String> {
    let Lent { live, width, height } = lent;
    vm.enter_non_command_busy();
    let (result, closed) = Lent { live, width, height }.run(host, |_| prompt::run_special(vm, event));
    leave_evaluator_busy(vm, sender);
    if let Err(error) = result { echo::show(vm, &error)?; }
    if closed && close_window(vm, host, Lent { live, width, height })? { return Ok(true); }
    if matches!(event, InputEvent::KeyEdge(_) | InputEvent::SurfacePointer(_) | InputEvent::SurfaceIme(_)) {
        if vm.echo_area_message_unshown() { echo::sync_current_message(vm)?; } // as after timers
        trigger.after_lisp(vm, false, live, previous, sender, host)?;
    } else { live.changed(); }
    Ok(false)
}

/// A native close: GUI quit, lent like any Lisp the loop runs, whose
/// confirmation may read input. Whether to shut down.
fn close_window(vm: &mut Vm, host: &std::rc::Rc<std::cell::RefCell<prompt::Shared>>, lent: Lent<'_>) -> Result<bool, String> {
    vm.acknowledge_terminal_close();
    terminate(vm, host, Lent { live: &mut *lent.live, width: &mut *lent.width, height: &mut *lent.height })?;
    // A server's window is a resource of the session: closing it ends the
    // session only when Lisp says so (lisp/session/romacs-server.el).
    if host.borrow().server.is_some() {
        return lent.run(host, |live| {
            live.changed();
            vm.eval_source("(romacs-server-window-closed)").map(|end| !end.is_nil())
        }).0;
    }
    lent.run(host, |live| live.window_close(vm)).0
}

/// emacs.c terminate_due_to_signal: a SIGTERM or SIGHUP the host noted runs
/// `(kill-emacs SIGNAL)', whose hook and auto-save run before the session
/// host exits with that status; a prompt it interrupted has unwound first.
fn terminate(vm: &mut Vm, host: &std::rc::Rc<std::cell::RefCell<prompt::Shared>>, lent: Lent<'_>) -> Result<(), String> {
    let Some(signal) = romacs_vm::host::termination_signal(false) else { return Ok(()) };
    lent.run(host, |_| vm.eval_source(&format!("(kill-emacs {signal})"))).0.map(|_| ())
}

/// The outer loop's presentation state, lent to the prompt host
/// (prompt.rs) for every piece of Lisp the loop runs (a command, a timer, a
/// background callback, a close), since any of them may read input mid-way:
/// the presentation in flight and the frame's size. The keys queued ahead
/// are not lent: the loop's one queue is the host's (`prompt::Shared`),
/// where any read, inside a run or not, finds and leaves them. What the
/// reads settled or saw (a resize, a close) comes back; a read that presented a prompt leaves the frame to repaint, even
/// when the Lisp changed nothing else. A read that redisplays without the
/// in-flight presentation waits for one the renderer has already passed.
struct Lent<'a> {
    live: &'a mut presentation::Presentation,
    width: &'a mut u32,
    height: &'a mut u32,
}

impl Lent<'_> {
    /// RUN's value, and whether a read inside it saw the frame close.
    fn run<T>(self, host: &std::rc::Rc<std::cell::RefCell<prompt::Shared>>, run: impl FnOnce(&mut presentation::Presentation) -> T) -> (T, bool) {
        let before = {
            let mut shared = host.borrow_mut();
            shared.in_flight = self.live.in_flight();
            shared.presentation
        };
        let value = run(self.live);
        let mut shared = host.borrow_mut();
        // A server's window shown or hidden meanwhile: the new one is
        // painted whole under a fresh presentation; the old one's in-flight
        // paint will never draw.
        if std::mem::take(&mut shared.window_changed) {
            *self.live = presentation::Presentation::default();
            shared.presentation += 1;
        }
        if shared.presentation != before { self.live.changed(); }
        if let Some(settled) = shared.settled.take() { self.live.completed(settled); }
        self.live.lent_back(shared.in_flight.take());
        if let Some((w, h)) = shared.size.take() { (*self.width, *self.height) = (w, h); }
        (value, std::mem::take(&mut shared.closed))
    }
}

/// What servicing native work did (`service_native`).
struct Native {
    /// A terminal's output changed a displayed buffer, or a background
    /// callback returned non-nil (lisp/vm/process.el): a frame is due.
    shown: bool,
    /// Background callbacks ran: whatever they returned, the redisplay
    /// trigger asks whether they left the frame stale.
    ran: bool,
}

/// Native work that woke the wait: terminal output, then completed background
/// commands. Draining the shared wake first means a completion that lands
/// after the drain signals the next wait, and one before it is dispatched
/// here.
fn service_native(vm: &mut Vm) -> Result<Native, String> {
    let mut native = Native { shown: vm.poll_terminal_output()?, ran: false };
    if vm.has_terminal_events() {
        native.ran = true;
        if let Err(error) = vm.eval_source("(when (fboundp 'romacs-term--on-events) (romacs-term--on-events))") { echo::show(vm, &format!("Terminal event: {error}"))?; native.shown = true; }
    }
    if vm.background_processes_ready() {
        native.ran = true;
        vm.enter_non_command_busy();
        let outcome = vm.eval_source("(if (fboundp 'romacs-process-dispatch-ready) (romacs-process-dispatch-ready) (progn (romacs--process-ready) nil))")
            .map(|value| !value.is_nil());
        vm.leave_busy();
        match outcome {
            Ok(shown) => native.shown |= shown,
            Err(error) => { echo::show(vm, &format!("Background command: {error}"))?; native.shown = true; },
        }
    }
    Ok(native)
}

/// END, once the session's processes and window are shut down.
fn shutdown_editor(vm: &mut Vm, sender: &PaintSender, end: exit::Exit) -> Result<exit::Exit, String> {
    // A clean end: the session's live images go with it.
    vm.live_image_forget();
    vm.shutdown_background_processes()?;
    sender.shutdown()?;
    Ok(end)
}

fn parse_geometry(value: &str) -> Result<(u32, u32), String> {
    let (w, h) = value.split_once('x').ok_or("geometry must be WIDTHxHEIGHT")?;
    let w = w.parse::<u32>().map_err(|e| e.to_string())?;
    let h = h.parse::<u32>().map_err(|e| e.to_string())?;
    if !(320..=16384).contains(&w) || !(200..=16384).contains(&h) { return Err("geometry out of range".into()); }
    Ok((w, h))
}

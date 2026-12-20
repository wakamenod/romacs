//! Romacs GUI and batch entry point. The --wayland test transport uses JSON lines.
use render::Shown;
use romacs_display_runtime::paint_host::{PaintHost, PaintSender};
use romacs_display_runtime::render_thread::DisplaySelection;
use romacs_display_runtime::thread_comm::InputEvent;
use romacs_vm::Vm;
use serde_json::{Value as Json, json};
use std::io::Write;
use std::time::Instant;
static TRACE_LATENCY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SCENE_DUMPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
fn tracing() -> bool { TRACE_LATENCY.load(std::sync::atomic::Ordering::Relaxed) }
static DIAGNOSTICS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// Per-paint lines (`paint`, `paint-submitted`, `cursor-publication`,
/// `prompt-paint`), echo-area messages and the loadup tables on stderr:
/// what harnesses read, never a daily session's log (a message or a prompt
/// can hold what the user typed). On under `ROMACS_DIAGNOSTICS=1`, the trace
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

use romacs_vm_gui::{bundled_fonts, command, echo, fonts, grammars, host_wait, loading, loadup, measure, native, presentation, quit, startup};
mod latency;
mod render;
mod session;
mod title;
mod selected_window;
mod trigger;
mod prompt;
mod roots;
mod batch;
mod user_init;
mod defun_census;
mod timers;
mod world;
mod isolate_worker;
mod documents;
mod exit;
mod client;
mod cli;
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
mod native_wake_tests;

#[cfg(test)]
mod lent_tests;

#[cfg(test)]
mod evaluator_stack_tests;

#[cfg(test)]
mod frame_tests;

/// Service ready process output and ripe non-idle timers when an unread batch
/// yields its budget, without entering Emacs idle mode or blocking.
fn service_non_idle(vm: &mut Vm, waits: &mut romacs_vm_gui::turn_waits::TurnWaits) -> Result<bool, String> {
    vm.timer_stop_idle();
    let process_ran = timers::process_turn(vm, waits)?;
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

/// A session marks on several threads. Only sessions ask: an isolate worker
/// and the tools may fork, and must hold no thread.
fn use_collector_threads() {
    romacs_vm::set_gc_workers(std::thread::available_parallelism().map_or(1, std::num::NonZero::get).min(8));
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
    exit::finish(&end)
}
/// The session's end, when this process ran one.
fn run() -> Result<Option<exit::Exit>, String> {
    // `--server NAME': a client of that server (client.rs), not a session.
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if client::selected(&argv) { std::process::exit(client::main(&argv)); }
    if argv.first().map(String::as_str) == Some("--server-exited") { std::process::exit(client::exited(&argv)); }
    if argv.first().map(String::as_str) == Some("--restart-supervise") { std::process::exit(restart::supervise(&argv)); }
    romacs_vm::host::catch_user_signals().map_err(|e| format!("user signals: {e}"))?;
    grammars::register();
    // Fontconfig's configuration loads and the bundled fonts register on a
    // helper while the window and the world open; each font resolver waits
    // for them (`bundled_fonts::bundled_fonts_registered`).
    bundled_fonts::register_bundled_fonts_soon();
    let options = match cli::parse(argv)? {
        cli::Command::Finished(end) => return Ok(end),
        cli::Command::Session(options) => options,
    };
    let cli::Options { session, worlds, trace_latency, trace_scene } = options;
    use_collector_threads();
    let phases = configure_trace(session.live, trace_latency, trace_scene);
    let Some(store) = worlds.prepare(&session)? else { return Ok(None); };
    open_session(session, store, phases).map(Some)
}

fn configure_trace(live: bool, trace_latency: bool, trace_scene: bool) -> Option<startup::Phases> {
    let verbose = std::env::var_os("ROMACS_DIAGNOSTICS").is_some_and(|v| v == "1");
    TRACE_LATENCY.store(trace_latency, std::sync::atomic::Ordering::Relaxed);
    SCENE_DUMPS.store(!live || trace_scene, std::sync::atomic::Ordering::Relaxed);
    DIAGNOSTICS.store(!live || trace_scene || trace_latency || verbose,
                      std::sync::atomic::Ordering::Relaxed);
    // Batch and the isolates keep GNU's `noninteractive' messages on stderr.
    romacs_vm::host::set_messages_to_stderr(diagnostics());
    // A frame's cost in instructions, said per frame on the render thread.
    if verbose {
        romacs_display_protocol::meter::install(romacs_vm::host::instruction_count);
    }
    if trace_latency { romacs_display_runtime::paint_host::enable_key_latency_trace(); }
    // Startup phases, on the clock of this process's exec, under the trace.
    let mut phases = trace_latency.then(startup::Phases::from_exec);
    if let Some(phases) = &mut phases { phases.mark("main"); }
    phases
}

type Opening = crossbeam_channel::Receiver<Result<(), String>>;

struct Evaluator {
    session: cli::Session,
    display: DisplaySelection,
    size: (u32, u32),
    quit: Option<std::sync::Arc<romacs_vm::QuitSignal>>,
    // The session or its failure screen takes the receiver to wait for
    // this window. Dropping the last receiver destroys an opening window.
    early_window: Option<Opening>,
}

fn open_session(session: cli::Session, store: cli::Store, mut phases: Option<startup::Phases>) -> Result<exit::Exit, String> {
    let live = session.live;
    let serving = session.server.name.is_some();
    let (width, height) = session.geometry.unwrap_or(if live { (1600, 1000) } else { (400, 300) });
    // The session from here: its every end says why.
    exit::install();
    let display = DisplaySelection::from_env(session.socket.as_deref().map(std::ffi::OsStr::new))?;
    if serving && !live { return Err("--serve needs a live session".into()); }
    // A server runs GNU's server.el and its own Lisp on GNU's (romacs-server.el).
    if serving && session.launch == startup::Launch::Workspace {
        return Err("--serve needs GNU's Lisp: --loadup or --gnu-lisp".into());
    }
    let title = if live { "romacs — VM" } else { "VM G1a" };
    let input_epoch = Instant::now();
    let (mut host, sender) = PaintHost::new(&display, width, height, title.into(), serving)?;
    // X11 window managers place the default size as asked, larger than a
    // small screen: with no size given, it fills the screen instead.
    if live && session.geometry.is_none() && display.wayland_socket().is_none() { host.maximize_primary(); }
    // A live session's C-g quits a busy evaluator out of band (quit.rs).
    let quit = live.then(|| std::sync::Arc::new(romacs_vm::QuitSignal::new()));
    if let Some(quit) = &quit { host.set_input_interrupt(std::sync::Arc::new(quit::QuitHook(quit.clone(), sender.input_cutoff().clone()))); }
    if let Some(phases) = &mut phases { phases.mark("window"); }
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let start = phases.as_ref().map(startup::Phases::start);
    let early_window = if serving && session.server.frame {
        Some(sender.realize(romacs_display_runtime::paint_host::INITIAL_FRAME, width, height, "romacs".into())?)
    } else { None };
    let evaluator = Evaluator { session, display, size: (width, height), quit, early_window };
    let worker = spawn_evaluator(move || evaluator.start(sender, store, &result_tx, start, input_epoch))?;
    host.run(Box::new(move |host| end_session(host, &result_rx, worker)))
}

/// End the session whose event loop ended as HOST. An end the evaluator
/// caused was sent on `result_rx` before the loop could end; any other
/// leaves it running. Native startup failure must not join an evaluator
/// blocked in stdin; an ended one, WORKER, is joined, as its VM's drop
/// kills its children.
fn end_session(host: exit::LoopEnd, result_rx: &std::sync::mpsc::Receiver<Ended>, worker: std::thread::JoinHandle<()>) -> std::convert::Infallible {
    let wait = if exit::evaluator_ended(&host) { std::time::Duration::from_secs(2) } else { std::time::Duration::ZERO };
    let verdict = match result_rx.recv_timeout(wait) {
        Ok(Ended { end, held: true }) => exit::Verdict::Ended(end),
        Ok(Ended { end, held: false }) => worker.join().map_or(exit::Verdict::Panicked, |()| exit::Verdict::Ended(end)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => exit::Verdict::Panicked,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => exit::Verdict::Running,
    };
    exit::finish(&exit::session(host, verdict))
}

impl Evaluator {
    fn start(mut self, sender: PaintSender, store: cli::Store, result_tx: &std::sync::mpsc::Sender<Ended>,
             start: Option<Instant>, input_epoch: Instant) {
        if let Some(start) = start { startup::begin_phases(start); }
        // The main VM's one-second rule, watched from its start (watchdog.rs).
        if self.session.live && let Some(threshold) = romacs_vm_gui::watchdog::threshold() { romacs_vm_gui::watchdog::start(threshold, input_epoch); }
        let sender = std::sync::Arc::new(sender);
        let loading = self.launch_screen(&sender);
        let boot = world::boot(store);
        // What both loops share (prompt.rs), the launch screen with it: a
        // startup that fails keeps its screen (`hold_failed_startup`).
        let host = std::rc::Rc::new(std::cell::RefCell::new(prompt::Shared { presentation: 1, loading, ..Default::default() }));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            session::evaluate(&mut self, &sender, boot, &host)
        }));
        let (end, failed) = evaluator_end(result);
        let error = failed.then(|| end.detail.clone());
        // The end goes first: dropping the sender closes the window, and
        // the window's end lets the main thread look for it.  A failed
        // startup's screen waits for its window and holds after it, so a
        // display that ends meanwhile still ends the session with it.
        let screen = send_end_then(result_tx, Ended { held: failed, end },
                                   || error.and_then(|error| failed_screen(&host, &mut self.early_window, &error)));
        if let Some(screen) = screen { hold_failed_startup(screen, &sender, &host); }
        // A screen still up stops before the window goes: its painter holds it.
        drop(host);
        drop(sender);
    }

    fn launch_screen(&self, sender: &std::sync::Arc<PaintSender>) -> Option<loading::Loading> {
        if !self.session.live || (self.session.server.name.is_some() && !self.session.server.frame) { return None; }
        let (width, height) = self.size;
        let started = loading::start(sender.clone(), width, height, world::LaunchFont::session().screen(), loading::profile_path());
        if let Err(error) = &started {
            romacs_vm::host::event_line("romacs-world", &serde_json::json!({"event": "loading-frame", "painted": false, "error": error}));
        }
        started.ok()
    }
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
mod send_end_tests;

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
fn failed_screen(host: &std::cell::RefCell<prompt::Shared>, early_window: &mut Option<Opening>,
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
fn made(ready: &Opening) -> bool {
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
/// A command's end: its bell, and under diagnostics its reply, a harness
/// protocol (a daily session's log keeps no record of its commands, signals
/// or messages).
fn report_command(outcome: romacs_vm::CommandOutcome, presentation: u64) -> Result<(), String> {
    if outcome.bell { eprint!("\x07"); }
    if !diagnostics() { return Ok(()); }
    if let Some(message) = &outcome.message { eprintln!("{message}"); }
    reply(&json!({"native_command":outcome.command,"signal":outcome.signal.map(|s|json!({"condition":s.condition,"data":s.data})),
        "bell":outcome.bell,"message":outcome.message,"presentation":presentation}))
}
fn reply(value: &Json) -> Result<(), String> {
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
/// runs its binding (`romacs--tab-bar-click`): the column of the painted
/// character under the pointer, past the last one when none is.
fn tab_bar_click(shown: &Shown, event: &InputEvent) -> Option<String> {
    let InputEvent::PositionedPointer(romacs_display_runtime::thread_comm::PositionedPointerInput {
        position, action: romacs_display_runtime::thread_comm::PointerAction::Button { button, pressed, .. }, ..
    }) = event else { return None };
    let height = romacs_display_protocol::px::of(shown.frame.snapshot.tab_bar.as_ref()?.height);
    if position.target_frame_id != shown.frame.snapshot.id || position.y < 0.0 || position.y >= height || !(1..=3).contains(button) { return None; }
    let column = shown.tab_bar.iter().position(|&(x, width)| position.x >= x && position.x < x + width).unwrap_or(shown.tab_bar.len());
    let kind = if *pressed { "down-mouse" } else { "mouse" };
    Some(format!("(romacs--tab-bar-click {column} '{kind}-{button})"))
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

/// Number the next presentation. The loop and every prompt read inside the
/// Lisp it runs advance this one counter (`prompt::Shared`), so neither numbers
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
    if matches!(event, InputEvent::KeyEdge(_) | InputEvent::SurfacePointer(_)) {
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

/// emacs.c `terminate_due_to_signal`: a SIGTERM or SIGHUP the host noted runs
/// `(kill-emacs SIGNAL)`, whose hook and auto-save run before the session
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
    /// Callbacks ran, so the redisplay trigger checks for a stale frame.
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
    if vm.parked_prompt().is_none() && vm.background_processes_ready() {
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

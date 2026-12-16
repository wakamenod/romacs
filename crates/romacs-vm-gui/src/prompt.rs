//! The GUI's keyboard for prompts read in the middle of a command
//! (romacs_vm::HostInput): GNU keyboard.c `read_char' redisplays, then
//! waits. The evaluator thread already owns the VM and the input channel, so
//! the wait is a plain blocking receive on that channel; the redisplay uses
//! the same layout engine and presentation sequence as the outer loop.
//!
//! Shared state is per evaluator thread (Rc/RefCell). Its queue is the outer
//! loop's only one, so keys typed ahead of a prompt reach it in order, and a
//! key any read took from the channel (an `input-pending-p` in a redisplay,
//! the look a collection takes) stays queued for the loop. A RefCell borrow
//! held across a dispatch would panic the moment a prompt waits: a re-entry
//! is loud, never silent.
use romacs_display_runtime::paint_host::PaintSender;
use romacs_display_runtime::thread_comm::{InputCutoff, InputEvent};
use romacs_vm::{CommandEvent, HostEvent, HostFrame, HostInput, PointerAction};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// A painted frame: snapshot, selected window, presentation, window ends, text animations.
pub type Painted = (Rc<romacs_layout_input::FrameSnapshot>, Option<u64>, u64, Vec<romacs_vm::WindowEnd>,
                    Vec<(u64, romacs_display_protocol::text_animation::TextAnimation)>);

#[derive(Default)]
pub struct Shared {
    pub roots: crate::roots::Roots,
    /// Events received but not yet dispatched: the outer loop's one input
    /// queue (main.rs `queue`), which every read takes from and adds to.
    pub pending: VecDeque<InputEvent>,
    /// Last presentation id submitted, by either loop.
    pub presentation: u64,
    /// The launch screen while it shows (loading.rs): whichever loop
    /// paints first ends it (`end_loading`).
    pub loading: Option<crate::loading::Loading>,
    /// Launchers type on ready. Either loop can retire the first paint.
    pub launch_reply: Option<Box<dyn FnOnce() -> Result<(), String>>>,
    /// The paint in flight and when its oldest undrawn paint was submitted
    /// (presentation.rs): the outer loop's, until a prompt's own replaces it.
    pub in_flight: Option<(u64, std::time::Instant)>,
    /// Set when a prompt's drawn paint settled the outer loop's in-flight
    /// one (a later presentation drawn settles every earlier).
    pub settled: Option<u64>,
    /// Latest frame geometry seen by the prompt.
    pub size: Option<(u32, u32)>,
    pub closed: bool,
    /// Under --trace-latency, the keys' records, which both loops write
    /// as keys settle (latency.rs).
    pub trace: Option<crate::latency::Trace>,
    /// The frame either loop last painted, its selected window (none when
    /// no window it shows is selected), presentation, window ends and text
    /// animations: an unchanged redisplay answers these again
    /// (`Shared::unchanged`), and pointer input is routed over the frame.
    pub painted: Option<Painted>,
    /// A server session's window (`romacs--native-window'), None in a
    /// session that is its window.
    pub server: Option<ServerWindow>,
    /// The window was shown or hidden since the loop last looked: what it
    /// had in flight is gone with the old window.
    pub window_changed: bool,
    /// A read took a button's press, and its release has not come.
    pub pressed: bool,
    /// The window's title, and what it was last worked out on (title.rs).
    pub title: crate::title::Title,
    /// Top-level frame id of the event `next_event` last returned
    /// (`HostInput::event_frame`).
    pub event_frame: Option<u64>,
}

/// A server's window: whether one shows, and the size the next is made at.
pub struct ServerWindow {
    pub shown: bool,
    pub size: (u32, u32),
    pub title: String,
}

impl Shared {
    pub fn painted_id(&self) -> u64 {
        self.on_screen().map_or(romacs_display_runtime::paint_host::INITIAL_FRAME, |s| s.id)
    }

    pub fn snapshot_for(&self, id: u64) -> Option<&romacs_layout_input::FrameSnapshot> {
        self.on_screen().filter(|s| s.id == id).or_else(|| self.roots.snapshot(id))
    }

    pub fn on_launch(&mut self, first: u64, after: Option<impl FnOnce() + 'static>) {
        self.launch_reply = Some(Box::new(move || {
            crate::startup::mark_phase("first-paint");
            crate::reply(serde_json::json!({"ready":true,"presentation":first}))?;
            if let Some(after) = after { after(); }
            Ok(())
        }));
    }

    pub fn report_ready(&mut self) -> Result<(), String> {
        if let Some(reply) = self.launch_reply.take() { reply()?; }
        Ok(())
    }

    /// A startup command can read before the outer loop sees a render.
    /// Release the launcher before blocking for the key it will send.
    fn launch_wait(&mut self) -> Result<Option<Duration>, String> {
        if self.launch_reply.is_none() { return Ok(None); }
        if self.settled.is_none() && let Some((_, since)) = self.in_flight
            && let Some(left) = crate::presentation::render_stall().checked_sub(since.elapsed()) {
            return Ok(Some(left));
        }
        self.report_ready()?;
        Ok(None)
    }

    /// End the launch screen, if it shows: the next paint follows every
    /// frame it submitted.
    pub fn end_loading(&mut self) {
        if let Some(loading) = self.loading.take() { self.presentation = self.presentation.max(loading.finish()); }
    }

    /// The window ends of the paint on screen when FRAME, its SELECTED
    /// window and ANIMATIONS show just what it shows, with nothing presented
    /// since: such a redisplay submits no frame. The paint is either loop's,
    /// so the read after a prefix key repaints nothing.
    pub fn unchanged(&self, frame: &romacs_layout_input::FrameSnapshot, selected: u64,
                     animations: &[(u64, romacs_display_protocol::text_animation::TextAnimation)]) -> Option<Vec<romacs_vm::WindowEnd>> {
        let (painted, shown, presentation, ends, drawn_over) = self.painted.as_ref()?;
        (*presentation == self.presentation && self.in_flight.is_none_or(|(p, _)| p == *presentation)
            && *shown == Some(selected) && crate::frames_alike(painted, frame) && drawn_over == animations).then(|| ends.clone())
    }

    /// The frame either loop last painted, if it is still on screen.
    pub fn on_screen(&self) -> Option<&romacs_layout_input::FrameSnapshot> {
        self.painted.as_ref().map(|(frame, ..)| &**frame)
    }

    /// Whether painting has a window to go to.
    pub fn window_shown(&self) -> bool {
        self.server.as_ref().is_none_or(|server| server.shown)
    }
}

pub struct GuiHost {
    pub shared: Rc<RefCell<Shared>>,
    pub sender: Arc<PaintSender>,
    pub engine: Rc<RefCell<romacs_layout::LayoutEngine>>,
    pub images: crate::fonts::residency::Shared,
    pub native_ready: crossbeam_channel::Receiver<()>,
    /// The process descriptors the next wait also watches.
    pub processes: Vec<(std::os::fd::RawFd, i16)>,
}

/// Drain the input channel and drop queued user input up to CUTOFF, keeping
/// window/renderer notifications and any post-cutoff user input in order.
fn discard_pending(
    shared: &mut Shared,
    input: &crossbeam_channel::Receiver<InputEvent>,
    cutoff: &InputCutoff,
    cut: u64,
) {
    take_arrivals(shared, input, Some(cutoff));
    shared.pending.retain(|event| !InputCutoff::is_discarded_at(event, cut));
}

/// Whether EVENT closes the window.
#[must_use]
pub fn closes(event: &InputEvent) -> bool {
    romacs_vm_gui::presentation::is_window_close(event)
}

/// What one transport event means to a waiting prompt. By reference: a
/// tracked event's receipt must not be cloned or dropped here, only consumed
/// with the event itself. PAINTED is the frame on screen, and PRESSED
/// whether a press a read took is held, for a pointer's.
/// A window's SCALE-FACTOR as the VM keeps its device scale.
#[expect(clippy::cast_possible_truncation, reason = "a display scale factor fits in f32")]
pub fn device_scale(scale_factor: f64) -> f32 { scale_factor as f32 }

/// The painted top-level frame snapshot for pointer EVENT, if any.
fn pointer_snapshot<'a>(shared: &'a Shared, event: &InputEvent) -> Option<&'a romacs_layout_input::FrameSnapshot> {
    match event {
        InputEvent::Tracked { event, .. } => pointer_snapshot(shared, event),
        InputEvent::PositionedPointer(input) if input.position.target_frame_id != 0 => {
            shared.snapshot_for(input.position.target_frame_id)
        }
        _ => None,
    }
}

/// Top-level frame id of EVENT for `HostInput::event_frame`: for a pointer,
/// only when it landed on a painted top-level frame (not a child overlay).
fn event_frame_of(event: &InputEvent, painted: Option<&romacs_layout_input::FrameSnapshot>) -> Option<u64> {
    match event {
        InputEvent::Tracked { event, .. } => event_frame_of(event, painted),
        InputEvent::PositionedPointer(_) => painted.map(|frame| frame.id),
        _ => crate::native::event_root(event),
    }
}

fn classify(event: &InputEvent, painted: Option<&romacs_layout_input::FrameSnapshot>, pressed: bool) -> Option<HostEvent> {
    match event {
        // A platform key keeps its ingress for the command step reading it.
        InputEvent::Tracked { event, delivery } => match (classify(event, painted, pressed)?, delivery.ingress()) {
            (HostEvent::Key(key), Some(ingress)) => Some(HostEvent::NativeKey(key, ingress)),
            (event, _) => Some(event),
        },
        InputEvent::WindowClose { .. } => Some(HostEvent::Closed),
        InputEvent::WindowFailed { .. } => Some(HostEvent::WindowFailed),
        &InputEvent::WindowFocus { focused, .. } => Some(HostEvent::Focus(focused)),
        // The read runs it as a special event (`romacs-model').
        InputEvent::Model { id, event } => Some(HostEvent::Model { id: *id, event: event.clone() }),
        InputEvent::Document { id, event } => Some(HostEvent::Document { id: *id, event: event.clone() }),
        &InputEvent::KeyEdge(edge) => Some(HostEvent::KeyEdge(edge)),
        &InputEvent::SurfaceStreamEnded { stream_id, reason } => Some(HostEvent::SurfaceStreamEnded { stream_id, reason }),
        &InputEvent::SurfacePointer(pointer) => Some(HostEvent::SurfacePointer(pointer)),
        &InputEvent::WindowResize { width, height, scale_factor, .. } if width > 0 && height > 0 => {
            Some(HostEvent::Resize { width, height, scale: device_scale(scale_factor) })
        }
        &InputEvent::Key { ref key, modifiers, pressed, emacs_frame_id } => crate::native::translate(
            InputEvent::Key { key: *key, modifiers, pressed, emacs_frame_id },
        )
        .map(HostEvent::Key),
        // A click on a bar is the loop's; one on a window is input.
        event if crate::native::reaches_reader(event, painted, pressed) => crate::native::translate_pointer(event, painted).map(HostEvent::Key),
        _ => None,
    }
}

/// Whether EVENT is a special event a read runs and never returns
/// (focus, a native model's): GNU's `input-pending-p` leaves them out
/// (`readable_events` with `READABLE_EVENTS_FILTER_EVENTS`), so they neither
/// end `sit-for` nor throw out of `while-no-input`.
fn special(event: &InputEvent) -> bool {
    match event {
        InputEvent::Tracked { event, .. } => special(event),
        InputEvent::WindowFocus { .. } => true,
        event => surface_special(event),
    }
}

/// Whether EVENT is one [`run_special`] runs: a model's, document view's,
/// key edge's, surface pointer's or surface stream end's.
pub fn surface_special(event: &InputEvent) -> bool {
    matches!(event, InputEvent::Model { .. } | InputEvent::Document { .. } | InputEvent::KeyEdge(_) | InputEvent::SurfacePointer(_) | InputEvent::SurfaceStreamEnded { .. })
}

/// Run EVENT, a model's, document view's, key edge's, surface pointer's or
/// surface stream end's, as the special event it is, between commands; any other event is
/// not one.
///
/// # Errors
/// What its binding signalled, or a quit.
pub fn run_special(vm: &mut romacs_vm::Vm, event: &InputEvent) -> Result<(), String> {
    match event {
        InputEvent::Model { id, event } => vm.run_model_event(*id, event),
        InputEvent::Document { id, event } => vm.run_document_event(*id, event),
        &InputEvent::KeyEdge(edge) => vm.run_key_edge(edge),
        &InputEvent::SurfaceStreamEnded { stream_id, reason } => vm.run_surface_stream_ended(stream_id, reason),
        &InputEvent::SurfacePointer(pointer) => vm.run_surface_pointer(pointer),
        _ => Ok(()),
    }
}

/// What SHARED records of an event a prompt read: the frame closing, or its size.
fn note(shared: &mut Shared, event: &HostEvent) {
    match *event {
        HostEvent::Closed => shared.closed = true,
        HostEvent::Resize { width, height, .. } => {
            if shared.event_frame.is_none_or(|id| id == shared.painted_id()) { shared.size = Some((width, height)); }
        }
        HostEvent::Key(CommandEvent::Pointer(ref event)) | HostEvent::NativeKey(CommandEvent::Pointer(ref event), _) => match event.action {
            PointerAction::Press(_) => shared.pressed = true,
            PointerAction::Release(_) => shared.pressed = false,
            PointerAction::Wheel { .. } => {}
        },
        HostEvent::WindowFailed | HostEvent::Key(_) | HostEvent::NativeKey(..) | HostEvent::Background
        | HostEvent::Process | HostEvent::Timeout | HostEvent::Focus(_)
        | HostEvent::Model { .. } | HostEvent::Document { .. } | HostEvent::KeyEdge(_) | HostEvent::SurfacePointer(_) | HostEvent::SurfaceStreamEnded { .. } => {}
    }
}

/// A prompt's next event within TIMEOUT: a queued one, else what INPUT
/// brings, a terminal's or a process's readiness, or the timeout.  Events a
/// prompt ignores (releases, lone modifiers) go on waiting, on PROCESSES too.
fn next_event(shared: &std::cell::RefCell<Shared>, input: &crossbeam_channel::Receiver<InputEvent>,
              cutoff: Option<&InputCutoff>, native: &crossbeam_channel::Receiver<()>, timeout: Option<Duration>,
              processes: &[(std::os::fd::RawFd, i16)]) -> Result<HostEvent, String> {
    let deadline = timeout.map(|timeout| std::time::Instant::now() + timeout);
    shared.borrow_mut().event_frame = None;
    loop {
        let queued = next_queued(&mut shared.borrow_mut());
        let event = match queued {
            Next::Closed => return Ok(HostEvent::Closed),
            Next::Event(event) => event,
            // A termination signal whose wake other work took still ends the prompt.
            Next::Wait if romacs_vm::host::termination_signal(true).is_some() => {
                shared.borrow_mut().closed = true;
                return Ok(HostEvent::Closed);
            }
            Next::Wait => {
                let left = deadline.map(|end| end.saturating_duration_since(std::time::Instant::now()));
                match crate::host_wait::wait(input, native, left, processes) {
                    crate::host_wait::Wake::Input(event) => {
                        if cutoff.is_some_and(|c| c.is_discarded(&event)) { continue; }
                        event
                    }
                    // A termination signal ends the prompt as a closed frame
                    // does; the loop then runs `kill-emacs' (main.rs terminate).
                    crate::host_wait::Wake::Native if romacs_vm::host::termination_signal(true).is_some() => {
                        shared.borrow_mut().closed = true;
                        return Ok(HostEvent::Closed);
                    }
                    crate::host_wait::Wake::Native => return Ok(HostEvent::Background),
                    crate::host_wait::Wake::Process => return Ok(HostEvent::Process),
                    crate::host_wait::Wake::Closed => return Err("input closed while reading".into()),
                    crate::host_wait::Wake::Timeout => return Ok(HostEvent::Timeout),
                }
            },
        };
        let (classified, frame) = {
            let shared = shared.borrow();
            let painted = pointer_snapshot(&shared, &event);
            (classify(&event, painted, shared.pressed), event_frame_of(&event, painted))
        };
        if let Some(classified) = classified {
            if let HostEvent::NativeKey(_, ingress) = &classified {
                romacs_vm_gui::watchdog::key_taken(*ingress);
            }
            let mut shared = shared.borrow_mut();
            shared.event_frame = frame;
            note(&mut shared, &classified);
            return Ok(classified);
        }
    }
}

/// What a read takes next from the shared queue, without touching the channel.
#[derive(Debug)]
enum Next { Closed, Event(InputEvent), Wait }

/// Closing is sticky: once the frame is gone every later read answers Closed
/// at once (Lisp may catch the first `quit' and prompt again; that prompt must
/// not wait on a channel no window feeds any more).
fn next_queued(shared: &mut Shared) -> Next {
    if shared.closed {
        return Next::Closed;
    }
    match shared.pending.pop_front() {
        Some(event) => Next::Event(event),
        None => Next::Wait,
    }
}

/// What the last window showed is gone with it: the next paint is whole,
/// and nothing it had in flight will be drawn.
fn forget_window(shared: &mut Shared) {
    shared.window_changed = true;
    shared.in_flight = None;
    shared.painted = None;
    shared.pressed = false;
}

impl GuiHost {
    /// A read may outlive several frame creations and deletions. Reconcile
    /// here too, before returning to the input wait.
    fn show_prompt(&self, frame: &HostFrame<'_>) -> Result<bool, String> {
        let mut shared = self.shared.borrow_mut();
        if !shared.window_shown() { return Ok(false); }
        if frame.roots.is_none() && !shared.roots.active() { return Ok(true); }
        let first = romacs_vm::NativeRoot {
            id: romacs_display_runtime::paint_host::INITIAL_FRAME, width: frame.frame.width, height: frame.frame.height,
            focused: false, visible: true, iconified: false,
        };
        let roots = frame.roots.as_deref().unwrap_or(std::slice::from_ref(&first));
        shared.roots.reconcile(roots, &self.sender, &self.images)?;
        if !shared.roots.visible(shared.painted_id()) { forget_window(&mut shared); }
        shared.roots.clear_peer(frame.frame.id);
        Ok(shared.roots.visible(frame.frame.id))
    }
}

impl GuiHost {
    /// Move every queued channel event into `pending`, in order. Each stays
    /// for whoever handles it: a prompt's read skips what it ignores
    /// (releases, activations), and the loop takes the clicks on its bars
    /// that no read returns.
    fn drain(&mut self) {
        take_arrivals(&mut self.shared.borrow_mut(), self.sender.input(), Some(self.sender.input_cutoff()));
    }
}

/// The events INPUT holds now, queued in SHARED after those already there,
/// skipping any user input already past CUTOFF.
fn take_arrivals(shared: &mut Shared, input: &crossbeam_channel::Receiver<InputEvent>, cutoff: Option<&InputCutoff>) {
    let available = input.len();
    shared.pending.extend(
        input.try_iter().take(available).filter(|event| !cutoff.is_some_and(|c| c.is_discarded(event))),
    );
}

/// Whether SHARED's queue holds input a read returns: GNU's
/// `input-pending-p`, which counts no special event and nothing a read
/// skips. A closed frame is not repainted, so it counts too.
fn input_waits(shared: &Shared) -> bool {
    shared.closed || shared.pending.iter().any(|event| classify(event, pointer_snapshot(shared, event), shared.pressed).is_some() && !special(event))
}

/// Whether SHARED's queue holds a key press that ends idleness.
fn key_waits(shared: &Shared) -> bool {
    shared.closed || shared.pending.iter().any(|event| crate::timers::ends_idle(event, pointer_snapshot(shared, event)))
}

/// Where the pointer is over the frame currently shown on screen, or
/// `INITIAL_FRAME` before the first paint.
fn pointer_at(shared: &Shared, reported: Option<(u64, (i32, i32))>) -> Option<(i32, i32)> {
    let (frame, at) = reported?;
    let target = shared.on_screen().map_or(romacs_display_runtime::paint_host::INITIAL_FRAME, |shown| shown.id);
    (frame == target).then_some(at)
}

impl GuiHost {
    /// Settle the prompt's paint in flight once the renderer has drawn it,
    /// noting it (`prompt-drawn`, what harnesses wait on for a prompt on
    /// screen). Never waits. True while a paint is still undrawn.
    fn settle_drawn(&self) -> bool {
        let mut shared = self.shared.borrow_mut();
        let Some((presentation, _)) = shared.in_flight else { return false };
        if self.sender.wait_for_render(shared.painted_id(), presentation, Duration::ZERO).is_err() { return true; }
        shared.in_flight = None;
        shared.settled = Some(presentation);
        if crate::diagnostics() {
            crate::diagnostic_line(&serde_json::json!({"diagnostic":"prompt-drawn","frame":shared.painted_id(),"presentation":presentation}));
        }
        false
    }
}

impl HostInput for GuiHost {
    fn clipboard_text(&mut self) -> Result<Option<String>, String> {
        self.sender.clipboard_text()
    }

    fn set_clipboard_text(&mut self, text: &str) -> Result<(), String> {
        self.sender.set_clipboard_text(text)
    }

    fn display_animates(&mut self) -> Option<bool> {
        romacs_vm_gui::presentation::display_animates(&self.sender)
    }

    fn monitors(&mut self) -> Vec<romacs_display_protocol::Monitor> {
        self.sender.monitors()
    }

    fn pointer(&mut self) -> Option<(i32, i32)> {
        pointer_at(&self.shared.borrow(), self.sender.pointer())
    }

    fn top_level_frames(&mut self) -> bool {
        true
    }

    fn event_frame(&mut self) -> Option<u64> {
        self.shared.borrow().event_frame
    }

    fn keep_reading(&mut self) {
        self.shared.borrow_mut().closed = false;
    }

    fn focus_frame(&mut self, frame: u64) {
        let _ = self.sender.raise(frame);
    }

    fn take_key_repeats(&mut self) -> Option<romacs_display_protocol::key_repeat_log::KeyRepeatCounts> {
        Some(self.sender.take_key_repeats())
    }

    fn native_window(&mut self, root: u64, action: romacs_vm::NativeWindow) -> Option<bool> {
        use romacs_vm::NativeWindow;
        let mut shared = self.shared.borrow_mut();
        let shown = shared.window_shown();
        let result = match action {
            NativeWindow::Show if shown => self.sender.raise(root),
            NativeWindow::Hide if !shown || shared.server.is_none() => return Some(shown),
            NativeWindow::Query => return Some(shown),
            NativeWindow::Show => {
                let server = shared.server.as_ref()?;
                let (width, height) = server.size;
                self.sender.realize(root, width, height, server.title.clone())
                    .and_then(|ready| ready.recv_timeout(Duration::from_secs(30)).map_err(|e| e.to_string())?)
                    .map(|()| {
                        shared.roots.opened(root);
                        shared.closed = false;
                    })
            }
            NativeWindow::Hide => shared.roots.hide_all(&self.sender, &self.images),
        };
        if let Err(error) = result { eprintln!("romacs: native window: {error}"); }
        else if let Some(server) = shared.server.as_mut() && server.shown != (action == NativeWindow::Show) {
            server.shown = action == NativeWindow::Show;
            forget_window(&mut shared);
        }
        Some(shared.window_shown())
    }

    fn images_behind(&mut self) -> bool {
        // Pixels landed, or the renderer lost the images it had (a device
        // reset woke this read): paint again. Not while a paint is in
        // flight (a stalled render is not spun on), nor with no window to
        // paint. A paint drawn since (its render woke this read) is
        // settled first, so the next batch of images goes on.
        self.settle_drawn();
        let shared = self.shared.borrow();
        self.images.borrow().must_repaint(self.sender.as_ref(), shared.painted_id()) && shared.in_flight.is_none() && shared.window_shown()
    }

    fn input_pending(&mut self) -> bool {
        self.drain();
        input_waits(&self.shared.borrow())
    }

    fn key_pending(&mut self) -> bool {
        self.drain();
        key_waits(&self.shared.borrow())
    }

    fn discard_input(&mut self) {
        let cut = self.sender.discard_input();
        discard_pending(&mut self.shared.borrow_mut(), self.sender.input(), self.sender.input_cutoff(), cut);
    }

    fn peer_scene(&mut self, id: u64) -> romacs_vm::PeerScene {
        let shared = self.shared.borrow();
        if !shared.window_shown() { return romacs_vm::PeerScene::Hidden; }
        if self.images.borrow().must_repaint(self.sender.as_ref(), id) { return romacs_vm::PeerScene::Missing; }
        shared.roots.peer_scene(id)
    }

    fn redisplay_peer(&mut self, snapshot: romacs_layout_input::FrameSnapshot, title: Option<String>, accepted: romacs_vm::DisplayAcceptance) -> Result<Vec<romacs_vm::WindowEnd>, String> {
        let id = snapshot.id;
        self.shared.borrow_mut().roots.ensure(id, snapshot.width, snapshot.height, &self.sender)?;
        if let Some(title) = title && self.shared.borrow_mut().roots.update_title(id, &title) {
            crate::title::publish(&self.sender, id, title);
        }
        let presentation = crate::next_presentation(&self.shared)?;
        let snapshot = Rc::new(snapshot);
        let crate::PromptPaint { ends, tab_bar, .. } = crate::paint_prompt(&mut self.engine.borrow_mut(), &self.sender, &self.images, presentation, (None, &snapshot))?;
        self.shared.borrow_mut().roots.prompt_peer(snapshot, presentation, ends.clone(), tab_bar, accepted);
        Ok(ends)
    }

    fn redisplay(&mut self, frame: HostFrame<'_>) -> Result<Vec<romacs_vm::WindowEnd>, String> {
        // As the loop's changed_frame: a redisplay that leaves the frame as
        // either loop last painted it, with nothing presented since,
        // submits no frame and answers that paint's window ends.
        // A server with no window shows nothing; the layout stays as it is.
        if !self.show_prompt(&frame)? { return Ok(Vec::new()); }
        self.shared.borrow_mut().end_loading();
        let unchanged = self.shared.borrow().unchanged(&frame.frame, frame.selected, &frame.text_animations);
        if let Some(ends) = unchanged && !self.images.borrow().must_repaint(self.sender.as_ref(), frame.frame.id) {
            return Ok(ends);
        }
        let presentation = {
            let mut shared = self.shared.borrow_mut();
            shared.presentation = shared.presentation.checked_add(1).ok_or("presentation exhausted")?;
            shared.presentation
        };
        let snapshot = Rc::new(frame.frame.clone());
        let crate::PromptPaint { glyphs, ends, receipt, .. } = crate::paint_prompt(&mut self.engine.borrow_mut(), &self.sender, &self.images, presentation, (Some(&frame), &snapshot))?;
        *frame.submission = Some(receipt);
        let submitted = std::time::Instant::now();
        // Handed to the renderer, never waited for: the evaluator goes on to
        // its key while the frame draws, and a paint not yet drawn is
        // replaced by this one (the command channel's mailbox). The paint
        // stays in flight until a read sees it drawn (`settle_drawn'); a
        // drawn paint settles every earlier one.
        let drawn = {
            self.settle_drawn();
            let mut shared = self.shared.borrow_mut();
            let since = shared.in_flight.map_or(submitted, |(_, since)| since);
            let drawn = self.sender.wait_for_render(snapshot.id, presentation, Duration::ZERO).is_ok();
            shared.in_flight = (!drawn).then_some((presentation, since));
            if drawn { shared.settled = Some(presentation); }
            shared.painted = Some((snapshot, Some(frame.selected), presentation, ends.clone(), frame.text_animations.clone()));
            drawn
        };
        if crate::diagnostics() { crate::diagnostic_line(&serde_json::json!({"diagnostic":"prompt-paint","presentation":presentation,
                "frame":frame.frame.id,"selected":frame.selected,"drawn":drawn,
                "minibuffer":frame.frame.windows.iter().chain(frame.frame.children.iter().flat_map(|c| &c.windows))
                    .find(|w| w.snapshot.id == frame.minibuffer).map(|w| w.snapshot.text.utf8.clone()),
                // Each child frame's other windows' text: the layers shown.
                "layers":frame.frame.children.iter().map(|c| c.windows.iter().filter(|w| w.snapshot.id != frame.minibuffer)
                    .map(|w| w.snapshot.text.utf8.clone()).collect::<Vec<_>>()).collect::<Vec<_>>(),
                "glyphs":glyphs})
        ); }
        Ok(ends)
    }

    fn watch_processes(&mut self, fds: &[(std::os::fd::RawFd, i16)]) {
        self.processes = fds.to_vec();
    }

    fn next_event(&mut self, timeout: Option<Duration>) -> Result<HostEvent, String> {
        self.sender.evaluator_idle();
        // The descriptors this read watches, through every wait it makes.
        let processes = std::mem::take(&mut self.processes);
        // A paint drawn while the prompt waited woke the wait as background
        // work (`PaintSender::on_render'): each read settles it, so nothing
        // polls for it.
        self.settle_drawn();
        self.shared.borrow_mut().roots.retire(&self.sender)?;
        let launch = self.shared.borrow_mut().launch_wait()?;
        let wait = crate::timers::sooner(timeout, launch);
        let event = next_event(&self.shared, self.sender.input(), Some(self.sender.input_cutoff()), &self.native_ready, wait, &processes)?;
        // A stall deadline wakes this read without expiring its Lisp timeout.
        if matches!(event, HostEvent::Timeout) && wait != timeout { return Ok(HostEvent::Background); }
        Ok(event)
    }

    /// A prompt's keys are recorded as they settle, not when it ends.
    fn typing_settled(&mut self, outcomes: Vec<romacs_vm::KeyOutcome>) -> Vec<romacs_vm::KeyOutcome> {
        crate::settle_typing(outcomes, &mut self.shared.borrow_mut().trace);
        Vec::new()
    }
}

#[cfg(test)]
mod tests;

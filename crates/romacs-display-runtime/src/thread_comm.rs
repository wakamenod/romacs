//! Thread communication infrastructure for two-thread architecture.
//!
//! Provides channels between the evaluator and render threads. Input wakeups
//! are owned by the evaluator's cross-platform wait notifier after the input
//! bridge queues a converted event.

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use std::sync::Arc;
use std::time::Instant;

mod command_channel;
pub(crate) use command_channel::{CommandReceiver, CommandSender, command_channel};
mod frame_opacity;
pub(crate) use frame_opacity::FrameOpacityState;
mod input_delivery;
use input_delivery::pointer_delivery;
pub(crate) use input_delivery::is_lossy_input_event;
pub use input_delivery::{InputCutoff, input_generation, is_discardable_user_input};
use romacs_display_protocol::{
    ImageId, ImageLoadToken,
};
pub use romacs_display_protocol::VisualConfig;

/// Selection addressed by a clipboard request.
///
/// `Clipboard` is the system clipboard; `Primary` is the X11 or Wayland
/// primary selection.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum ClipboardSelection {
    Clipboard,
}

/// Frame-local logical coordinates shared by one pointer action and its
/// presentation-qualified target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointerPosition {
    pub x: f32,
    pub y: f32,
    pub target_frame_id: u64,
}

/// How a pointer position relates to the immutable presentation on screen.
///
/// `Unpresented` is explicit for exposed/native surface area. A producer cannot
/// accidentally omit presentation state from a pointer action.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerTarget {
    Presented { presentation: u64 },
    Unpresented,
}

/// The unit carried by a scroll delta. This replaces the invalid state where a
/// boolean precision flag can disagree with the meaning of the numbers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrollDelta {
    Lines { x: f32, y: f32 },
    Pixels { x: f32, y: f32 },
}

/// Pointer action interpreted at one [`PointerPosition`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerAction {
    Button {
        button: u32,
        pressed: bool,
        modifiers: u32,
    },
    Move {
        modifiers: u32,
    },
    Scroll {
        delta: ScrollDelta,
        modifiers: u32,
    },
}

/// Atomic display-to-evaluator pointer input.
///
/// The transport has one variant for native move, button, and scroll actions,
/// so target qualification cannot be sent, reordered, or forgotten separately.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionedPointerInput {
    pub position: PointerPosition,
    pub target: PointerTarget,
    pub action: PointerAction,
}

/// Input event from render thread to Emacs
#[derive(Debug, Clone)]
pub enum InputEvent {
    /// A pressed key: the evaluator's dropping it marks its receipt taken.
    Tracked {
        delivery: romacs_display_protocol::input_progress::InputDelivery,
        event: Box<InputEvent>,
    },
    Key {
        key: crate::host_types::FrontendKey,
        modifiers: u32,
        pressed: bool,
        /// Emacs frame_id of the window that produced the key event
        emacs_frame_id: u64,
    },
    PositionedPointer(PositionedPointerInput),
    WindowResize {
        width: u32,
        height: u32,
        /// Physical device pixels per logical Emacs pixel.
        scale_factor: f64,
        /// Emacs frame_id of the window that resized
        emacs_frame_id: u64,
    },
    /// Creating the native window failed. This never requests shutdown.
    WindowFailed { emacs_frame_id: u64 },
    WindowClose {
        /// Emacs frame_id of the window being closed
        emacs_frame_id: u64,
    },
    WindowFocus {
        focused: bool,
        /// Emacs frame_id of the window that gained/lost focus
        emacs_frame_id: u64,
    },
    /// Something the render thread reports about document view `id`.
    Document {
        id: u32,
        event: romacs_display_protocol::document::DocumentEvent,
    },
    /// Something the renderer reports about native model `id` (design §3):
    /// load outcome, request settlement, readiness, camera and picks.
    Model {
        id: u32,
        event: romacs_display_protocol::model::ModelEvent,
    },
    /// A key's press or release by its place on the keyboard, while the
    /// evaluator asked for them (`ConfigCommand::KeyEdges`).
    KeyEdge(romacs_display_protocol::key_edge::KeyEdge),
    /// External surface stream `stream_id`'s import thread ended, as `reason` says.
    SurfaceStreamEnded { stream_id: u64, reason: romacs_display_protocol::SurfaceStreamEnd },
    /// The pointer over a surface the evaluator subscribed to, or captured.
    SurfacePointer(romacs_display_protocol::surface_pointer::SurfacePointerEvent),
    /// A step of the input method's composition, for the buffer that
    /// composes itself (`ConfigCommand::SurfaceIme`).
    SurfaceIme(romacs_display_protocol::surface_ime::SurfaceImeStep),
    /// Renderer installed this presentation as its drawing and hit-test source.
    /// This editor-snapshot lifetime event is neither GPU submission nor native
    /// display confirmation. Ingestion emits it independently of frame pacing.
    PresentationActivated {
        presentation: u64,
        emacs_frame_id: u64,
    },
}

/// The render side's answer to a request the evaluator made by id.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// A window made or a clipboard written, or why not.
    Done(Result<(), String>),
    /// Clipboard text, its absence, or why it could not be read.
    Text(Result<Option<String>, String>),
    /// What macOS's input sources answered (`ConfigCommand::InputSource`).
    InputSource(romacs_display_protocol::input_source::InputSourceAnswer),
}

/// What the render thread tells the evaluator's input bridge on its own
/// stream (`Fact`s are kept as state or handed to a waiter, never queued
/// as input): unbounded, since the bridge always takes them at once.
#[derive(Debug, Clone)]
pub enum Fact {
    /// FRAME's PRESENTATION has drawn: the first time it has, with the
    /// window atlas's cumulative count of face text it could not resolve.
    PresentationRendered {
        frame: u64,
        presentation: u64,
        unresolved_face_text_total: u64,
    },
    /// The windows draw with this adapter: a software rasterizer or not.
    AdapterChosen { software: bool },
    /// Whether a GPU renderer is live, so a native model can be drawn.
    ModelRenderer { live: bool },
    /// Where the pointer is over FRAME's window, in logical pixels: what a
    /// display answers GNU's `mouse_position_hook' with.  Nothing once the
    /// pointer left that window.
    PointerOver { frame: u64, at: Option<(i32, i32)> },
    /// FRAME's window is now WIDTH by HEIGHT logical pixels: its resize,
    /// told as a fact too, for a painter that draws before the evaluator
    /// reads input (the launch screen).
    WindowSize { frame: u64, width: u32, height: u32 },
    /// How a held key repeated, for the usage log's `repeat' record.
    KeyRepeatTiming(crate::input_bridge::RepeatTiming),
    /// The answer to the evaluator's request REQUEST (a window made, a
    /// clipboard read or write).  The input bridge hands it to the waiter.
    Reply { request: u64, reply: Reply },
    /// The wgpu device was lost (user shader hang → driver reset) and the
    /// render thread rebuilt its GPU state from scratch. Every renderer-side
    /// media object (decoded images, videos, shader
    /// surfaces) is gone; the evaluator must
    /// re-resolve them and force a full redisplay.
    DisplayReset,
    /// The renderer evicted this image though nothing retired it.
    ImageEvicted(u32),
    /// This frame's window closed: its render state goes, after every
    /// render fact told before it.
    FrameClosed(u64),
    /// What the renderer's device imports of the browser's frames: its
    /// render node and its (fourcc, modifier) pairs. `None` without a
    /// device, or on one that cannot import DMA-BUFs.
    BrowserDisplay(Option<(u64, Vec<(u32, u64)>)>),
    /// The monitors as the window system last reported them, each with
    /// the native root frames on it (`render_thread::monitors`).
    Monitors(Vec<romacs_display_protocol::Monitor>),
    /// macOS's selected keyboard input source now: at the display's
    /// start, after a selection Lisp asked for, and on each change macOS
    /// reports (`crate::macos_input_source`).
    #[cfg(target_os = "macos")]
    InputSource(romacs_display_protocol::input_source::SelectedSource),
}

/// Frame reference in commands flowing from Emacs to the render thread.
///
/// Replaces raw `u64` `emacs_frame_id` — no sentinel values.
/// Matches GNU Emacs convention: 0 is never a valid frame ID
/// (`frame_next_id = 1` in GNU Emacs `frame.c:343`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum FrameRef {
    /// Route to the primary frame (resolved at render-time).
    Primary,
    /// Route to a specific frame by its Emacs-assigned ID.
    Frame(u64),
}

impl FrameRef {
    pub(crate) fn raw_id(&self) -> u64 {
        match self {
            Self::Primary => 0,
            Self::Frame(id) => *id,
        }
    }
}

impl From<FrameRef> for u64 {
    fn from(f: FrameRef) -> u64 {
        f.raw_id()
    }
}

/// Lifecycle commands for the render thread.
#[derive(Debug)]
pub(crate) enum LifecycleCommand {
    /// Shutdown the render thread
    Shutdown,
}

/// Window and chrome management commands.
#[derive(Debug)]
pub(crate) enum WindowCommand {
    ReportMonitors,
    /// GNU's whole-frame active/inactive ALPHA for FRAME, with the lower
    /// LIMIT (`frame-alpha-lower-limit'): the display applies it now and
    /// on every focus change.
    SetFrameAlpha { frame: u64, alpha: [f32; 2], limit: f32 },
    /// Set a top-level frame's window title
    SetWindowTitle { frame: FrameRef, title: String },
    SetMinimized { frame: u64, minimized: bool },
    /// Make a top-level frame's window fullscreen, maximized or neither.
    SetFullscreen { frame: FrameRef, state: romacs_display_protocol::FrameFullscreen },
    /// One bounded admission owns creation, readiness and independent rollback.
    RealizeFrame {
        frame: FrameRef,
        width: u32,
        height: u32,
        title: String,
        visual: Option<VisualConfig>,
        adopt_primary: bool,
        // Deferred realization owns readiness; legacy ownership is admission-only.
        // Answered as `InputEvent::Reply { request, .. }` when present.
        request: Option<u64>,
    },
    /// Associate the already-created primary OS window with its real Emacs frame ID.
    AdoptPrimaryFrame { frame: FrameRef },
    /// Destroy an OS window for a top-level Emacs frame
    DestroyWindow { frame: FrameRef },
    /// Request window attention (urgency hint / taskbar flash)
    RequestAttention { frame: FrameRef, urgent: bool },
}



/// Asset and embedded-content commands.
#[derive(Debug)]
pub(crate) enum AssetCommand {
    /// Load image from encoded data bytes (PNG, JPEG, SVG, etc.)
    /// Already-completed CPU semantics; the renderer only establishes residency.
    ImageLoadDecoded {
        load: ImageLoadToken,
        decoded: std::sync::Arc<romacs_renderer_wgpu::image_cache::SemanticImageDecoded>,
    },
    /// Retire an image after its last render presentation releases it.
    ImageRetire { image: ImageId },
    /// Create native model `id`: OBJ meshes drawn by the renderer's mesh
    /// pass at `view` on `background` (sRGB RGBA, alpha linear), `width`
    /// by `height` logical pixels.  It loads on its own thread.
    ModelCreate {
        id: u32,
        meshes: Vec<romacs_display_protocol::model::ModelMeshSpec>,
        view: romacs_display_protocol::model::ModelView,
        background: [f32; 4],
        width: u32,
        height: u32,
    },
    /// Lisp request number `req` for native model `id`.
    ModelUpdate {
        id: u32,
        req: u64,
        change: romacs_display_protocol::model::ModelChange,
    },
    /// Free surface `id` (a native model's, a document view's or another
    /// process's pictures') once no presented frame draws it.
    ModelFree { id: u32 },
    /// Show the document in `path` in a new view `id`, `width` by `height`
    /// logical pixels; it opens on the engine's threads.
    DocumentCreate {
        id: u32,
        path: std::path::PathBuf,
        password: Option<String>,
        width: u32,
        height: u32,
    },
    /// Lisp's request for document view `id`.
    DocumentUpdate {
        id: u32,
        change: romacs_display_protocol::document::DocumentChange,
    },
    /// Debug-only: latch the device-lost flag so the full device-loss
    /// recovery path (GPU rebuild + `Fact::DisplayReset`) runs against
    /// a healthy device. Sent by the hidden `romacs--debug-lose-device`
    /// builtin; never used in production paths.
    DebugSimulateDeviceLoss,
    /// Stream `stream_id`'s socket (`crate::external_frames`); it replaces
    /// the stream's last.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    ExternalFramesAttach { stream_id: u64, stream: std::os::unix::net::UnixStream },
    /// Stream `stream_id` is detached: its import thread ends.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    ExternalFramesDetach { stream_id: u64 },
}


/// Config and styling commands.
#[derive(Debug)]
// This public command enum preserves its established by-value payload API.
// Boxing `VisualConfig` only to narrow the enum would break downstream
// constructors and destructuring code.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ConfigCommand {
    /// Replace the complete, already validated visual configuration snapshot.
    SetVisualConfig(VisualConfig),
    /// Whether each key's press and release also goes to the evaluator as
    /// an [`InputEvent::KeyEdge`]: the selected buffer asked for them.
    KeyEdges(bool),
    /// Surface pointer subscription and capture (`render_thread::surface_pointer`).
    Pointer(crate::render_thread::PointerCommand),
    /// Whether the selected buffer composes the input method's text itself,
    /// and where (`render_thread::surface_ime`).
    SurfaceIme(Option<romacs_display_protocol::surface_ime::SurfaceIme>),
    /// What each modifier key of a Mac keyboard is to Emacs, for each kind
    /// of event, from GNU's NS modifier variables.
    #[cfg(target_os = "macos")]
    ModifierPolicy(romacs_display_protocol::modifier_policy::ModifierPolicies),
    /// Lisp ended the platform's request to quit without ending the
    /// session (`crate::app_quit`).
    #[cfg(target_os = "macos")]
    DeclineQuit,
    /// Lisp's request about macOS's keyboard input sources, answered on
    /// the main thread as `Reply::InputSource` to `request`.
    #[cfg(target_os = "macos")]
    InputSource { query: romacs_display_protocol::input_source::InputSourceRequest, request: u64 },
}

/// Clipboard requests routed through the display owner to its serialized worker.
///
/// The evaluator may await its answer (`InputEvent::Reply`), but the Winit
/// event loop only forwards the request and never performs native clipboard
/// I/O itself.
#[derive(Debug)]
pub(crate) enum ClipboardCommand {
    SetText {
        selection: ClipboardSelection,
        text: Option<String>,
        expires_at: Instant,
        request: u64,
    },
    GetText {
        selection: ClipboardSelection,
        expires_at: Instant,
        request: u64,
    },
}

impl ClipboardCommand {
    pub(crate) fn is_expired(&self) -> bool {
        let expires_at = match self {
            Self::SetText { expires_at, .. } | Self::GetText { expires_at, .. } => expires_at,
        };
        Instant::now() >= *expires_at
    }
}

/// One paint: the primary frame, the child frames shown over it, lowest
/// first, and the text animations drawn over the primary frame, each by
/// its key. A child or an animation absent from the next paint is removed.
#[derive(Debug)]
pub(crate) struct PaintScene {
    pub root: romacs_display_protocol::FrameGlyphBuffer,
    pub children: Vec<romacs_display_protocol::FrameGlyphBuffer>,
    pub text_animations: Vec<(u64, romacs_display_protocol::text_animation::TextAnimation)>,
    /// The scene is the first to show a native key's effect: it draws as
    /// soon as it arrives (`FrameCoordinator::scene_slot_open`).
    pub input: bool,
}

impl From<romacs_display_protocol::FrameGlyphBuffer> for PaintScene {
    fn from(root: romacs_display_protocol::FrameGlyphBuffer) -> Self {
        Self { root, children: Vec::new(), text_animations: Vec::new(), input: false }
    }
}

/// Command from Emacs to render thread
#[derive(Debug)]
// This public transport enum preserves its established by-value command API.
// Boxing `Config` would move the same downstream break one level outward.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RenderCommand {
    Paint(Box<PaintScene>),
    Lifecycle(LifecycleCommand),
    Window(WindowCommand),
    Asset(AssetCommand),
    Config(ConfigCommand),
    Clipboard(ClipboardCommand),
}

/// Channel capacities
// GNU Emacs' `kbd_buffer` holds 4096 input events and `tty_read_avail_input`
// stops reading terminal bytes when the buffer is under pressure rather than
// silently dropping command input.  Keep Romacs' render-to-evaluator input
// queue at the same scale and use backpressure for durable user input below.
pub(crate) const INPUT_CHANNEL_CAPACITY: usize = 4096;
const COMMAND_CHANNEL_CAPACITY: usize = 64;
/// The commands Lisp's model requests may keep waiting.  The rest of the
/// channel is a publication's (at most 16 asset loads and retirements, its
/// paint, the surface frees after it) and the other producers': a burst of
/// requests is refused as busy, never a frame.
pub(crate) const MODEL_REQUEST_ROOM: usize = COMMAND_CHANNEL_CAPACITY / 4;

/// Communication channels between threads
pub(crate) struct ThreadComms {
    /// Commands: Emacs → Render
    pub cmd_tx: CommandSender,
    pub cmd_rx: CommandReceiver,

    /// Input events: Render → Emacs
    pub input_tx: Sender<InputEvent>,
    pub input_rx: Receiver<InputEvent>,

    /// Facts and replies: Render → Emacs's input bridge
    pub facts_tx: Sender<Fact>,
    pub facts_rx: Receiver<Fact>,
}

impl ThreadComms {
    /// Create new thread communication channels
    pub fn new() -> Self {
        let (cmd_tx, cmd_rx) = command_channel(COMMAND_CHANNEL_CAPACITY);
        let (input_tx, input_rx) = bounded(INPUT_CHANNEL_CAPACITY);
        let (facts_tx, facts_rx) = crossbeam_channel::unbounded();
        Self {
            cmd_tx,
            cmd_rx,
            input_tx,
            input_rx,
            facts_tx,
            facts_rx,
        }
    }

    /// Split into Emacs-side and Render-side handles
    pub fn split(self) -> (EmacsComms, RenderComms) {
        let emacs = EmacsComms {
            cmd_tx: self.cmd_tx,
            input_rx: self.input_rx,
            facts_rx: self.facts_rx,
        };

        let render = RenderComms {
            input_interrupt: None,
            busy_completion_watch: Arc::default(),
            monitors_wanted: true,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            external_bindings: Arc::default(),
            keep_alive_without_frames: false,
            pixel_policy: crate::render_thread::PixelPolicy::Physical,
            maximize_primary: false,
            cmd_rx: self.cmd_rx,
            input_tx: self.input_tx,
            facts_tx: self.facts_tx,
        };

        (emacs, render)
    }
}

impl Default for ThreadComms {
    fn default() -> Self {
        Self::new()
    }
}

/// Emacs thread communication handle
pub(crate) struct EmacsComms {
    pub cmd_tx: CommandSender,
    pub input_rx: Receiver<InputEvent>,
    pub facts_rx: Receiver<Fact>,
}

/// The evaluator's out-of-band quit, as the render thread sees it. GNU
/// keyboard.c never queues the quit character typed while Lisp runs: it
/// sets `quit-flag' at once (handle_interrupt). The embedder decides which
/// key event is that character and counts it for a busy evaluator.
pub trait InputInterrupt: Send + Sync {
    /// Whether the key EVENT was taken as an interrupt instead of being
    /// queued: true only while the evaluator is busy.
    fn interrupt(&self, event: &InputEvent) -> bool;
    /// Current `discard-input` generation read at ingress (0 when unused).
    fn input_generation(&self) -> u64 { 0 }
    /// The last native window requested a close.
    fn window_closed(&self) {}
    /// One clock per busy buffer, sampled after arming the completion watch.
    fn busy_marks(&self, now: romacs_display_protocol::frame_time::EventTime) -> Vec<romacs_display_protocol::busy_logo::BusyMark>;
}

/// Render thread communication handle
pub(crate) struct RenderComms {
    pub pixel_policy: crate::render_thread::PixelPolicy,
    /// The primary window opens maximized (`PaintHost::maximize_primary`).
    pub maximize_primary: bool,
    /// The embedder's quit for a busy evaluator, when it has one.
    pub input_interrupt: Option<Arc<dyn InputInterrupt>>,
    pub(crate) busy_completion_watch: Arc<std::sync::atomic::AtomicBool>,
    /// A fresh `Fact::Monitors` is wanted: set by a query or a window's
    /// activation, taken once per event-loop pass (`render_thread::monitors`).
    pub(crate) monitors_wanted: bool,
    /// The (stream, producer)→surface bindings, which the session's
    /// sender sets as it binds (`PaintSender::bind_external_surface`).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) external_bindings: Arc<crate::external_frames::Shared>,
    /// Daemon root, rather than the primary native frame, owns display lifetime.
    pub keep_alive_without_frames: bool,
    pub cmd_rx: CommandReceiver,
    pub input_tx: Sender<InputEvent>,
    pub facts_tx: Sender<Fact>,
}

impl RenderComms {
    /// Record a pressed key's or a scroll's platform receive time in the
    /// presentation trace, when one is open.
    fn trace_input_received(event: &InputEvent) {
        #[cfg(not(target_os = "linux"))]
        let _ = event;
        #[cfg(target_os = "linux")]
        if romacs_display_protocol::present_trace::enabled() {
            let frame = match event {
                InputEvent::Key {
                    pressed: true,
                    emacs_frame_id,
                    ..
                } => *emacs_frame_id,
                InputEvent::PositionedPointer(PositionedPointerInput {
                    position,
                    action: PointerAction::Scroll { .. },
                    ..
                }) => position.target_frame_id,
                _ => return,
            };
            // The compositor's clock ID must match before subtraction.
            let time = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
            romacs_display_protocol::present_trace::input_received(
                frame,
                libc::CLOCK_MONOTONIC as u32,
                time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64,
            );
        }
    }

    fn should_log_delivery(event: &InputEvent) -> bool {
        matches!(event, InputEvent::WindowResize { .. } | InputEvent::WindowClose { .. } | InputEvent::WindowFocus { .. })
    }

    fn event_name(event: &InputEvent) -> &'static str {
        match event {
            InputEvent::Tracked { event, .. } => Self::event_name(event),
            InputEvent::Key { .. } => "key",
            InputEvent::PositionedPointer(PositionedPointerInput { action, .. }) => match action {
                PointerAction::Button { .. } => "positioned-pointer-button",
                PointerAction::Move { .. } => "positioned-pointer-move",
                PointerAction::Scroll { .. } => "positioned-pointer-scroll",
            },
            InputEvent::WindowResize { .. } => "window-resize",
            InputEvent::WindowFailed { .. } => "window-failed",
            InputEvent::WindowClose { .. } => "window-close",
            InputEvent::WindowFocus { .. } => "window-focus",
            InputEvent::Model { .. } => "model",
            InputEvent::Document { .. } => "document",
            InputEvent::KeyEdge(_) => "key-edge",
            InputEvent::SurfaceStreamEnded { .. } => "surface-stream-ended",
            InputEvent::SurfacePointer(_) => "surface-pointer",
            InputEvent::SurfaceIme(_) => "surface-ime",
            InputEvent::PresentationActivated { .. } => "presentation-activated",
        }
    }

    pub(crate) fn busy_marks(&self, now: romacs_display_protocol::frame_time::EventTime) -> Vec<romacs_display_protocol::busy_logo::BusyMark> {
        self.input_interrupt.as_ref().map_or_else(Vec::new, |hook| hook.busy_marks(now))
    }

    /// Tell the evaluator's input bridge FACT.  Never blocks: the bridge
    /// takes facts at once, whatever input waits.
    pub(crate) fn tell(&self, fact: Fact) {
        if self.facts_tx.send(fact).is_err() {
            tracing::debug!("tell: the evaluator's input bridge is gone");
        }
    }

    /// Queue a display input event for the input bridge.
    ///
    /// After converting the display event, the bridge owns notifying the
    /// evaluator's wait backend.
    pub(crate) fn send_input(&self, event: InputEvent) {
        if let InputEvent::WindowResize { width, height, emacs_frame_id, .. } = event {
            self.tell(Fact::WindowSize { frame: emacs_frame_id, width, height });
        }
        let delivery = pointer_delivery(&event);
        let terminal = matches!(event, InputEvent::WindowClose { emacs_frame_id: 0 });
        self.queue_input(event, delivery, terminal);
    }

    /// EVENT as `send_input` queues it, traced and stamped, for a sender
    /// that queues it itself without waiting on a full queue.
    pub(crate) fn prepared_input(&self, event: InputEvent) -> InputEvent {
        let delivery = pointer_delivery(&event);
        self.stamped(event, delivery)
    }

    /// EVENT traced, and with DELIVERY, stamped as the queue takes it.
    fn stamped(&self, event: InputEvent, delivery: Option<romacs_display_protocol::input_progress::InputDelivery>) -> InputEvent {
        Self::trace_input_received(&event);
        match self.stamp_delivery(&event, delivery) {
            Some(delivery) => InputEvent::Tracked { delivery, event: Box::new(event) },
            None => event,
        }
    }

    pub(super) fn send_window_close(&self, emacs_frame_id: u64, terminal: bool) {
        self.queue_input(InputEvent::WindowClose { emacs_frame_id }, None, terminal);
    }

    /// Native key repeats use evaluator consumption, not bridge dequeueing,
    /// to bound their backlog. Physical presses still use lossless delivery.
    #[cfg(test)]
    pub(super) fn send_key_input_with_receipt(
        &self,
        event: InputEvent,
        ingress: Option<romacs_display_protocol::frame_time::EventTime>,
    ) -> Option<romacs_display_protocol::input_progress::InputReceipt> {
        let (event, receipt) = self.prepared_key_input(event, ingress)?;
        self.send_prepared(event);
        receipt
    }

    /// Key EVENT, which the platform delivered at INGRESS, ready to queue,
    /// with the receipt of a press: none when the quit hook took it.
    pub(super) fn prepared_key_input(
        &self,
        event: InputEvent,
        ingress: Option<romacs_display_protocol::frame_time::EventTime>,
    ) -> Option<(InputEvent, Option<romacs_display_protocol::input_progress::InputReceipt>)> {
        if self.input_interrupt.as_ref().is_some_and(|hook| hook.interrupt(&event)) {
            return None;
        }
        let delivery = matches!(&event, InputEvent::Key { pressed: true, .. })
            .then(|| romacs_display_protocol::input_progress::InputDelivery::with_ingress(ingress));
        let receipt = delivery.as_ref().map(|delivery| delivery.receipt());
        Some((self.stamped(event, delivery), receipt))
    }

    fn stamp_delivery(
        &self,
        event: &InputEvent,
        delivery: Option<romacs_display_protocol::input_progress::InputDelivery>,
    ) -> Option<romacs_display_protocol::input_progress::InputDelivery> {
        let delivery = delivery?;
        if !is_discardable_user_input(event) { return Some(delivery); }
        let generation = self.input_interrupt.as_ref().map_or(0, |hook| hook.input_generation());
        Some(if generation != 0 { delivery.with_generation(generation) } else { delivery })
    }

    fn queue_input(
        &self,
        event: InputEvent,
        delivery: Option<romacs_display_protocol::input_progress::InputDelivery>,
        terminal: bool,
    ) {
        // A close orders with the render facts before it on their stream.
        if let InputEvent::WindowClose { emacs_frame_id } | InputEvent::WindowFailed { emacs_frame_id } = event {
            self.tell(Fact::FrameClosed(emacs_frame_id));
        }
        let event = self.stamped(event, delivery);
        let log_delivery = Self::should_log_delivery(&event);
        let event_name = Self::event_name(&event);
        if is_lossy_input_event(&event) {
            match self.input_tx.try_send(event) {
                Ok(()) => {
                    if log_delivery {
                        tracing::debug!("send_input: queued {}", event_name);
                    }
                }
                Err(TrySendError::Full(event)) => {
                    tracing::debug!(
                        "send_input: dropped lossy {} because the input queue is full",
                        Self::event_name(&event)
                    );
                }
                Err(TrySendError::Disconnected(event)) => {
                    tracing::warn!(
                        "send_input: dropped {} because the input queue is disconnected",
                        Self::event_name(&event)
                    );
                }
            }
            return;
        }

        // A full keyboard queue must not keep the close behind the turn
        // that needs it before it can read another event.
        if terminal && let Some(hook) = &self.input_interrupt { hook.window_closed(); }
        self.deliver(event, log_delivery, event_name);
    }

    /// EVENT, ready to queue (`prepared_input`), lossless: waits for room.
    pub(crate) fn send_prepared(&self, event: InputEvent) {
        let (log_delivery, event_name) = (Self::should_log_delivery(&event), Self::event_name(&event));
        self.deliver(event, log_delivery, event_name);
    }

    fn deliver(&self, event: InputEvent, log_delivery: bool, event_name: &str) {
        match self.input_tx.send(event) {
            Ok(()) => {
                if log_delivery {
                    tracing::debug!("send_input: queued {}", event_name);
                }
            }
            Err(err) => {
                tracing::warn!(
                    "send_input: dropped {} because the input queue is disconnected",
                    Self::event_name(&err.0)
                );
            }
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "tests/positioned_input_test.rs"]
mod positioned_input_test;

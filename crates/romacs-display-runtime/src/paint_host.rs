//! Core-free Seam P host using the existing native event loop and compositor.
//! `FrameGlyphBuffer` owns both font tables; no evaluator or font handle crosses
//! the native-thread boundary. Construct and run on the process main thread.

use crate::render_thread::{self, DisplaySelection, InitialWindowSize};
use crate::thread_comm::{
    ClipboardCommand, ClipboardSelection, EmacsComms, FrameRef, LifecycleCommand, RenderCommand,
    RenderComms, ThreadComms, WindowCommand,
};
use romacs_display_protocol::FrameGlyphBuffer;

/// The id of the evaluator's initial frame, `F1`: the frame a session's
/// first window shows. Every other frame has the id the evaluator gave it.
pub const INITIAL_FRAME: u64 = 1;

pub use crate::input_bridge::PaintDiagnostic;

pub struct PaintHost {
    event_loop: render_thread::RenderEventLoop,
    render: RenderComms,
    size: InitialWindowSize,
    title: String,
}

pub struct PaintSender {
    commands: crate::thread_comm::CommandSender,
    /// The render thread's input, as the input bridge passes it on.
    input: crossbeam_channel::Receiver<crate::thread_comm::InputEvent>,
    proxy: render_thread::RenderEventLoopProxy,
    /// What the render thread reported, as the input bridge keeps it.
    facts: std::sync::Arc<crate::input_bridge::Facts>,
    /// The last request id issued (`InputEvent::Reply`).
    requests: std::sync::atomic::AtomicU64,
    busy_completion_watch: std::sync::Arc<std::sync::atomic::AtomicBool>,
    input_cutoff: std::sync::Arc<crate::thread_comm::InputCutoff>,
    /// The (stream, producer)→surface bindings, the render thread's.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    external_bindings: std::sync::Arc<crate::external_frames::Shared>,
    /// The browser helper's stream, the same for every helper it starts.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    browser_stream: crate::external_frames::StreamId,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod external_surfaces;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod no_external_surfaces;
mod mac_app;
mod surface_ime;

impl PaintHost {
    /// Connect to this exact compositor, never the user's ambient X11 display.
    #[cfg(target_os = "linux")]
    pub fn wayland(
        socket: &std::path::Path,
        width: u32,
        height: u32,
        title: String,
    ) -> Result<(Self, PaintSender), String> {
        let display = DisplaySelection::from_env(Some(socket.as_os_str()))?;
        Self::new(&display, width, height, title, false)
    }

    /// A server's host: no window until [`PaintSender::realize`] asks
    /// for one, and the session outlives each window it shows. The GPU
    /// starts with the first window and stays for the next. Off Linux no
    /// other process's frames are imported (`crate::external_frames`).
    pub fn new(
        display: &DisplaySelection,
        width: u32,
        height: u32,
        title: String,
        server: bool,
    ) -> Result<(Self, PaintSender), String> {
        if width == 0 || height == 0 {
            return Err("paint host size must be nonzero".into());
        }
        let event_loop = render_thread::build_render_event_loop(display)?;
        let proxy = event_loop.create_proxy();
        let (EmacsComms { cmd_tx, input_rx, facts_rx }, mut render) = ThreadComms::new().split();
        let input_cutoff = std::sync::Arc::new(crate::thread_comm::InputCutoff::default());
        // The evaluator reads the render thread's events through its bridge.
        let (facts, input_rx) = crate::input_bridge::spawn(
            input_rx,
            facts_rx,
            crate::thread_comm::INPUT_CHANNEL_CAPACITY,
            input_cutoff.clone(),
        )
        .map_err(|error| format!("input bridge: {error}"))?;
        render.keep_alive_without_frames = server;
        render.pixel_policy = display.pixel_policy();
        if !server {
            cmd_tx
                .try_send(RenderCommand::Window(WindowCommand::AdoptPrimaryFrame {
                    frame: FrameRef::Frame(INITIAL_FRAME),
                }))
                .map_err(|error| error.to_string())?;
        }
        let busy_completion_watch = render.busy_completion_watch.clone();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let external_bindings = render.external_bindings.clone();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let browser_stream = external_bindings.new_stream();
        Ok((
            Self {
                event_loop,
                render,
                size: InitialWindowSize { width, height },
                title,
            },
            PaintSender {
                commands: cmd_tx,
                input: input_rx,
                proxy,
                facts,
                requests: std::sync::atomic::AtomicU64::new(0),
                busy_completion_watch,
                input_cutoff,
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                external_bindings,
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                browser_stream,
            },
        ))
    }

    /// Let the render thread take the quit character out of band while the
    /// evaluator is busy, and show that it is.
    pub fn set_input_interrupt(&mut self, hook: std::sync::Arc<dyn crate::thread_comm::InputInterrupt>) {
        self.render.input_interrupt = Some(hook);
    }

    /// Open the first window maximized: for a default size the screen may
    /// not hold (an X11 window manager shows it from its title bar down).
    pub fn maximize_primary(&mut self) {
        self.render.maximize_primary = true;
    }

    /// Run the event loop until the session ends, then END the session
    /// with how the loop ended. On macOS END may run inside `AppKit`'s wait
    /// on a request to quit, which the loop cannot return through
    /// (`crate::app_quit`).
    pub fn run(self, end: render_thread::SessionEnd) -> ! {
        render_thread::run_render_loop_current_thread(
            self.event_loop,
            self.render,
            self.size,
            self.title,
            end,
        )
    }
}

pub fn enable_key_latency_trace() {
    let _ = TRACE_START.set(std::time::Instant::now());
}
static TRACE_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// When the latency trace began, which its records' times count from.
pub fn trace_origin() -> Option<std::time::Instant> {
    TRACE_START.get().copied()
}

/// Under the latency trace, one line as FRAME's PRESENTATION draws:
/// `{"diagnostic":"drawn","frame":F,"presentation":P,"drawn_ns":N}`, N the
/// nanoseconds from the trace's start to DRAWN, when the render thread's
/// present call returned (not when the compositor showed it). A reader
/// joins a key's `latency-key` record to the first drawn presentation at
/// or after the key's.
pub(crate) fn trace_drawn(frame: u64, presentation: u64, drawn: romacs_display_protocol::frame_time::EventTime) {
    if let Some(start) = TRACE_START.get() {
        let since = drawn.saturating_since(romacs_display_protocol::frame_time::EventTime::from_observed_instant(*start));
        eprintln!("{{\"diagnostic\":\"drawn\",\"frame\":{frame},\"presentation\":{presentation},\"drawn_ns\":{}}}", since.as_nanos());
    }
}
/// Under the latency trace, one line as a GPU startup PHASE ends:
/// `romacs-gpu: {"phase": PHASE, "ms": since the trace was enabled}`.
pub(crate) fn trace_gpu(phase: &str) {
    if let Some(start) = TRACE_START.get() {
        eprintln!("romacs-gpu: {{\"phase\":\"{phase}\",\"ms\":{:.1}}}", start.elapsed().as_secs_f64() * 1000.0);
    }
}

/// Take the renderer's subscription after publishing evaluator idleness.
pub(crate) fn take_busy_completion_watch(watch: &std::sync::atomic::AtomicBool) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    watch.load(SeqCst) && watch.swap(false, SeqCst)
}

impl PaintSender {
    /// The evaluator finished its turn or is waiting for input. Wake the
    /// render loop if its busy mark can otherwise sleep until the next burst.
    pub fn evaluator_idle(&self) {
        if take_busy_completion_watch(&self.busy_completion_watch) {
            self.proxy.wake_up();
        }
    }

    fn next_request(&self) -> u64 {
        self.requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    /// Call WAKE, from the input bridge, when a presentation of any frame
    /// newer than any before it has rendered: a paint's completion then ends a wait
    /// for input itself. One waiter per sender: a second registration
    /// would leave its wait unwoken, and is refused.
    ///
    /// # Panics
    ///
    /// When a waiter is already registered on this sender.
    pub fn on_render(&self, wake: std::sync::Arc<dyn Fn() + Send + Sync>) {
        romacs_display_protocol::call_count::count("sender.on_render");
        let registered = self.facts.on_render(wake);
        assert!(registered, "one render waiter per paint sender");
    }

    /// FRAME's window size in logical pixels, as its last resize said: None
    /// before one did.  The evaluator learns it from input; a painter that
    /// draws before the evaluator reads any (the launch screen) asks here.
    pub fn window_size(&self, frame: u64) -> Option<(u32, u32)> {
        romacs_display_protocol::call_count::count("sender.window_size");
        self.facts.window_size(frame)
    }

    /// Whether the window draws on a software rasterizer: None until the
    /// render thread has chosen its adapter.
    pub fn software_adapter(&self) -> Option<bool> {
        romacs_display_protocol::call_count::count("sender.software_adapter");
        self.facts.software_adapter()
    }

    /// Read CLIPBOARD text through the existing display-owned worker. Only the
    /// evaluator waits, for at most one second; native I/O never runs here or
    /// on the render thread. Absence of text is distinct from transport errors.
    pub fn clipboard_text(&self) -> Result<Option<String>, String> {
        romacs_display_protocol::call_count::count("sender.clipboard_text");
        self.clipboard_request(
            |expires_at, request| ClipboardCommand::GetText { selection: ClipboardSelection::Clipboard, expires_at, request },
            |reply| match reply {
                crate::thread_comm::Reply::Text(text) => text,
                other => Err(format!("clipboard read answered {other:?}")),
            },
        )
    }

    /// Publish owned CLIPBOARD text through the same worker. A timeout is not
    /// a background-command result or proof of cancellation: native work that
    /// already started may finish later; queued expired requests are rejected.
    pub fn set_clipboard_text(&self, text: &str) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.set_clipboard_text");
        self.clipboard_request(
            |expires_at, request| ClipboardCommand::SetText {
                selection: ClipboardSelection::Clipboard,
                text: Some(text.to_owned()),
                expires_at,
                request,
            },
            |reply| match reply {
                crate::thread_comm::Reply::Done(done) => done,
                other => Err(format!("clipboard write answered {other:?}")),
            },
        )
    }

    /// A clipboard request by id, answered within a second: COMMAND made
    /// with its deadline and id, its reply read by ANSWER.
    fn clipboard_request<T: Send + 'static>(
        &self,
        command: impl FnOnce(std::time::Instant, u64) -> ClipboardCommand,
        answer: fn(crate::thread_comm::Reply) -> Result<T, String>,
    ) -> Result<T, String> {
        self.request_reply("clipboard", |expires_at, request| RenderCommand::Clipboard(command(expires_at, request)), answer)
    }

    /// A WHAT request by id, answered within a second: COMMAND made with
    /// its deadline and id, its reply read by ANSWER.
    fn request_reply<T: Send + 'static>(
        &self,
        what: &str,
        command: impl FnOnce(std::time::Instant, u64) -> RenderCommand,
        answer: fn(crate::thread_comm::Reply) -> Result<T, String>,
    ) -> Result<T, String> {
        let expires_at = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let (reply, response) = crossbeam_channel::bounded(1);
        let request = self.next_request();
        self.facts.expect(request, Box::new(move |done| { let _ = reply.send(answer(done)); }));
        if let Err(error) = self.commands.try_send(command(expires_at, request)) {
            self.facts.forget(request);
            return Err(format!("{what} request could not be queued: {error}"));
        }
        self.proxy.wake_up();
        response.recv_deadline(expires_at).map_err(|error| match error {
            crossbeam_channel::RecvTimeoutError::Timeout => format!("{what} request timed out"),
            crossbeam_channel::RecvTimeoutError::Disconnected => format!("{what} reply channel closed"),
        })?
    }

    /// Wait for a successfully rendered presentation of FRAME, not merely
    /// ingress activation: PRESENTATION or a later one, since this bounded
    /// snapshot retains only the latest. No sample exists before the frame's
    /// first successful render.
    pub fn wait_for_render(
        &self,
        frame: u64,
        presentation: u64,
        timeout: std::time::Duration,
    ) -> Result<PaintDiagnostic, String> {
        romacs_display_protocol::call_count::count(if timeout.is_zero() { "sender.render_poll" } else { "sender.wait_for_render" });
        self.facts.wait_for_render(frame, presentation, timeout)
    }

    /// Queue one complete top-level frame, including `fonts` and
    /// `char_fonts`. Returns backpressure rather than silently dropping a
    /// repaint. The producer must use a fresh nonzero presentation ID for
    /// every revision.
    pub fn submit(&self, frame: FrameGlyphBuffer) -> Result<(), String> {
        self.submit_scene(frame, Vec::new(), Vec::new(), false)
    }

    /// Queue a top-level frame, the child frames shown over it, lowest
    /// first, and the text animations drawn over it, as one paint: each
    /// child's parent is the frame or a child before it, and each carries
    /// the frame's presentation. A child or an animation the frame's last
    /// scene showed and this one does not is removed. INPUT when the scene
    /// is the first to show a native key's effect: the renderer draws it
    /// as it arrives rather than at the display's next refresh.
    pub fn submit_scene(
        &self,
        frame: FrameGlyphBuffer,
        children: Vec<FrameGlyphBuffer>,
        text_animations: Vec<(u64, romacs_display_protocol::text_animation::TextAnimation)>,
        input: bool,
    ) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.submit_scene");
        validate_frame(&frame)?;
        validate_children(&frame, &children)?;
        let scene = crate::thread_comm::PaintScene { root: frame, children, text_animations, input };
        let result = self.commands
            .try_send(RenderCommand::Paint(Box::new(scene)))
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }

    /// Make DECODED, pixels already decoded, resident in the renderer's
    /// image cache as IMAGE (load ATTEMPT, from 1): the renderer only
    /// uploads them, before any later-sent frame draws IMAGE.  False, and
    /// nothing sent, while the command channel is full.
    pub fn load_image(&self, image: u32, attempt: u64,
                      decoded: std::sync::Arc<romacs_renderer_wgpu::image_cache::SemanticImageDecoded>) -> Result<bool, String> {
        use romacs_display_protocol::{ImageId, ImageLoadAttempt, ImageLoadToken};
        romacs_display_protocol::call_count::count("sender.load_image");
        let attempt = ImageLoadAttempt::new(attempt).ok_or("image load attempts start at 1")?;
        let load = ImageLoadToken::new(ImageId::new(image), attempt);
        self.send_asset(crate::thread_comm::AssetCommand::ImageLoadDecoded { load, decoded })
    }

    /// Release IMAGE's texture once no presented frame draws it.  False,
    /// and nothing sent, while the command channel is full.
    pub fn retire_image(&self, image: u32) -> Result<bool, String> {
        romacs_display_protocol::call_count::count("sender.retire_image");
        self.send_asset(crate::thread_comm::AssetCommand::ImageRetire { image: romacs_display_protocol::ImageId::new(image) })
    }

    /// The images the renderer lost since the last call: those it evicted,
    /// and whether a GPU rebuild lost them all.
    pub fn take_lost_images(&self) -> (Vec<u32>, bool) {
        romacs_display_protocol::call_count::count("sender.take_lost_images");
        self.facts.take_lost_images()
    }

    /// Whether a GPU rebuild lost every image since the last take.
    pub fn images_reset_pending(&self) -> bool {
        romacs_display_protocol::call_count::count("sender.images_reset_pending");
        self.facts.images_reset_pending()
    }

    /// Debug: rebuild the GPU state as after a device loss
    /// (`romacs--debug-lose-device`). Whether the request went.
    pub fn debug_lose_device(&self) -> Result<bool, String> {
        romacs_display_protocol::call_count::count("sender.debug_lose_device");
        self.send_asset(crate::thread_comm::AssetCommand::DebugSimulateDeviceLoss)
    }

    /// Whether a GPU renderer is live now, so a native model can be drawn
    /// (`romacs-model-available-p`).
    #[must_use]
    pub fn model_renderer_live(&self) -> bool {
        romacs_display_protocol::call_count::count("sender.model_renderer_live");
        self.facts.model_renderer()
    }

    /// Create native model surface ID from MESHES at VIEW on BACKGROUND
    /// (sRGB RGBA), LOGICAL pixels in size. It loads on the renderer's own
    /// thread; its outcome arrives as an `InputEvent::Model`. False, and
    /// nothing sent, while the command channel is full.
    ///
    /// # Errors
    /// The render thread is gone.
    pub fn create_model(
        &self,
        id: u32,
        meshes: Vec<romacs_display_protocol::model::ModelMeshSpec>,
        view: romacs_display_protocol::model::ModelView,
        background: [f32; 4],
        logical: (u32, u32),
    ) -> Result<bool, String> {
        let (width, height) = logical;
        romacs_display_protocol::call_count::count("sender.create_model");
        self.send_model_request(crate::thread_comm::AssetCommand::ModelCreate { id, meshes, view, background, width, height })
    }

    /// Lisp request REQ for native model ID.  False while the channel is full.
    ///
    /// # Errors
    /// The render thread is gone.
    pub fn update_model(
        &self,
        id: u32,
        req: u64,
        change: romacs_display_protocol::model::ModelChange,
    ) -> Result<bool, String> {
        romacs_display_protocol::call_count::count("sender.update_model");
        self.send_model_request(crate::thread_comm::AssetCommand::ModelUpdate { id, req, change })
    }

    /// Show the document in PATH, opened with PASSWORD, in a new view ID of
    /// LOGICAL pixels.  False while the channel is full.
    ///
    /// # Errors
    /// The render thread is gone.
    pub fn create_document(&self, id: u32, path: std::path::PathBuf, password: Option<String>, logical: (u32, u32)) -> Result<bool, String> {
        let (width, height) = logical;
        romacs_display_protocol::call_count::count("sender.create_document");
        self.send_model_request(crate::thread_comm::AssetCommand::DocumentCreate { id, path, password, width, height })
    }

    /// Lisp's request CHANGE for document view ID.  False while the channel is full.
    ///
    /// # Errors
    /// The render thread is gone.
    pub fn update_document(&self, id: u32, change: romacs_display_protocol::document::DocumentChange) -> Result<bool, String> {
        romacs_display_protocol::call_count::count("sender.update_document");
        self.send_model_request(crate::thread_comm::AssetCommand::DocumentUpdate { id, change })
    }

    /// Free surface ID once no presented frame draws it: native models
    /// are the only surfaces the evaluator makes.  False while the channel
    /// is full.
    ///
    /// # Errors
    /// The render thread is gone.
    pub fn free_surface(&self, id: u32) -> Result<bool, String> {
        romacs_display_protocol::call_count::count("sender.free_surface");
        self.send_asset(crate::thread_comm::AssetCommand::ModelFree { id })
    }

    /// The renderer device's DRM render node and the DMA-BUF (fourcc,
    /// modifier) pairs it imports, for the browser helper's
    /// `Request::Display`. It never waits: the render thread tells it as
    /// each device is made, and until then, or on a device that cannot
    /// import (another backend, a driver without the extensions), it is
    /// `None`. A caller starting the helper early waits for the window's
    /// first render (`wait_for_render`), by which the device exists.
    #[must_use]
    pub fn browser_display(&self) -> Option<(u64, Vec<(u32, u64)>)> {
        romacs_display_protocol::call_count::count("sender.browser_display");
        self.facts.browser_display()
    }

    /// Send Lisp's model request COMMAND within `MODEL_REQUEST_ROOM`: false
    /// once that many commands wait, so requests never fill the channel a
    /// frame needs.
    fn send_model_request(&self, command: crate::thread_comm::AssetCommand) -> Result<bool, String> {
        self.send_asset_within(command, crate::thread_comm::MODEL_REQUEST_ROOM)
    }

    /// Send an asset COMMAND: whether it went, false while the channel is
    /// full (its sender sends it again later).
    fn send_asset(&self, command: crate::thread_comm::AssetCommand) -> Result<bool, String> {
        self.send_asset_within(command, usize::MAX)
    }

    /// Send asset COMMAND unless LIMIT commands already wait.
    fn send_asset_within(&self, command: crate::thread_comm::AssetCommand, limit: usize) -> Result<bool, String> {
        let result = match self.commands.try_send_within(RenderCommand::Asset(command), limit) {
            Ok(()) => Ok(true),
            Err(crossbeam_channel::TrySendError::Full(_)) => Ok(false),
            Err(error) => Err(error.to_string()),
        };
        self.proxy.wake_up();
        result
    }

    /// Apply FRAME's `alpha' setter, a top-level frame's or a child's: ALPHA
    /// while active and inactive (negative leaves its opacity alone),
    /// raised to LIMIT.
    pub fn set_frame_alpha(&self, frame: u64, alpha: [f32; 2], limit: f32) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.set_frame_alpha");
        // Never refused for room (`exempt_from_capacity`): the display owns
        // the state, so a dropped command would be a lost setting.
        let result = self.commands
            .try_send(RenderCommand::Window(WindowCommand::SetFrameAlpha { frame, alpha, limit }))
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }

    /// A server's window for FRAME, WIDTH by HEIGHT: made when none shows,
    /// asked for the focus when one does. The receiver answers once the
    /// window and its surface exist (or failed), within 30 s; paint the
    /// frame after that.
    pub fn realize(
        &self,
        frame: u64,
        width: u32,
        height: u32,
        title: String,
    ) -> Result<crossbeam_channel::Receiver<Result<(), String>>, String> {
        romacs_display_protocol::call_count::count("sender.realize");
        let (reply, ready) = crossbeam_channel::bounded(1);
        let request = self.next_request();
        // A window made after its waiter gave up is destroyed, not left.
        let (commands, proxy) = (self.commands.clone(), self.proxy.clone());
        self.facts.expect(request, Box::new(move |answer| {
            let made = match answer {
                crate::thread_comm::Reply::Done(made) => made,
                other => Err(format!("window realization answered {other:?}")),
            };
            if reply.send(made.clone()).is_err() && made.is_ok() {
                let _ = commands.try_send(RenderCommand::Window(WindowCommand::DestroyWindow { frame: FrameRef::Frame(frame) }));
                proxy.wake_up();
            }
        }));
        let result = self.commands
            .try_send_superseding(RenderCommand::Window(WindowCommand::RealizeFrame {
                frame: FrameRef::Frame(frame),
                width,
                height,
                title,
                visual: None,
                adopt_primary: frame == INITIAL_FRAME,
                request: Some(request),
            }))
            .map_err(|error| error.to_string());
        match result {
            Ok(Some(RenderCommand::Window(WindowCommand::RealizeFrame { request: Some(old), .. }))) => self.facts.forget(old),
            Err(_) => self.facts.forget(request),
            _ => {}
        }
        self.proxy.wake_up();
        result.map(|_| ready)
    }

    /// The monitors and the native root frames on each, in the editor's
    /// pixels, as the window system last reported them: never waits. Each
    /// call requests a refresh if the queue has room. The render thread
    /// reports at most once per pass (`render_thread::monitors`).
    pub fn monitors(&self) -> Vec<romacs_display_protocol::Monitor> {
        romacs_display_protocol::call_count::count("sender.monitors");
        if self.commands.try_send(RenderCommand::Window(WindowCommand::ReportMonitors)).is_ok() {
            self.proxy.wake_up();
        }
        self.facts.monitors()
    }

    /// The frame whose window the pointer is over, and where in it, if it
    /// is over one.
    pub fn pointer(&self) -> Option<(u64, (i32, i32))> {
        romacs_display_protocol::call_count::count("sender.pointer");
        self.facts.pointer()
    }

    /// What the render thread saw of native key repeat since the last take.
    #[must_use]
    pub fn take_key_repeats(&self) -> romacs_display_protocol::key_repeat_log::KeyRepeatCounts {
        romacs_display_protocol::call_count::count("sender.take_key_repeats");
        self.facts.take_key_repeats()
    }

    /// Title FRAME's window (xdisp.c gui_consider_frame_title).
    pub fn set_title(&self, frame: u64, title: String) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.set_title");
        let result = self.commands
            .try_send(RenderCommand::Window(WindowCommand::SetWindowTitle { frame: FrameRef::Frame(frame), title }))
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }

    /// Ask FRAME's native window to be STATE (its `fullscreen` parameter).
    /// Sent rather than tried: a dropped request would leave the window as it was.
    ///
    /// # Errors
    /// The render thread is gone.
    pub fn set_fullscreen(&self, frame: u64, state: romacs_display_protocol::FrameFullscreen) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.set_fullscreen");
        let result = self.commands
            .send(RenderCommand::Window(WindowCommand::SetFullscreen { frame: FrameRef::Frame(frame), state }))
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }

    /// Apply a change of FRAME's iconified state to its native window.
    ///
    /// # Errors
    /// Returns an error if the window command cannot be queued.
    pub fn set_minimized(&self, frame: u64, minimized: bool) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.set_minimized");
        let result = self.commands.try_send(RenderCommand::Window(WindowCommand::SetMinimized { frame, minimized }))
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }

    /// Close a server's window of FRAME; the render loop and the GPU stay.
    pub fn hide(&self, frame: u64) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.hide");
        let result = self.commands
            .try_send(RenderCommand::Window(WindowCommand::DestroyWindow { frame: FrameRef::Frame(frame) }))
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }

    /// Show CONFIG, the visual configuration Lisp asked for, on every
    /// window from the next paint. Sent rather than tried: a dropped
    /// configuration would leave an option silently without effect.
    pub fn set_visual_config(&self, config: romacs_display_protocol::VisualConfig) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.set_visual_config");
        let result = self.commands
            .send(RenderCommand::Config(crate::thread_comm::ConfigCommand::SetVisualConfig(config)))
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }

    /// Whether each key's press and release also comes back as an
    /// `InputEvent::KeyEdge`: the selected buffer wants them.
    ///
    /// # Errors
    /// The render thread is gone.
    pub fn set_key_edges(&self, on: bool) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.set_key_edges");
        let result = self.commands
            .send(RenderCommand::Config(crate::thread_comm::ConfigCommand::KeyEdges(on)))
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }

    /// Whether the pointer over a surface also comes back as an
    /// `InputEvent::SurfacePointer`: the selected buffer wants it.
    ///
    /// # Errors
    /// The render thread is gone.
    pub fn set_surface_pointers(&self, on: bool) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.set_surface_pointers");
        self.send_pointer(crate::render_thread::PointerCommand::Subscribe(on))
    }

    /// Capture the pointer for SURFACE as GENERATION: the render thread
    /// answers with a `capture` event of it, active or failed. A capture
    /// asked for before, still waiting, is superseded, never taken nor
    /// answered: its generation, if any. Never waits on a full channel.
    ///
    /// # Errors
    /// The render thread is gone.
    pub fn capture_pointer(&self, surface_id: u32, generation: u64) -> Result<Option<u64>, String> {
        use crate::render_thread::PointerCommand;
        romacs_display_protocol::call_count::count("sender.capture_pointer");
        let capture = PointerCommand::Capture { surface_id, generation, refusal: None };
        let command = RenderCommand::Config(crate::thread_comm::ConfigCommand::Pointer(capture));
        let replaced = self.commands.try_send_superseding(command).map_err(|error| error.to_string());
        self.proxy.wake_up();
        Ok(match replaced? {
            Some(RenderCommand::Config(crate::thread_comm::ConfigCommand::Pointer(PointerCommand::Capture { generation, .. }))) => Some(generation),
            _ => None,
        })
    }

    /// Let any pointer capture go for REASON, which the surface hears.
    ///
    /// # Errors
    /// The render thread is gone.
    pub fn release_pointer(&self, reason: romacs_display_protocol::surface_pointer::PointerResetReason) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.release_pointer");
        self.send_pointer(crate::render_thread::PointerCommand::Release(reason))
    }

    fn send_pointer(&self, command: crate::render_thread::PointerCommand) -> Result<(), String> {
        let result = self.commands
            .send(RenderCommand::Config(crate::thread_comm::ConfigCommand::Pointer(command)))
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }

    /// Ask the compositor to bring FRAME's window to the user.
    pub fn raise(&self, frame: u64) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.raise");
        let result = self.commands
            .try_send(RenderCommand::Window(WindowCommand::RequestAttention { frame: FrameRef::Frame(frame), urgent: false }))
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }

    pub fn input(&self) -> &crossbeam_channel::Receiver<crate::thread_comm::InputEvent> {
        romacs_display_protocol::call_count::count("sender.input");
        &self.input
    }

    /// Advance the input ingress discard cutoff (`discard-input`), dropping
    /// user input stamped at or before now across the bridge and evaluator.
    pub fn discard_input(&self) -> u64 {
        romacs_display_protocol::call_count::count("sender.discard_input");
        self.input_cutoff.discard_now()
    }

    /// Whether EVENT was stamped at or before the current `discard-input` cutoff.
    #[must_use]
    pub fn input_discarded(&self, event: &crate::thread_comm::InputEvent) -> bool {
        self.input_cutoff.is_discarded(event)
    }

    /// Shared ingress discard cutoff, for filtering reads off `self.input()`.
    #[must_use]
    pub fn input_cutoff(&self) -> &std::sync::Arc<crate::thread_comm::InputCutoff> {
        &self.input_cutoff
    }

    pub fn shutdown(&self) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.shutdown");
        let result = self.commands
            .try_send(RenderCommand::Lifecycle(LifecycleCommand::Shutdown))
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }
}

impl Drop for PaintSender {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// Children of ROOT, distinct and none ROOT itself, each parented to ROOT
/// or to a child before it: the scene lists them lowest first, and a
/// child is drawn above its parent.
pub(crate) fn validate_children(root: &FrameGlyphBuffer, children: &[FrameGlyphBuffer]) -> Result<(), String> {
    let root_id = root.frame_placement.frame().get();
    let mut ids = std::collections::HashSet::new();
    for child in children {
        let placement = child.frame_placement;
        let id = placement.frame().get();
        let parented = placement.parent().map(|p| p.get()).is_some_and(|p| p == root_id || ids.contains(&p));
        if id == root_id
            || !parented
            || !ids.insert(id)
            || child.presentation_id != root.presentation_id
            || placement.presentation() != root.presentation_id
            || !(child.width.is_finite() && child.height.is_finite() && child.width > 0.0 && child.height > 0.0)
        {
            return Err("paint host requires distinct child frames of the root presentation".into());
        }
    }
    Ok(())
}

/// ROOT is a top-level frame: no parent, at its own origin, a positive
/// size, and a nonzero presentation it carries.
pub(crate) fn validate_frame(frame: &FrameGlyphBuffer) -> Result<(), String> {
    let rect = frame.frame_placement.outer_in_parent();
    if !frame.width.is_finite()
        || !frame.height.is_finite()
        || frame.width <= 0.0
        || frame.height <= 0.0
        || rect.x() != 0.0
        || rect.y() != 0.0
        || rect.width() != frame.width
        || rect.height() != frame.height
    {
        return Err("paint host requires coherent positive root geometry".into());
    }
    if frame.frame_placement.parent().is_some()
        || frame.presentation_id.get() == 0
        || frame.frame_placement.presentation() != frame.presentation_id
    {
        return Err("paint host requires a coherent nonzero top-level presentation".into());
    }
    Ok(())
}

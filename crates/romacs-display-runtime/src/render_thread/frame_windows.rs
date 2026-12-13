//! The primary GUI frame window of the render thread.
//!
//! Romacs shows one native window, the primary: every paint draws into it,
//! and child frames are composed inside it as overlays. This module owns
//! that window's native and render state and the mapping between its winit
//! id and the Emacs frame it shows, which a server makes, closes and makes
//! again as its frames come and go.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use winit::dpi::{PhysicalPosition, PhysicalSize, Position, Size};
use winit::window::{ImeRequest, ImeRequestData, Window, WindowId};

use super::cursor::CursorTarget;
use super::PixelPolicy;
use super::state::ImeCursorArea;
use romacs_display_protocol::frame_glyphs::FrameGlyphBuffer;
use romacs_display_protocol::{DeviceScale, FrameFullscreen, RetainedImageSet, SurfaceState};

mod fullscreen;
mod native;
mod render_state;
pub(crate) use native::GuiFrameNativeWindowState;
pub(super) use native::NativeTextInputPolicy;
pub(crate) use render_state::{GuiFrameRenderState, ImePreedit};
pub(super) use render_state::newly_active_presentation;

/// Give WINDOW a one-unit minimum size and resize increment.
///
/// GNU gtkutil.c:xg_wm_set_size_hint sets the minimum together with the
/// resize increments. On Wayland winit snaps floating windows relative to
/// their minimum surface size, so leaving its default minimum in place
/// shrinks even an already aligned text grid. Units follow PIXELS: Wayland
/// and Cocoa sizes are logical, X11's are physical.
fn apply_window_size_floor(pixels: PixelPolicy, window: &dyn Window) {
    window.set_min_surface_size(Some(pixels.window_size(1, 1)));
    window.set_surface_resize_increments(Some(pixels.window_size(1, 1)));
}

/// Move the IME candidate box, which is what the deprecated
/// `Window::set_ime_cursor_area` did: the update only means something once
/// the IME is enabled with the cursor-area capability, and its outcome is
/// nothing this side can act on.
fn request_ime_cursor_area(window: &dyn Window, position: Position, size: Size) {
    if window
        .ime_capabilities()
        .is_some_and(|capabilities| capabilities.cursor_area())
    {
        let _ = window.request_ime_update(ImeRequest::Update(
            ImeRequestData::default().with_cursor_area(position, size),
        ));
    }
}

/// Per-window state for a native top-level frame.
///
/// The native window is either still to be made ([`FrameLifecycle::Pending`],
/// holding what it is made with) or live ([`FrameLifecycle::Active`]); the
/// input state the window keeps across that edge lives here, once.
#[expect(clippy::struct_excessive_bools, reason = "pointer capture, cursor hiding, IME and minimization are independent native window properties")]
pub(crate) struct GuiFrameWindowState {
    pub(super) lifecycle: FrameLifecycle,
    pub(super) scene: super::state::SceneDraw,
    pub(super) scene_children: Vec<u64>,
    /// A scale notification is not yet a size observation. Keep it out of
    /// committed render geometry until the corresponding native size is known.
    pub(super) pending_scale_factor: Option<f64>,
    /// Typing hid the pointer over this window.
    mouse_hidden_for_typing: bool,
    /// A surface captured the pointer: it stays hidden whatever typing does.
    pointer_captured: bool,
    ime_enabled: bool,
    /// The IME cursor area last asked of the native window.
    last_ime_cursor_area: Option<ImeCursorArea>,
    /// The `fullscreen` parameter last asked, replayed onto a made window;
    /// None leaves the window as the platform makes it.
    pub(super) fullscreen: Option<FrameFullscreen>,
    pub(super) minimized: bool,
    pub render: GuiFrameRenderState,
}

/// Whether the native window exists yet.
pub(super) enum FrameLifecycle {
    /// Before the native window is made: what it is made with.
    Pending {
        width: u32,
        height: u32,
        scale_factor: f64,
        /// The title the native window is made with.
        title: String,
    },
    /// A live winit native window and wgpu surface.
    Active { native: GuiFrameNativeWindowState },
}

impl FrameLifecycle {
    pub fn native(&self) -> Option<&GuiFrameNativeWindowState> {
        match self {
            Self::Active { native } => Some(native),
            Self::Pending { .. } => None,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    pub fn window(&self) -> Option<&Arc<dyn Window>> {
        self.native().map(|n| &n.window)
    }

    pub fn native_size(&self) -> (u32, u32) {
        match self {
            Self::Active { native } => (native.width, native.height),
            Self::Pending { width, height, .. } => (*width, *height),
        }
    }

    pub fn scale_factor(&self) -> f64 {
        match self {
            Self::Active { native } => native.scale_factor,
            Self::Pending { scale_factor, .. } => *scale_factor,
        }
    }

    /// The title a window still waiting for its native window is made with.
    pub(super) fn pending_title(&self) -> Option<&str> {
        match self {
            Self::Active { .. } => None,
            Self::Pending { title, .. } => Some(title),
        }
    }

    pub fn request_redraw(&self) {
        if let Self::Active { native } = self {
            super::frame_stats::count(&super::frame_stats::REDRAW_REQUESTS);
            native.window.request_redraw();
        }
    }
}

impl GuiFrameWindowState {
    /// FRAME's window, WIDTH by HEIGHT and titled TITLE once made.
    pub(super) fn pending(frame: u64, width: u32, height: u32, title: String) -> Self {
        Self {
            lifecycle: FrameLifecycle::Pending { width, height, scale_factor: 1.0, title },
            scene: super::state::SceneDraw::Drawn,
            scene_children: Vec::new(),
            pending_scale_factor: None,
            mouse_hidden_for_typing: false,
            pointer_captured: false,
            ime_enabled: false,
            last_ime_cursor_area: None,
            fullscreen: None,
            minimized: false,
            render: GuiFrameRenderState::new_without_device(frame),
        }
    }

    pub(super) fn content_size(&self) -> (u32, u32) {
        match &self.lifecycle {
            FrameLifecycle::Active { native } => native.content_size(),
            FrameLifecycle::Pending { width, height, .. } => (*width, *height),
        }
    }

    /// Record every native observation, including suspension, independently
    /// of whether a GPU surface can be configured for it.
    fn observe_surface_size(&mut self, width: u32, height: u32) -> SurfaceState {
        let scale = DeviceScale::new(self.lifecycle.scale_factor() as f32)
            .expect("effective window scale is finite and positive");
        let surface_state = SurfaceState::from_device_size(width, height, scale)
            .expect("wgpu surface dimensions have finite logical extents");
        let surface_state = match &mut self.lifecycle {
            FrameLifecycle::Active { native } => {
                native.width = width;
                native.height = height;
                native.surface_state()
            }
            FrameLifecycle::Pending {
                width: pw,
                height: ph,
                ..
            } => {
                *pw = width;
                *ph = height;
                surface_state
            }
        };
        self.render.set_surface_state(surface_state);
        surface_state
    }

    pub(crate) fn handle_resize(
        &mut self,
        device: &wgpu::Device,
        instance: &wgpu::Instance,
        width: u32,
        height: u32,
    ) {
        if let Some(scale_factor) = self.pending_scale_factor.take() {
            self.set_scale_factor(scale_factor);
        }
        let SurfaceState::Drawable(surface) = self.observe_surface_size(width, height) else {
            return;
        };
        if let FrameLifecycle::Active { native } = &mut self.lifecycle {
            native.surface_config.width = surface.device_width().get();
            native.surface_config.height = surface.device_height().get();
            // The GL backend's emulated swapchain does not survive a
            // reconfigure-and-keep-surface resize: presents after it land a
            // buffer with stale geometry (the present-path contract test
            // shows exactly the stale-height fraction).  Rebuilding the
            // surface from the window gives EGL a fresh window surface at
            // the new size; every other backend reconfigures in place, as
            // the same contract verifies for Vulkan.
            native.surface_configure_or_rebuild(device, instance);
            self.render.compositor.dirty = true;
        }
    }

    fn set_scale_factor(&mut self, effective_scale: f64) {
        match &mut self.lifecycle {
            FrameLifecycle::Active { native } => {
                native.scale_factor = effective_scale;
                if let Some(atlas) = self.render.compositor.glyph_atlas.as_mut() {
                    atlas.set_scale_factor(effective_scale as f32);
                }
                self.render.compositor.dirty = true;
            }
            FrameLifecycle::Pending {
                scale_factor: sf, ..
            } => {
                *sf = effective_scale;
            }
        }
        let (width, height) = self.lifecycle.native_size();
        let scale = DeviceScale::new(effective_scale as f32)
            .expect("effective window scale is finite and positive");
        let surface_state = SurfaceState::from_device_size(width, height, scale)
            .expect("native surface dimensions have finite logical extents");
        self.render.set_surface_state(surface_state);
        if let FrameLifecycle::Active { native } = &self.lifecycle {
            self.render.set_surface_state(native.surface_state());
        }
    }

    /// Replay retained cosmetic state onto this frame's owner-held window.
    /// Never request a size: primary adoption must preserve native host geometry.
    pub(super) fn replay_pending_native_state(&self, pixels: PixelPolicy, window: &dyn Window) {
        if let FrameLifecycle::Pending { title, .. } = &self.lifecycle {
            window.set_title(title);
            if self.minimized { window.set_minimized(true); }
            apply_window_size_floor(pixels, window);
            if let Some(state) = self.fullscreen {
                fullscreen::apply(state, window);
            }
        }
    }

    pub(super) fn set_title(&mut self, title: String) {
        match &mut self.lifecycle {
            FrameLifecycle::Active { native } => native.window.set_title(&title),
            FrameLifecycle::Pending { title: pending, .. } => *pending = title,
        }
    }

    pub(super) fn set_mouse_hidden_for_typing(&mut self, hidden: bool) {
        if self.mouse_hidden_for_typing != hidden
            && !self.pointer_captured
            && let Some(window) = self.window()
        {
            window.set_cursor_visible(!hidden);
        }
        self.mouse_hidden_for_typing = hidden;
    }

    /// A capture took the pointer (CAPTURED), hiding it, or let it go:
    /// its grab dropped and the pointer shown, whatever typing did.
    pub(super) fn set_pointer_captured(&mut self, captured: bool) {
        self.pointer_captured = captured;
        self.mouse_hidden_for_typing = false;
        if let Some(window) = self.window() {
            if !captured && let Err(error) = window.set_cursor_grab(winit::window::CursorGrabMode::None) {
                tracing::warn!("releasing the pointer grab: {error}");
            }
            window.set_cursor_visible(!captured);
        }
    }

    pub(super) fn reset_ime_cursor_area(&mut self) {
        self.last_ime_cursor_area = None;
        if let Some(window) = self.window() {
            request_ime_cursor_area(
                window.as_ref(),
                PhysicalPosition::new(0.0, 0.0).into(),
                PhysicalSize::new(1.0, 1.0).into(),
            );
        }
    }

    pub(super) fn update_ime_cursor_area(&mut self, area: ImeCursorArea) {
        if let Some(window) = self.window() {
            if self.last_ime_cursor_area == Some(area) {
                return;
            }
            request_ime_cursor_area(
                window.as_ref(),
                PhysicalPosition::new(area.x as f64, area.y as f64).into(),
                PhysicalSize::new(area.width as f64, area.height as f64).into(),
            );
        }
        self.last_ime_cursor_area = Some(area);
    }

    /// The IME cursor area last asked for.
    #[cfg(any(test, target_os = "macos"))]
    pub(super) fn last_ime_cursor_area(&self) -> Option<ImeCursorArea> {
        self.last_ime_cursor_area
    }

    pub(super) fn clear_ime_preedit(&mut self) {
        self.render.clear_ime_preedit();
        self.reset_ime_cursor_area();
    }

    pub(super) fn remove_child_frame(&mut self, frame_id: u64) -> bool {
        let target_was_child = self
            .render
            .cursor
            .target_cloned()
            .is_some_and(|target| target.frame_id == frame_id);
        let changed = self.render.remove_child_frame(frame_id);
        if target_was_child {
            self.reset_ime_cursor_area();
        }
        changed
    }

    pub(super) fn show_child_frame(&mut self, frame_id: u64) -> bool {
        self.render.show_child_frame(frame_id)
    }

    pub fn native_size(&self) -> (u32, u32) {
        self.lifecycle.native_size()
    }

    pub fn scale_factor(&self) -> f64 {
        self.lifecycle.scale_factor()
    }

    pub(crate) fn ime_enabled(&self) -> bool {
        self.ime_enabled
    }

    pub(crate) fn set_ime_enabled(&mut self, enabled: bool) {
        self.ime_enabled = enabled;
    }

    pub fn request_redraw(&self) {
        self.lifecycle.request_redraw();
    }

    pub(super) fn has_presentable_dirty_content(&self) -> bool {
        self.lifecycle.is_active() && self.render.has_presentable_dirty_content()
    }

    pub fn window(&self) -> Option<&Arc<dyn Window>> {
        self.lifecycle.window()
    }
}

/// Key for frame-window lookup in the manager's `windows` HashMap.
///
/// Matches GNU Emacs convention: 0 is never a valid frame ID
/// (`frame_next_id = 1` in GNU Emacs `frame.c:343`).  The primary
/// frame starts under [`FrameKey::Pending`] and is re-keyed to
/// [`FrameKey::Adopted`] once `adopt_primary_frame_id` is called.
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq)]
pub(crate) enum FrameKey {
    /// Primary frame before Emacs assigns a real frame ID (bootstrap).
    Pending,
    /// Frame with a real Emacs-assigned frame ID.
    Adopted(u64),
}

impl FrameKey {
    pub(super) fn native_id(self) -> super::frame_sched::NativeWindowId {
        super::frame_sched::NativeWindowId(match self {
            Self::Pending => 0,
            Self::Adopted(id) => id,
        })
    }

    pub(super) fn from_primary(emacs_id: Option<u64>) -> Self {
        match emacs_id {
            Some(id) => Self::Adopted(id),
            None => Self::Pending,
        }
    }
}

/// Native roots, with one bootstrap window used to initialize the GPU.
/// A root keeps its own surface, scene and child frames throughout its life.
pub(crate) struct GuiFrameWindowManager {
    pub windows: HashMap<FrameKey, GuiFrameWindowState>,
    /// Winit WindowId → Emacs frame_id (reverse mapping for event dispatch)
    pub winit_to_emacs: HashMap<WindowId, u64>,
    /// Emacs frame_id adopted by the primary process window.
    pub primary_emacs_frame_id: Option<u64>,
    /// winit id of the primary process window.
    pub primary_winit_id: Option<WindowId>,
    /// One readiness request per root. A repeated request for the same
    /// root supersedes its predecessor.
    ready: HashMap<u64, u64>,
    /// Readiness answers to send, by request (`take_answers`).
    answers: Vec<(u64, Result<(), String>)>,
    /// The `fullscreen` state asked of a frame before it had a window.
    fullscreen_ahead: HashMap<u64, FrameFullscreen>,
}

impl GuiFrameWindowManager {
    pub fn new() -> Self {
        Self {
            windows: HashMap::new(),
            winit_to_emacs: HashMap::new(),
            primary_emacs_frame_id: None,
            primary_winit_id: None,
            ready: HashMap::new(),
            answers: Vec::new(),
            fullscreen_ahead: HashMap::new(),
        }
    }

    pub(super) fn cursor_target_for_frame(
        emacs_frame_id: u64,
        frame: &FrameGlyphBuffer,
    ) -> Option<CursorTarget> {
        frame
            .active_cursor()
            .map(|cursor| CursorTarget::new(cursor.window_id.get(), cursor.rect(), emacs_frame_id))
    }

    pub(crate) fn adopt_primary_frame_id(&mut self, emacs_frame_id: u64) {
        let old_key = FrameKey::from_primary(self.primary_emacs_frame_id);
        self.primary_emacs_frame_id = Some(emacs_frame_id);
        if let Some(window_state) = self.windows.remove(&old_key) {
            self.windows
                .insert(FrameKey::Adopted(emacs_frame_id), window_state);
        }
        if let Some(ws) = self.windows.get_mut(&FrameKey::Adopted(emacs_frame_id)) {
            ws.render.set_emacs_frame_id(emacs_frame_id);
        }
        self.sync_primary_mapping();
        self.settle_fullscreen(emacs_frame_id);
    }

    pub(crate) fn primary_frame_id(&self) -> Option<u64> {
        self.primary_emacs_frame_id
    }

    pub(crate) fn primary_event_frame_id(&self) -> u64 {
        self.primary_emacs_frame_id.unwrap_or(0)
    }

    pub(crate) fn is_primary_frame_id(&self, emacs_frame_id: u64) -> bool {
        emacs_frame_id == 0 || self.primary_emacs_frame_id == Some(emacs_frame_id)
    }

    fn primary_frame_key(&self) -> FrameKey {
        FrameKey::from_primary(self.primary_emacs_frame_id)
    }

    pub(super) fn primary_window(&self) -> Option<&GuiFrameWindowState> {
        self.windows.get(&self.primary_frame_key())
    }

    pub(super) fn primary_window_mut(&mut self) -> Option<&mut GuiFrameWindowState> {
        self.windows.get_mut(&self.primary_frame_key())
    }

    pub(super) fn set_primary_pending(&mut self, window_state: GuiFrameWindowState) {
        self.windows.insert(FrameKey::Pending, window_state);
        self.sync_primary_mapping();
    }

    pub(super) fn populate_native(&mut self, frame: u64, pixels: PixelPolicy, native: GuiFrameNativeWindowState) {
        let primary = self.is_primary_frame_id(frame);
        if let Some(window_state) = self.get_mut(frame) {
            window_state.replay_pending_native_state(pixels, native.window.as_ref());
            let winit_id = native.window.id();
            let surface_state = native.surface_state();
            window_state.render.cursor.set_focused(native.window.has_focus());
            window_state.lifecycle = FrameLifecycle::Active { native };
            window_state.render.set_surface_state(surface_state);
            if primary { self.primary_winit_id = Some(winit_id); }
            self.winit_to_emacs.insert(winit_id, frame);
        }
    }

    pub(super) fn take_primary_window(&mut self) -> Option<GuiFrameWindowState> {
        let key = self.primary_frame_key();
        if let Some(winit_id) = self.primary_winit_id.take() {
            self.winit_to_emacs.remove(&winit_id);
        }
        self.windows.remove(&key)
    }

    pub(crate) fn is_primary_winit(&self, winit_id: WindowId) -> bool {
        self.primary_winit_id == Some(winit_id)
    }

    pub(crate) fn clear_primary_mapping(&mut self) {
        if let Some(winit_id) = self.primary_winit_id.take() {
            self.winit_to_emacs.remove(&winit_id);
        }
        self.primary_emacs_frame_id = None;
    }

    fn sync_primary_mapping(&mut self) {
        if let (Some(winit_id), Some(emacs_frame_id)) =
            (self.primary_winit_id, self.primary_emacs_frame_id)
        {
            self.winit_to_emacs.insert(winit_id, emacs_frame_id);
        }
    }

    /// A native window and its surface must both exist before replying.
    pub(crate) fn await_ready(&mut self, frame: u64, request: u64) {
        match self.get(frame) {
            Some(window) if window.lifecycle.is_active() => self.answers.push((request, Ok(()))),
            Some(_) => {
                if let Some(superseded) = self.ready.insert(frame, request) {
                    self.answers.push((superseded, Err(format!("Native window for frame {frame}: a later request superseded this one"))));
                }
            }
            None => self.answers.push((request, Err(format!("Native window for frame {frame} was not realized")))),
        }
    }

    /// The readiness answers decided since the last call.
    pub(crate) fn take_answers(&mut self) -> Vec<(u64, Result<(), String>)> {
        std::mem::take(&mut self.answers)
    }

    pub(super) fn reject_ready(&mut self, frame: u64, error: &str) {
        if let Some(request) = self.ready.remove(&frame) {
            self.answers.push((request, Err(error.to_owned())));
        }
    }

    /// FRAME's window, WIDTH by HEIGHT and titled TITLE, becomes the
    /// primary, to be made natively when it can be.
    pub(super) fn prepare_primary(
        &mut self,
        frame: u64,
        width: u32,
        height: u32,
        title: String,
    ) {
        self.primary_emacs_frame_id = Some(frame);
        self.windows
            .insert(FrameKey::Adopted(frame), GuiFrameWindowState::pending(frame, width, height, title));
        self.sync_primary_mapping();
        self.settle_fullscreen(frame);
    }

    /// Answer the waiting request, now that the GPU is up and this pass made
    /// any window it could: ready if its window is active, failed if not.
    pub(super) fn settle_ready(&mut self) {
        for (frame, request) in std::mem::take(&mut self.ready) {
            let ready = self.get(frame).is_some_and(|window| window.lifecycle.is_active());
            let result = if ready {
                Ok(())
            } else {
                Err(format!(
                    "Native window/surface creation failed for frame {frame}"
                ))
            };
            self.answers.push((request, result));
        }
    }

    /// Drop all windows and their wgpu surfaces (for clean shutdown).
    pub(crate) fn destroy_all(&mut self) {
        for (_, request) in self.ready.drain() {
            self.answers.push((request, Err("Native windows destroyed".to_owned())));
        }
        self.winit_to_emacs.clear();
        self.primary_winit_id = None;
        self.primary_emacs_frame_id = None;
        self.windows.clear();
    }

    /// Look up the Emacs frame_id for a winit WindowId.
    pub(crate) fn emacs_frame_for_winit(&self, winit_id: WindowId) -> Option<u64> {
        self.winit_to_emacs.get(&winit_id).copied()
    }

    pub(crate) fn event_frame_for_winit(&self, winit_id: WindowId) -> Option<u64> {
        if self.is_primary_winit(winit_id) {
            Some(self.primary_event_frame_id())
        } else {
            self.emacs_frame_for_winit(winit_id)
        }
    }

    /// Get a window state by Emacs frame_id.
    pub fn get(&self, emacs_frame_id: u64) -> Option<&GuiFrameWindowState> {
        if self.is_primary_frame_id(emacs_frame_id) {
            self.primary_window()
        } else {
            self.windows.get(&FrameKey::Adopted(emacs_frame_id))
        }
    }

    /// Get a mutable window state by Emacs frame_id.
    pub fn get_mut(&mut self, emacs_frame_id: u64) -> Option<&mut GuiFrameWindowState> {
        if self.is_primary_frame_id(emacs_frame_id) {
            self.primary_window_mut()
        } else {
            self.windows.get_mut(&FrameKey::Adopted(emacs_frame_id))
        }
    }

    /// Get a window state by winit WindowId.
    pub(crate) fn get_by_winit(&self, winit_id: WindowId) -> Option<&GuiFrameWindowState> {
        if self.primary_winit_id == Some(winit_id) {
            return self.primary_window();
        }
        self.winit_to_emacs
            .get(&winit_id)
            .and_then(|id| self.windows.get(&FrameKey::Adopted(*id)))
    }

    /// Get a mutable window state by winit WindowId.
    pub(crate) fn get_by_winit_mut(&mut self, winit_id: WindowId) -> Option<&mut GuiFrameWindowState> {
        if self.primary_winit_id == Some(winit_id) {
            return self.primary_window_mut();
        }
        self.winit_to_emacs
            .get(&winit_id)
            .copied()
            .and_then(move |id| self.windows.get_mut(&FrameKey::Adopted(id)))
    }

    pub(super) fn for_each_top_level_window(&self, mut f: impl FnMut(&GuiFrameWindowState)) {
        for window_state in self.windows.values() {
            f(window_state);
        }
    }

    /// Complete image residency fence owned by accepted root and child
    /// presentations across every native window.
    pub(super) fn retained_images(&self) -> RetainedImageSet {
        let mut retained = RetainedImageSet::default();
        self.for_each_top_level_window(|window_state| {
            window_state.render.extend_retained_images(&mut retained);
        });
        retained
    }

    pub(super) fn for_each_top_level_window_mut(
        &mut self,
        mut f: impl FnMut(&mut GuiFrameWindowState),
    ) {
        for window_state in self.windows.values_mut() {
            f(window_state);
        }
    }

    /// Mark dirty and ask a frame of each top-level window whose last
    /// picture showed one of WRITTEN; the others are left alone.
    pub(super) fn redraw_windows_showing(&mut self, written: &HashSet<u32>) {
        self.for_each_top_level_window_mut(|window_state| {
            if window_state.render.compositor.shows_any(written) {
                window_state.render.compositor.dirty = true;
                window_state.request_redraw();
            }
        });
    }

    pub(super) fn mark_top_level_dirty(&mut self) {
        self.for_each_top_level_window_mut(|window_state| {
            window_state.render.compositor.dirty = true;
        });
    }

    /// A second root uses the existing device. Removing the bootstrap
    /// window later leaves that device and all surviving surfaces intact.
    pub(super) fn prepare_window(&mut self, id: u64, width: u32, height: u32, title: String) {
        if self.primary_window().is_none() {
            self.prepare_primary(id, width, height, title);
        } else if let Some(window) = self.get_mut(id) {
            window.set_title(title);
        } else {
            self.windows.insert(FrameKey::Adopted(id), GuiFrameWindowState::pending(id, width, height, title));
            self.settle_fullscreen(id);
        }
    }

    pub(super) fn retire(&mut self, id: u64) -> bool {
        if self.is_primary_frame_id(id) {
            let removed = self.take_primary_window().is_some();
            self.clear_primary_mapping();
            if let Some(next) = self.windows.values().min_by_key(|ws| (!ws.lifecycle.is_active(), ws.render.emacs_frame_id)) {
                self.primary_emacs_frame_id = Some(next.render.emacs_frame_id);
                self.primary_winit_id = next.window().map(|w| w.id());
            }
            return removed;
        }
        let Some(window) = self.windows.remove(&FrameKey::Adopted(id)) else { return false };
        if let Some(native) = window.window() { self.winit_to_emacs.remove(&native.id()); }
        true
    }

    /// Tick child frame counters. The removal path is `remove_child_frame`,
    /// called when a scene no longer shows a child (`make-frame-invisible`,
    /// `delete-frame`: the VM leaves it out of the scene's children).
    ///
    /// `prune_stale` is intentionally NOT called here: it would
    /// incorrectly remove visible-but-idle child frames (e.g. a
    /// static posframe tooltip) that haven't received a
    /// frame update in a while. The root-cause fix
    /// ensures explicit removal on every visibility change.
    pub(super) fn tick_top_level_child_frames(&mut self) {
        self.for_each_top_level_window_mut(|window_state| {
            window_state.render.compositor.child_frames.tick();
        });
    }

    /// Drop every GPU-resident object owned by per-window render state after
    /// the wgpu device was lost. CPU state — `current_frame`, child frames,
    /// overlays, cursors, floating-WebView rects — is kept: the
    /// next redraw re-renders the same scene on the rebuilt device.
    pub(super) fn clear_gpu_resident_state(&mut self) {
        self.for_each_top_level_window_mut(|window_state| {
            let render = &mut window_state.render;
            // Glyph atlas textures (recreated against the new device by
            // populate_glyph_atlas).
            render.compositor.glyph_atlas = None;
            // The rebuilt atlas reports the presentation drawn again.
            render.reported_presentation = 0;
            // Retained cursorless root picture: texture + view + bind group.
            render.compositor.root_picture = None;
            render.native_content_src = None;
            render.compositor.dirty = true;
        });
    }

    /// Destroy all old native associations before creating any replacements.
    /// Windows, input state and CPU frames remain owned by the same lifecycle.
    pub(super) fn retire_native_surfaces(&mut self) {
        self.for_each_top_level_window_mut(|window_state| {
            if let FrameLifecycle::Active { native } = &mut window_state.lifecycle {
                drop(native.surface.take());
                window_state
                    .render
                    .set_surface_state(SurfaceState::Suspended);
            }
        });
    }

    pub fn count(&self) -> usize {
        self.windows.len()
    }
}

#[cfg(test)]
mod tests;

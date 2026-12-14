//! Relative pointer capture for a surface (`romacs-surface-capture-pointer`):
//! the pointer is grabbed and hidden, its raw motion goes to the surface as
//! `relative` events, its buttons as the surface's. Wayland locks the
//! pointer in place (`zwp_pointer_constraints_v1`); X11, where winit has no
//! lock, confines it to the window and reads XI2's raw motion, the same
//! [`DeviceEvent::PointerMotion`] either way.
//!
//! The render thread lets go on its own, never waiting on the evaluator:
//! on the quit key, focus loss, occlusion and the window's destruction. A
//! capture already queued at such a break is refused at dispatch, even
//! if the window has regained focus by then.

use super::RenderApp;
use super::surface_pointer::ActiveCapture;
use romacs_display_protocol::TransportModifierBit;
use romacs_display_protocol::modifier_policy::EventKind;
use romacs_display_protocol::surface_pointer::{PointerCaptureState, PointerResetReason, SurfacePointerEvent, SurfacePointerKind};
use winit::error::RequestError;
use winit::event::{DeviceId, ElementState, KeyEvent, WindowEvent};
use winit::keyboard::{Key, KeyCode, PhysicalKey};
use winit::window::{CursorGrabMode, WindowId};

#[cfg(target_os = "linux")]
mod client_pointer;
mod confined;
pub(super) use confined::{ClientPointers, ConfinedMotion};

/// Take the pointer through SET: locked where the platform locks it, else
/// confined to the window when locking is not supported there (X11), its
/// motion then read raw. How it was taken, or why it was not.
pub(super) fn grab_pointer(set: impl Fn(CursorGrabMode) -> Result<(), RequestError>) -> Result<CursorGrabMode, &'static str> {
    match set(CursorGrabMode::Locked) {
        Ok(()) => Ok(CursorGrabMode::Locked),
        Err(RequestError::NotSupported(_)) => match set(CursorGrabMode::Confined) {
            Ok(()) => Ok(CursorGrabMode::Confined),
            Err(_) => Err("the pointer could not be confined"),
        },
        Err(_) => Err("the pointer could not be locked"),
    }
}

/// Whether EVENT may be the quit key going down: C-g's committed text, or
/// g in any case or on the physical G key with Control and no Meta. Wider
/// than the quit itself (`translate_control_text`), as a capture let go
/// by mistake costs nothing.
/// MODIFIERS is the transport mask (`transport_modifiers`): Alt is Meta
/// there and the logo key Super.
fn is_quit_key(event: &KeyEvent, modifiers: u32) -> bool {
    let g = matches!(event.logical_key.as_ref(), Key::Character(key) if key.eq_ignore_ascii_case("g"))
        || event.physical_key == PhysicalKey::Code(KeyCode::KeyG);
    let down = |bit: TransportModifierBit| modifiers & bit.mask() != 0;
    let chord = g && down(TransportModifierBit::Ctrl) && !(down(TransportModifierBit::Meta) || down(TransportModifierBit::Super));
    event.state == ElementState::Pressed && (chord || event.text.as_deref() == Some("\u{7}"))
}

/// Why EVENT ends a capture, if it does.
fn escape_reason(event: &WindowEvent, modifiers: u32) -> Option<PointerResetReason> {
    match event {
        WindowEvent::KeyboardInput { event, is_synthetic: false, .. } if is_quit_key(event, modifiers) => Some(PointerResetReason::Quit),
        WindowEvent::Focused(false) => Some(PointerResetReason::FocusLost),
        WindowEvent::Occluded(true) => Some(PointerResetReason::Occluded),
        WindowEvent::Destroyed => Some(PointerResetReason::Destroyed),
        _ => None,
    }
}

impl RenderApp {
    /// Capture the pointer for the surface in the focused window, as
    /// GENERATION; it is told whether that worked. Any capture held before,
    /// of this surface too, is released first: each generation hears its
    /// own end.
    pub(super) fn capture_pointer(&mut self, surface_id: u32, generation: u64) {
        self.release_pointer(PointerResetReason::Released);
        let focused = self.frame_windows.windows.values()
            .filter_map(super::frame_windows::GuiFrameWindowState::window)
            .find(|window| window.has_focus())
            .cloned();
        let Some(window) = focused else {
            return self.capture_failed(surface_id, generation, "the window is not focused");
        };
        let mode = match grab_pointer(|mode| window.set_cursor_grab(mode)) {
            Ok(mode) => mode,
            Err(reason) => return self.capture_failed(surface_id, generation, reason),
        };
        let window_id = window.id();
        if let Some(state) = self.frame_windows.get_by_winit_mut(window_id) {
            state.set_pointer_captured(true);
        }
        let events = self.surface_pointers.captured(ActiveCapture { window_id, surface_id, generation });
        self.send_surface_pointer(events);
        if mode == CursorGrabMode::Confined {
            self.confine_capture(u32::try_from(window_id.into_raw()).ok(), generation);
        }
    }

    /// Capture GENERATION confines X11 window WINDOW's pointer: which
    /// pointer it holds is asked for, never waited on.
    pub(super) fn confine_capture(&mut self, window: Option<u32>, generation: u64) {
        self.surface_pointers.confine(ConfinedMotion::asking(generation));
        if let Some(window) = window {
            self.surface_pointers.client_pointers.ask(window, generation);
        }
    }

    /// Before a captured click or wheel turn: the motion that came before
    /// it goes first, whether or not the X server named the grabbed
    /// pointer yet.
    pub(super) fn settle_captured_motion(&mut self) {
        self.take_client_pointer_answers();
        let waited = self.surface_pointers.settle_confined();
        self.send_relative(waited);
    }

    /// The motion that waited for the grabbed pointer, now that the X
    /// server named it.
    pub(super) fn take_client_pointer_answers(&mut self) {
        let waited = self.surface_pointers.answered_motion();
        self.send_relative(waited);
    }

    pub(super) fn capture_failed(&mut self, surface_id: u32, generation: u64, reason: &'static str) {
        let failed = SurfacePointerKind::Capture(PointerCaptureState::Failed(reason));
        self.send_surface_pointer([SurfacePointerEvent { surface_id, kind: failed, modifiers: 0, generation }]);
    }

    /// Let the capture go for REASON: the grab is dropped and the pointer
    /// shown before the evaluator hears of it, so a busy evaluator holds
    /// nothing. Without a capture, a surface holding a press hears the
    /// reset. Idempotent.
    pub(super) fn release_pointer(&mut self, reason: PointerResetReason) {
        let (capture, events) = self.surface_pointers.let_go(reason);
        if let Some(capture) = capture
            && let Some(state) = self.frame_windows.get_by_winit_mut(capture.window_id)
        {
            state.set_pointer_captured(false);
        }
        self.send_surface_pointer(events);
    }

    /// EVENT came to the window: motion waiting goes ahead of a key or a
    /// focus change, and the quit key, focus loss, occlusion or the
    /// window's end let a capture go at once, whatever the evaluator does.
    pub(super) fn pointer_window_event(&mut self, window_id: WindowId, event: &WindowEvent) {
        // A retired primary can still send Destroyed after its replacement
        // has requested a grab. During startup the GPU owns the native id.
        if let Some(reason) = escape_reason(event, self.modifiers)
            && (reason == PointerResetReason::Quit
                || self.frame_windows.is_primary_winit(window_id)
                || self.gpu_startup.as_ref().is_some_and(|pending| pending.window_id() == window_id))
        {
            let refusal = match reason {
                PointerResetReason::Quit => "a quit came before the capture was taken",
                PointerResetReason::FocusLost => "the window lost focus before the capture was taken",
                _ => "the window disappeared before the capture was taken",
            };
            self.comms.cmd_rx.refuse_captures(&mut self.startup_commands, refusal);
            self.release_pointer(reason);
        }
        // Nothing waits when the release reset a capture or press.
        if matches!(event, WindowEvent::KeyboardInput { .. } | WindowEvent::Focused(false) | WindowEvent::Ime(winit::event::Ime::Commit(_))) {
            self.flush_surface_pointer_now();
        }
    }

    /// Pointing DEVICE moved DELTA, raw: while captured, relative motion
    /// for the captured surface; nothing otherwise.
    pub(super) fn pointer_device_motion(&mut self, device: Option<DeviceId>, delta: (f64, f64)) {
        if self.surface_pointers.capture.is_none() {
            return;
        }
        self.take_client_pointer_answers();
        let taken = self.surface_pointers.raw_motion(device, delta);
        self.send_relative(taken);
    }

    /// The capture's relative motion DELTA, if any.
    fn send_relative(&mut self, delta: Option<(f64, f64)>) {
        let Some((dx, dy)) = delta else { return };
        let events = self.surface_pointers.for_capture(SurfacePointerKind::Relative { dx, dy }, self.modifiers_for(EventKind::Mouse));
        self.send_surface_pointer(events);
    }

    /// Whether the window's pointer is captured: its own motion and clicks
    /// are not Lisp's mouse events then.
    pub(super) fn pointer_captured_in(&self, window_id: WindowId) -> bool {
        self.surface_pointers.capture.is_some_and(|capture| capture.window_id == window_id)
    }
}

#[cfg(test)]
#[path = "pointer_capture/tests.rs"]
pub(super) mod tests;

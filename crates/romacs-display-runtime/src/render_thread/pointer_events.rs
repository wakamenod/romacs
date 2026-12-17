//! Pointer, wheel, and hover handling for winit window events.

use romacs_display_protocol::px;
use super::RenderApp;
use romacs_display_protocol::modifier_policy::EventKind;
use super::frame_windows::GuiFrameWindowState;
use super::surface_pointer::LispHit;
use surface_hit::PointerAt;
pub(super) use surface_hit::{SurfaceHitAt, SurfaceRole};
use romacs_display_protocol::surface_pointer::SurfacePointerKind;
use crate::thread_comm::{
    InputEvent, PointerAction, PointerPosition, PointerTarget, PositionedPointerInput,
};
use romacs_renderer_wgpu::model::store::ModelDrag;

use winit::dpi::PhysicalPosition;
use winit::event::{DeviceId, ElementState, MouseButton, MouseScrollDelta, TouchPhase};
use winit::window::WindowId;

/// The pixels of a touchpad's scroll that count as one wheel line or notch.
const WHEEL_PIXELS_PER_LINE: f64 = 50.0;

/// Zoom notches, possibly fractional, in one wheel event over a model:
/// line deltas count as notches; pixel deltas (touchpads) count one notch
/// per [`WHEEL_PIXELS_PER_LINE`] device pixels.
fn model_wheel_notches(delta: MouseScrollDelta) -> Option<f64> {
    let notches = match delta {
        MouseScrollDelta::LineDelta(_, y) | MouseScrollDelta::ContinuousLineDelta(_, y) => {
            f64::from(y)
        }
        MouseScrollDelta::PixelDelta(p) => p.y / WHEEL_PIXELS_PER_LINE,
        _ => return None,
    };
    notches.is_finite().then_some(notches)
}

/// The most notches one wheel event may zoom.
const MODEL_WHEEL_MAX_NOTCHES: f64 = 10.0;

/// Wheel input over models, turned into whole zoom notches. Fractions
/// (touchpads, high-resolution wheels) carry over to the next event of the
/// same gesture, so a stream of small deltas zooms as much as one big one.
#[derive(Debug, Default)]
pub(super) struct ModelWheel {
    remainder: Option<WheelRemainder>,
}

/// The part of a notch one device has scrolled over one model and not yet
/// zoomed, and when.
#[derive(Debug)]
struct WheelRemainder {
    device: Option<DeviceId>,
    id: u32,
    notches: f64,
    at: std::time::Instant,
}

impl ModelWheel {
    /// The whole notches `delta` from `device` over model `id` amounts to,
    /// with what this device last left over this model. That remainder is
    /// dropped when the gesture changes hands (another device or model,
    /// or the wheel leaving the model: [`Self::reset`]), when a new
    /// gesture starts or the old one ends, and after a quiet period as
    /// long as the one that settles a wheel burst.
    pub(super) fn notches(
        &mut self,
        device: Option<DeviceId>,
        id: u32,
        delta: MouseScrollDelta,
        phase: TouchPhase,
        now: std::time::Instant,
    ) -> i32 {
        let previous = self.remainder.take();
        let Some(step) = model_wheel_notches(delta) else {
            return 0;
        };
        let carried = previous
            .filter(|r| {
                r.device == device
                    && r.id == id
                    && phase != TouchPhase::Started
                    && now.saturating_duration_since(r.at)
                        < romacs_renderer_wgpu::model::store::WHEEL_QUIET
            })
            .map_or(0.0, |r| r.notches);
        let total = (carried + step).clamp(-MODEL_WHEEL_MAX_NOTCHES, MODEL_WHEEL_MAX_NOTCHES);
        // Whole notches toward zero; the fraction waits for the next event.
        #[expect(clippy::cast_possible_truncation, reason = "wheel input is capped at ±10 and carries the fraction forward")]
        let whole = total as i32;
        let left = total - f64::from(whole);
        if left != 0.0 && !matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.remainder = Some(WheelRemainder {
                device,
                id,
                notches: left,
                at: now,
            });
        }
        whole
    }

    /// The wheel left the models: nothing carries into a later gesture.
    pub(super) fn reset(&mut self) {
        self.remainder = None;
    }

    /// The model a remainder is waiting over, if any.
    pub(super) fn pending_model(&self) -> Option<u32> {
        self.remainder.as_ref().map(|r| r.id)
    }

    /// The pointer moved and is now over model `over` (or none): a
    /// remainder left over another model belongs to a gesture that has
    /// moved on, even if the pointer comes back within the quiet period.
    pub(super) fn pointer_over(&mut self, over: Option<u32>) {
        if self.pending_model().is_some_and(|id| Some(id) != over) {
            self.reset();
        }
    }
}

impl RenderApp {
    /// Wheel input from `device` over interactive model `id` zooms it
    /// (design §5.1) and never scrolls the buffer.
    pub(super) fn wheel_over_model(
        &mut self,
        device: Option<DeviceId>,
        id: u32,
        delta: MouseScrollDelta,
        phase: TouchPhase,
        now: std::time::Instant,
    ) {
        let notches = self.model_wheel.notches(device, id, delta, phase, now);
        // Even input completing no notch reaches the store: it keeps an
        // active burst from settling while the gesture goes on.
        self.models.wheel(id, notches, now);
        self.flush_model_events();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PointerOwner {
    Child {
        frame_id: u64,
        x: f32,
        y: f32,
    },
    Root {
        frame_id: u64,
        x: f32,
        y: f32,
    },
    /// Live surface area not covered by the immutable root presentation.
    Expose {
        frame_id: u64,
        x: f32,
        y: f32,
    },
}

mod surface_hit;

#[cfg(test)]
#[path = "pointer_events/tests/shader_surface_test.rs"]
mod shader_surface_tests;


impl PointerOwner {
    pub(super) fn target(self) -> Option<(f32, f32, u64)> {
        match self {
            Self::Expose { .. } => None,
            Self::Child { frame_id, x, y } | Self::Root { frame_id, x, y } => {
                Some((x, y, frame_id))
            }
        }
    }

    /// Raw evaluator input still names the live frame in expose area, while
    /// presentation-qualified hit testing must not.
    pub(super) fn raw_target(self) -> (f32, f32, u64) {
        match self {
            Self::Child { frame_id, x, y }
            | Self::Root { frame_id, x, y }
            | Self::Expose { frame_id, x, y } => (x, y, frame_id),
        }
    }

}

impl RenderApp {
    fn positioned_pointer_input_event(
        render: &super::frame_windows::GuiFrameRenderState,
        owner: PointerOwner,
        position: PointerPosition,
        action: PointerAction,
    ) -> InputEvent {
        let target = Self::positioned_pointer_target(render, owner, position);
        InputEvent::PositionedPointer(PositionedPointerInput {
            position,
            target,
            action,
        })
    }

    fn positioned_pointer_target(
        render: &super::frame_windows::GuiFrameRenderState,
        owner: PointerOwner,
        position: PointerPosition,
    ) -> PointerTarget {
        owner
            .target()
            .and_then(|_| render.presentation_for_target(position.target_frame_id))
            .map_or(PointerTarget::Unpresented, |presentation| {
                PointerTarget::Presented { presentation: presentation.get() }
            })
    }

    pub(super) fn pointer_owner(
        window_state: &GuiFrameWindowState,
        x: f32,
        y: f32,
    ) -> PointerOwner {
        let Some((frame_x, frame_y)) = window_state.render.root_frame_point_from_surface(x, y)
        else {
            return PointerOwner::Expose {
                frame_id: window_state.render.emacs_frame_id,
                x,
                y,
            };
        };
        if let Some((frame_id, local_x, local_y)) = window_state
            .render
            .compositor
            .child_frames
            .hit_test(frame_x, frame_y)
        {
            PointerOwner::Child {
                frame_id,
                x: local_x,
                y: local_y,
            }
        } else {
            PointerOwner::Root {
                frame_id: window_state.render.emacs_frame_id,
                x: frame_x,
                y: frame_y,
            }
        }
    }
    /// Where the primary window's pointer at `(x, y)` lands, as every
    /// pointer event resolves it (`pointer_at`).
    #[cfg(test)]
    pub(super) fn pointer_target_at(&self, x: f32, y: f32) -> (f32, f32, u64) {
        let window = self.frame_windows.primary_window().expect("a primary window");
        Self::pointer_owner(window, x, y).raw_target()
    }

    /// Left button over a model glyph (design §5.1): an unmodified press
    /// on a ready, unfrozen model starts an orbit capture, a Shift press a
    /// pan capture; the release ends it,
    /// picking when there was no orbit. Both still reach Lisp afterwards.
    fn route_model_button(&mut self, window_id: WindowId, state: ElementState, hit: Option<SurfaceHitAt>) {
        if self.models.is_empty() {
            return;
        }
        let Some(window_state) = self.frame_windows.get_by_winit(window_id) else {
            return;
        };
        let key = window_state.render.emacs_frame_id;
        let (x, y) = window_state.render.mouse_pos;
        let hit = hit
            .filter(|hit| hit.role == SurfaceRole::Model)
            .map(|hit| romacs_renderer_wgpu::model::GlyphHit { id: hit.id, u: hit.u, v: hit.v });
        match state {
            ElementState::Pressed => {
                if let Some(drag) = ModelDrag::for_modifiers(self.modifiers)
                    && let Some(hit) = hit
                {
                    self.models.press_as(key, hit, (f64::from(x), f64::from(y)), drag);
                }
            }
            ElementState::Released => match self.renderer.as_mut() {
                Some(renderer) => self.models.release(
                    key,
                    hit,
                    romacs_display_protocol::frame_time::observe_platform_now().into_instant(),
                    renderer,
                ),
                None => self.models.cancel_capture(),
            },
        }
        self.flush_model_events();
    }

    /// iMouse click state (docs/display-engine/SHADER_SURFACES.md): a press
    /// over a surface routes its place into that surface's iMouse.zw; any
    /// release ends the pressed surface's click. Render-thread internal,
    /// like hover; a no-op for a surface that is no shader.
    fn route_shader_button(&mut self, pressed: bool, hit: Option<SurfaceHitAt>) {
        let Some(renderer) = self.renderer.as_mut() else { return };
        if !pressed {
            renderer.surface_mouse_release();
        } else if let Some(hit) = hit {
            renderer.surface_mouse_press(hit.id, hit.u, hit.v);
        }
    }

    /// The pointer moved over HIT: a document selection drag follows it, a
    /// model's wheel fraction ends when it leaves that model, and a
    /// shader's iMouse hover takes its place. Whether a redraw is due.
    fn route_surface_motion(
        hit: Option<SurfaceHitAt>,
        document_press: Option<u32>,
        documents: &mut romacs_renderer_wgpu::document::DocumentStore,
        model_wheel: &mut ModelWheel,
        renderer: Option<&mut romacs_renderer_wgpu::WgpuRenderer>,
    ) -> bool {
        // A press on a document view drags a selection over it.
        let dirty = document_press
            .zip(hit)
            .is_some_and(|(id, hit)| hit.id == id && documents.motion(id, (hit.u, hit.v)));
        model_wheel.pointer_over(hit.map(|hit| hit.id));
        // iMouse hover state: resolved here rather than while drawing,
        // because which surface the pointer is over is a question about the
        // composition (`resolve_surface_hit`). Outside every surface nothing
        // is written, so iMouse persists at the last hover position.
        if let Some(renderer) = renderer
            && renderer.has_shader_surfaces()
            && let Some(hit) = hit
        {
            renderer.surface_mouse_hover(hit.id, hit.u, hit.v);
        }
        dirty
    }

    /// Whether a pointer motion asks which surface it is over: the surface
    /// search reads every glyph in the frame, so only while something
    /// follows the pointer over surfaces.
    fn motion_wants_hit(&self) -> bool {
        self.document_press.is_some()
            || self.model_wheel.pending_model().is_some()
            || self.surface_pointers.subscribed
            || self.renderer.as_ref().is_some_and(romacs_renderer_wgpu::WgpuRenderer::has_shader_surfaces)
    }

    /// Whether a button or wheel asks which surface it is over.
    fn button_wants_hit(&self) -> bool {
        !self.models.is_empty() || !self.documents.is_empty() || self.motion_wants_hit()
    }

    /// HIT when it is a surface Lisp gets the pointer of: Lisp subscribed,
    /// and the surface belongs to no native store.
    fn lisp_hit(&self, hit: Option<SurfaceHitAt>) -> Option<LispHit> {
        hit.filter(|hit| self.surface_pointers.subscribed && hit.role == SurfaceRole::Lisp)
            .map(|hit| (hit.id, hit.u, hit.v))
    }

    /// ACTION at AT, the window's pointer, as Lisp's mouse event.
    fn send_positioned(&mut self, window_id: WindowId, at: &PointerAt, action: PointerAction) {
        if let Some(event) = self.positioned(window_id, at, action) {
            self.comms.send_input(event);
        }
    }

    /// ACTION at AT, the window's pointer, as the event Lisp's mouse reads.
    fn positioned(&self, window_id: WindowId, at: &PointerAt, action: PointerAction) -> Option<InputEvent> {
        let window_state = self.frame_windows.get_by_winit(window_id)?;
        let (x, y, target_frame_id) = at.place;
        let position = PointerPosition { x, y, target_frame_id };
        Some(Self::positioned_pointer_input_event(&window_state.render, at.owner, position, action))
    }

    pub(super) fn handle_mouse_input(
        &mut self,
        window_id: WindowId,
        state: ElementState,
        button: MouseButton,
    ) {
        let (pressed, number) = (state == ElementState::Pressed, mouse_button_number(button));
        if self.pointer_captured_in(window_id) {
            return self.captured_button(window_id, number, pressed);
        }
        let at = self.pointer_at(window_id, self.button_wants_hit());
        let hit = at.as_ref().and_then(|at| at.hit);
        if button == MouseButton::Left {
            self.route_model_button(window_id, state, hit);
            self.route_document_button(state, hit);
        }
        self.route_shader_button(pressed, hit);
        let Some(at) = at else { return };
        if number <= 5 {
            let events = self.surface_pointers.button(self.lisp_hit(hit), number, pressed, self.modifiers_for(EventKind::Mouse));
            self.send_surface_pointer(events);
        }
        self.surface_pointers.lisp_button(number, pressed);
        let action = PointerAction::Button { button: u32::from(number), pressed, modifiers: self.modifiers_for(EventKind::Mouse) };
        self.send_positioned(window_id, &at, action);
    }

    /// A captured pointer's BUTTON went down or up (PRESSED): the
    /// surface's, buttons 1 to 5 as uncaptured, not Lisp's clicks; but the
    /// release of a press Lisp's mouse got before the capture goes to Lisp
    /// too, where the pointer was held, so no drag or press stays open.
    fn captured_button(&mut self, window_id: WindowId, number: u8, pressed: bool) {
        self.settle_captured_motion();
        if number <= 5 {
            let kind = SurfacePointerKind::Button { button: number, pressed, u: None, v: None };
            let events = self.surface_pointers.for_capture(kind, self.modifiers_for(EventKind::Mouse));
            self.send_surface_pointer(events);
        }
        if !pressed {
            self.end_press_before_capture(window_id, number);
        }
        // Behind the surface's own release, never waiting on a full queue.
        if !pressed
            && self.surface_pointers.lisp_release_while_captured(number)
            && let Some(at) = self.pointer_at(window_id, false)
        {
            let action = PointerAction::Button { button: u32::from(number), pressed, modifiers: self.modifiers_for(EventKind::Mouse) };
            let event = self.positioned(window_id, &at, action).map(|event| self.comms.prepared_input(event));
            self.send_in_order(event);
        }
    }

    /// BUTTON came up while captured: what its press made before the
    /// capture began ends, as an uncaptured release ends it: a model's
    /// drag, a document's selection, a shader's click.
    fn end_press_before_capture(&mut self, window_id: WindowId, number: u8) {
        if number == 1 {
            self.route_model_button(window_id, ElementState::Released, None);
            self.route_document_button(ElementState::Released, None);
        }
        self.route_shader_button(false, None);
    }

    pub(super) fn handle_cursor_moved(
        &mut self,
        window_id: WindowId,
        position: PhysicalPosition<f64>,
    ) {
        // A captured pointer's motion comes raw (`pointer_device_motion`).
        if self.pointer_captured_in(window_id) {
            return;
        }
        let pointer_frame = self.frame_windows.event_frame_for_winit(window_id);
        let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) else { return };
        let scale = window_state.scale_factor();
        let (lx, ly) = (px::narrow(position.x / scale), px::narrow(position.y / scale));
        window_state.render.set_mouse_pos((lx, ly));
        window_state.set_mouse_hidden_for_typing(false);
        let frame_id = window_state.render.emacs_frame_id;
        if let Some(frame) = pointer_frame {
            self.comms.tell(crate::thread_comm::Fact::PointerOver { frame, at: Some((px::position(lx), px::position(ly))) });
        }
        let Some(at) = self.pointer_at(window_id, self.motion_wants_hit()) else { return };
        // A model orbit owns the motion of its capture: it is not
        // forwarded to Lisp, so no drag tracking can start (design §5.1).
        let model_owned = self.models.motion(frame_id, (f64::from(lx), f64::from(ly)));
        let renderer = self.renderer.as_mut();
        if Self::route_surface_motion(at.hit, self.document_press, &mut self.documents, &mut self.model_wheel, renderer)
            && let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id)
        {
            window_state.render.mark_dirty();
        }
        let events = self.surface_pointers.hover(self.lisp_hit(at.hit), self.modifiers_for(EventKind::Mouse));
        self.send_surface_pointer(events);
        if !model_owned {
            self.send_positioned(window_id, &at, PointerAction::Move { modifiers: self.modifiers_for(EventKind::Mouse) });
        }
        self.flush_model_events();
    }

    pub(super) fn handle_cursor_left(&mut self, window_id: WindowId) {
        if let Some(frame) = self.frame_windows.event_frame_for_winit(window_id) {
            self.comms.tell(crate::thread_comm::Fact::PointerOver { frame, at: None });
        }
        // The pointer left the window: a wheel fraction left over a model
        // does not wait for its return, and a surface it was over is left.
        self.model_wheel.reset();
        let events = self.surface_pointers.hover(None, self.modifiers_for(EventKind::Mouse));
        self.send_surface_pointer(events);
        if let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) {
            window_state.render.clear_pointer_hover();
            window_state.render.scroll_input.reset();
        }
    }

    fn wheel_over_surface(
        &mut self,
        surface_id: u32,
        device: Option<DeviceId>,
        delta: MouseScrollDelta,
        phase: TouchPhase,
        scale: f64,
    ) -> bool {
        if self.documents.contains(surface_id) {
            self.documents
                .wheel(surface_id, super::documents::wheel_pixels(delta, scale));
            self.request_documents_redraw();
            return true;
        }
        if self.models.is_interactive(surface_id) {
            self.wheel_over_model(
                device,
                surface_id,
                delta,
                phase,
                romacs_display_protocol::frame_time::observe_platform_now().into_instant(),
            );
            return true;
        }
        false
    }

    pub(super) fn handle_mouse_wheel(
        &mut self,
        window_id: WindowId,
        device: Option<DeviceId>,
        delta: MouseScrollDelta,
        phase: TouchPhase,
    ) {
        let Some(scale) = self.frame_windows.get_by_winit(window_id).map(GuiFrameWindowState::scale_factor) else { return };
        // A captured pointer's wheel is the surface's, its place the centre.
        if self.pointer_captured_in(window_id) {
            let Some((dx, dy)) = wheel_amount(delta, scale) else { return };
            self.settle_captured_motion();
            let kind = SurfacePointerKind::Wheel { dx, dy, u: 0.5, v: 0.5 };
            let events = self.surface_pointers.for_capture(kind, self.modifiers_for(EventKind::Mouse));
            return self.send_surface_pointer(events);
        }
        let Some(at) = self.pointer_at(window_id, self.button_wants_hit()) else { return };
        // Wheel over a document view or interactive model belongs to it.
        if self.modifiers == 0
            && let Some(hit) = at.hit
            && self.wheel_over_surface(hit.id, device, delta, phase, scale)
        {
            return;
        }
        // Not over an interactive model (or modified): any fraction
        // left over a model belongs to a gesture that has moved on.
        self.model_wheel.reset();
        if let Some(hit) = self.lisp_hit(at.hit)
            && let Some((dx, dy)) = wheel_amount(delta, scale)
        {
            let events = self.surface_pointers.wheel(hit, (dx, dy), self.modifiers_for(EventKind::Mouse));
            return self.send_surface_pointer(events);
        }
        self.scroll_to_lisp(window_id, &at, (device, delta, phase), scale);
    }

    /// A wheel's DELTA at AT, as Lisp's scroll event.
    fn scroll_to_lisp(
        &mut self,
        window_id: WindowId,
        at: &PointerAt,
        (device, delta, phase): (Option<DeviceId>, MouseScrollDelta, TouchPhase),
        scale: f64,
    ) {
        let modifiers = self.modifiers_for(EventKind::Mouse);
        let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) else { return };
        let (x, y, target_fid) = at.place;
        let position = PointerPosition { x, y, target_frame_id: target_fid };
        let target = Self::positioned_pointer_target(&window_state.render, at.owner, position);
        let frame = window_state.render.frame_for_target(target_fid);
        let scroll_target = super::scroll_input::ScrollTarget {
            frame: target_fid,
            height: frame.map_or(1.0, |frame| frame.height),
            scale,
            modifiers,
            device,
        };
        if let Some(delta) = window_state.render.scroll_input.convert(delta, scroll_target, phase) {
            let action = PointerAction::Scroll { delta, modifiers };
            self.comms.send_input(InputEvent::PositionedPointer(PositionedPointerInput { position, target, action }));
        }
    }
}

/// BUTTON's number as Lisp names it: 1 left, 2 middle, 3 right, 4 back,
/// 5 forward, then 6 on.
fn mouse_button_number(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 3,
        MouseButton::Back => 4,
        MouseButton::Forward => 5,
        other => (other as u8).saturating_add(1),
    }
}

/// A wheel's DELTA for a surface, in lines: a touchpad's pixels, at
/// SCALE device pixels per logical one, count one line per
/// [`WHEEL_PIXELS_PER_LINE`] logical pixels, so a surface reads lines from
/// mice and touchpads alike.
#[expect(clippy::cast_possible_truncation, reason = "a wheel's lines are few")]
pub(in crate::render_thread) fn wheel_amount(delta: MouseScrollDelta, scale: f64) -> Option<(f32, f32)> {
    let lines = match delta {
        MouseScrollDelta::LineDelta(x, y) | MouseScrollDelta::ContinuousLineDelta(x, y) => (f64::from(x), f64::from(y)),
        MouseScrollDelta::PixelDelta(p) => {
            let per_line = scale.max(0.1) * WHEEL_PIXELS_PER_LINE;
            (p.x / per_line, p.y / per_line)
        }
        _ => return None,
    };
    (lines.0.is_finite() && lines.1.is_finite()).then_some((lines.0 as f32, lines.1 as f32))
}

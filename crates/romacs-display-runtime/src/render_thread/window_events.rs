use super::RenderApp;
use super::frame_sched::{FramePlan, FrameTick, NativeWindowId, PacingAction, SubmissionResult, frame_interval};
use super::frame_stats;
use super::state::SceneDraw;
use crate::thread_comm::InputEvent;
use crate::host_types::FrontendKey;
#[cfg(any(target_os = "linux", test))]
use romacs_display_protocol::TransportModifierBit;
use winit::event::{ElementState, Ime, KeyEvent, WindowEvent};
use romacs_display_protocol::frame_time::EventTime;
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::PhysicalKey;
use winit::window::WindowId;

impl RenderApp {
    pub(super) fn send_window_close(&self, frame: u64) {
        let terminal = !self.frame_windows.windows.values().any(|window| {
            window.render.emacs_frame_id != frame
                && window.window().is_some_and(|native| native.is_visible() != Some(false))
        });
        self.comms.send_window_close(frame, terminal);
    }

    pub(super) fn send_native_key(
        &mut self,
        window: WindowId,
        key: PhysicalKey,
        event: InputEvent,
        ingress: Option<romacs_display_protocol::frame_time::EventTime>,
    ) {
        let pressed = matches!(&event, InputEvent::Key { pressed: true, .. });
        let read = self.comms.prepared_key_input(event, ingress).and_then(|(event, receipt)| {
            self.send_after_pointer(event);
            receipt
        });
        if pressed {
            self.key_repeats.queued(window, key, read);
            // The key may start a long command: look at the evaluator later.
            if self.comms.input_interrupt.is_some() {
                self.busy_toast.arm(romacs_display_protocol::frame_time::observe_platform_now());
            }
        }
    }

    /// A key press the platform delivers now: its repeat timing told, and
    /// the instant returned, the key's ingress (`InputDelivery::ingress`).
    fn key_press(&mut self, window: WindowId, key: PhysicalKey, repeat: bool) -> romacs_display_protocol::frame_time::EventTime {
        let at = romacs_display_protocol::frame_time::observe_platform_now();
        if let Some(after) = self.key_repeats.pressed(window, key, repeat, at) {
            self.comms.tell(crate::thread_comm::Fact::KeyRepeatTiming(crate::input_bridge::RepeatTiming::Repeat(after)));
        }
        at
    }

    fn emacs_frame_for_window_event(&self, window_id: WindowId) -> u64 {
        self.frame_windows
            .event_frame_for_winit(window_id)
            .unwrap_or(0)
    }

    /// `WindowEvent::Occluded` for native frame `emacs_frame_id`.
    ///
    /// Occlusion is scheduling input: an occluded window presents nothing;
    /// exposure issues exactly one recovery frame. winit sends it on X11,
    /// macOS, iOS and the web; on Wayland it is never sent (a hidden or
    /// minimized Wayland window just stops receiving frame callbacks), so
    /// there the models learn of hiding only from Lisp's visibility
    /// requests, which leave until the next presentation
    /// ([`Self::note_models_visibility`]). A window the compositor alone
    /// hides there (another workspace, fully covered) is unobservable: it
    /// stays in the showing sets as long as its frames are accepted, and a
    /// successfully submitted Wayland frame is no proof that the compositor
    /// displayed it (SOL-REVIEW-3 NIT 2).
    ///
    /// An occluded window shows no model: it leaves the showing sets and
    /// its capture ends at once (both reported before any later input),
    /// and it rejoins only by presenting after exposure (design §6.2).
    pub(super) fn handle_window_occluded(&mut self, emacs_frame_id: u64, occluded: bool) {
        if let Some(window) = self.frame_windows.get_mut(emacs_frame_id) {
            window.render.compositor.occlude_animations(occluded);
        }
        if occluded {
            self.note_models_window_hidden(emacs_frame_id);
        } else {
            self.note_models_window_shown(emacs_frame_id);
        }
        let id = NativeWindowId(emacs_frame_id);
        let action = self.frame_coordinator.set_occluded(id, occluded);
        if action == PacingAction::RequestRedraw
            && let Some(window_state) = self.frame_windows.get(emacs_frame_id)
        {
            window_state.request_redraw();
        }
    }

    /// `WindowEvent::Focused` for native frame `emacs_frame_id`, as far as
    /// the models are concerned.
    pub(super) fn handle_window_focus_models(&mut self, emacs_frame_id: u64, focused: bool) {
        if focused {
            // A focused window is shown, whether or not the window
            // system reported its exposure (Wayland reports none).
            self.note_models_window_shown(emacs_frame_id);
        } else {
            // A model orbit held in this window ends with its focus
            // (design §4.6); one held in another window does not.
            self.models.cancel_capture_in(emacs_frame_id);
            // Wheel input after focus returns starts a new gesture.
            self.model_wheel.reset();
            self.flush_model_events();
        }
    }

    /// A tick without scheduled work can still be a platform invalidation
    /// (expose, resize, first map) or a direct request from GPU recovery.
    fn redraw_plan(&mut self, id: NativeWindowId, frame_time: EventTime) -> FramePlan {
        let window = self.frame_windows.get(id.0);
        let estimated_interval = window.map_or(std::time::Duration::from_millis(16), |window| {
            frame_interval(Self::window_max_rate(window))
        });
        let tick = FrameTick { frame_time, estimated_interval };
        let plan = self.frame_coordinator.begin_frame(id, tick);
        if plan.should_present() || !self.frame_coordinator.is_eligible(id) {
            return plan;
        }
        let dirty = window.is_some_and(super::frame_windows::GuiFrameWindowState::has_presentable_dirty_content);
        self.frame_coordinator.platform_redraw_plan(id, tick, dirty)
    }

    /// Draw on a platform redraw or as soon as a fresh scene arrives.
    pub(super) fn draw_window(&mut self, window_id: WindowId) {
        self.complete_pending_scale_change(window_id);
        frame_stats::count(&frame_stats::REDRAW_EVENTS);
        let Some(frame) = self.frame_windows.event_frame_for_winit(window_id) else { return };
        let id = NativeWindowId(frame);
        let plan = self.redraw_plan(id, romacs_display_protocol::frame_time::observe_platform_now());
        frame_stats::count_plan(&plan);
        if !plan.should_present() {
            return;
        }
        if plan.reasons.is_empty() {
            frame_stats::count(&frame_stats::UNATTRIBUTED_SUBMISSION_ATTEMPTS);
            debug_assert!(false, "every presented frame must name a demand reason (invariant 12)");
        }
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.set_frame_sample(plan.tick.sample());
        }
        if let Some(window) = self.frame_windows.get_mut(frame) {
            window.render.set_dirty(false);
        }
        let result = self.render_frame_window_hinted(frame, &plan);
        let finished = romacs_display_protocol::frame_time::observe_platform_now();
        self.finish_redraw(id, &plan, result, finished);
    }

    fn finish_redraw(
        &mut self,
        id: NativeWindowId,
        plan: &FramePlan,
        result: SubmissionResult,
        finished: EventTime,
    ) {
        frame_stats::count_drawn(plan, result);
        if let Some(window) = self.frame_windows.get_mut(id.0)
            && window.scene != SceneDraw::Drawn
        {
            // A failed draw is the coordinator's to retry, at its pace.
            window.scene = if result == SubmissionResult::Submitted {
                self.frame_coordinator.scene_drawn(id, finished, plan.tick.estimated_interval);
                SceneDraw::Drawn
            } else {
                SceneDraw::Waiting
            };
        }
        let action = self.frame_coordinator.finish_frame(id, plan, result, finished);
        if action == PacingAction::RequestRedraw
            && let Some(window) = self.frame_windows.get(id.0)
        {
            window.request_redraw();
        }
    }

    /// Window `window_id`'s native focus became FOCUSED: the evaluator hears
    /// it behind the capture's and the key edges' resets a loss makes.
    pub(super) fn handle_native_focus(&mut self, window_id: WindowId, focused: bool) {
        let emacs_fid = self.emacs_frame_for_window_event(window_id);
        self.handle_window_focus_models(emacs_fid, focused);
        if let Some(window) = self.frame_windows.get_by_winit_mut(window_id) {
            window.render.compositor.focus_animations(focused);
            if window.render.cursor.set_focused(focused) {
                window.render.mark_dirty();
            }
        }
        if focused { self.want_monitors(); }
        if !focused { self.forget_held_keys(); }
        if !focused && let Some(window) = self.frame_windows.get_by_winit_mut(window_id) {
            window.render.cancel_pointer_interaction();
        }
        // GNU whole-frame active/inactive alpha follows native focus,
        // including a loss with no evaluator content change.
        self.frame_opacity.focus(emacs_fid, focused);
        self.refresh_frame_opacity();
        let event = self.comms.prepared_input(InputEvent::WindowFocus { focused, emacs_frame_id: emacs_fid });
        self.send_after_pointer(event);
    }

    pub(super) fn handle_window_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if !self.admit_window_event(window_id, &event) { return; }
        match event {
            WindowEvent::CloseRequested => {
                tracing::info!("Window close requested");
                // Saving, confirmation dialogs and delete-frame hooks still need this window.
                self.send_window_close(self.emacs_frame_for_window_event(window_id));
            }
            WindowEvent::Destroyed => self.window_destroyed(event_loop, window_id),
            WindowEvent::SurfaceResized(size) => {
                tracing::info!("WindowEvent::SurfaceResized: {}x{}", size.width, size.height);
                self.apply_native_surface_resize(window_id, size);
            }
            WindowEvent::Focused(focused) => self.handle_native_focus(window_id, focused),
            WindowEvent::Occluded(occluded) => {
                tracing::info!("WindowEvent::Occluded: {occluded}");
                if let Some(id) = self.frame_windows.event_frame_for_winit(window_id) {
                    self.handle_window_occluded(id, occluded);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => self.keyboard_input(window_id, &event),
            WindowEvent::PointerButton { state, button, position, primary: true, .. } => {
                self.handle_cursor_moved(window_id, position);
                if let Some(button) = button.mouse_button() {
                    self.handle_mouse_input(window_id, state, button);
                }
            }
            // A pointer that enters and stays sends no motion.
            WindowEvent::PointerMoved { position, .. } | WindowEvent::PointerEntered { position, .. } => {
                self.handle_cursor_moved(window_id, position);
            }
            WindowEvent::PointerLeft { .. } => self.handle_cursor_left(window_id),
            WindowEvent::MouseWheel { device_id, delta, phase } => {
                self.handle_mouse_wheel(window_id, device_id, delta, phase);
            }
            WindowEvent::RedrawRequested => self.draw_window(window_id),
            WindowEvent::ModifiersChanged(mods) => self.modifiers_changed(mods),
            WindowEvent::Ime(event) => self.ime_event(window_id, event),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => self.scale_changed(window_id, scale_factor),
            _ => {}
        }
    }

    fn admit_window_event(&mut self, window_id: WindowId, event: &WindowEvent) -> bool {
        // On X11 and Windows, winit replays keys already held when a window
        // gains focus. That is state synchronization, not another editor or
        // menu command (GNU xterm.c handles focus separately from KeyPress).
        // Keep synthetic releases flowing to consumers such as webviews so
        // they can clear held-key state on focus loss. ModifiersChanged also
        // remains independent of this text/command admission boundary.
        if matches!(
            event,
            WindowEvent::KeyboardInput {
                is_synthetic: true,
                event: KeyEvent {
                    state: ElementState::Pressed,
                    ..
                },
                ..
            }
        ) {
            return false;
        }
        // Retirement precedes IME interception: a
        // release/focus loss cannot leave repeat authority behind there.
        match event {
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Released => {
                if let Some(held) = self.key_repeats.release(window_id, event.physical_key, romacs_display_protocol::frame_time::observe_platform_now()) {
                    self.comms.tell(crate::thread_comm::Fact::KeyRepeatTiming(crate::input_bridge::RepeatTiming::Held(held)));
                }
            }
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => self.want_monitors(),
            WindowEvent::Focused(false) | WindowEvent::Destroyed => {
                self.key_repeats.retire_window(window_id);
            }
            _ => {}
        }
        // Ignore late events from destroyed native popups or frame windows.
        if self.frame_windows.get_by_winit(window_id).is_none() {
            return false;
        }
        if self.lifecycle_flags.is_shutting_down() {
            tracing::debug!(
                "Dropping window event after shutdown requested: {:?}",
                event
            );
            return false;
        }
        true
    }

    fn window_destroyed(&mut self, event_loop: &dyn ActiveEventLoop, window_id: WindowId) {
        let is_primary = self.frame_windows.is_primary_winit(window_id);
        let emacs_fid = self.emacs_frame_for_window_event(window_id);
        tracing::info!(
            "Window destroyed: winit={:?} emacs_frame_id=0x{:x} primary={}",
            window_id,
            emacs_fid,
            is_primary
        );
        // A window already retired (DestroyWindow) is no frame's
        // any more: its late Destroyed closes nothing.
        if self.comms.keep_alive_without_frames || self.frame_windows.count() > 1 {
            self.retire_window(emacs_fid);
            if emacs_fid != 0 {
                self.send_window_close(emacs_fid);
            }
        } else if is_primary {
            self.lifecycle_flags.request_shutdown(
                super::state::RenderShutdownReason::NativeWindowDestroyed,
            );
            self.handle_exiting();
            event_loop.exit();
        }
    }

    fn scale_changed(&mut self, window_id: WindowId, scale_factor: f64) {
        let effective_scale = self.comms.pixel_policy.effective_scale(scale_factor);
        if let Some(ws) = self.frame_windows.get_by_winit_mut(window_id) {
            tracing::info!(
                "Scale factor changed for frame 0x{:x}: previous_effective={} raw={} effective={}",
                ws.render.emacs_frame_id,
                ws.scale_factor(),
                scale_factor,
                effective_scale
            );
            ws.pending_scale_factor = Some(effective_scale);
        }
    }

    /// MODS are held now: the modifiers each key and click carries from
    /// here on.
    fn modifiers_changed(&mut self, mods: winit::event::Modifiers) {
        let old_modifiers = self.modifiers;
        let state = mods.state();
        self.note_held_modifiers(mods);
        tracing::debug!(
            "ModifiersChanged: old=0x{:x} new=0x{:x} shift={} ctrl={} alt={} super={}",
            old_modifiers,
            self.modifiers,
            state.shift_key(),
            state.control_key(),
            state.alt_key(),
            state.meta_key()
        );
    }

    fn keyboard_input(&mut self, window: WindowId, event: &KeyEvent) {
        let pressed = event.state == ElementState::Pressed;
        let physical = event.physical_key;
        self.send_key_edge(physical, pressed, event.repeat);
        if self.key_is_the_systems(&event.logical_key) { return; }
        if pressed && !self.key_repeats.admit(window, physical, event.repeat) { return; }
        let ingress = pressed.then(|| self.key_press(window, physical, event.repeat));
        let logical = &event.logical_key;
        if pressed {
            tracing::debug!(
                "KeyboardInput: logical_key={logical:?} physical_key={physical:?} text={:?} mods={} ime={}",
                event.text, self.modifiers, self.frame_windows.primary_window().is_some_and(|ws| ws.render.has_ime_preedit())
            );
        }
        if self.frame_windows.get_by_winit(window).is_some_and(|ws| ws.render.has_ime_preedit()) {
            tracing::debug!("IME preedit active, suppressing KeyboardInput: {logical:?}");
            return;
        }
        if pressed && Self::should_use_committed_text(logical)
            && let Some(text) = &event.text
            && self.send_committed_text(window, event, text.as_str(), ingress)
        {
            return;
        }
        // The layout key has Shift applied, with no command modifier folded in.
        // This is the identity GNU reads for a command chord.
        if let Some(key) = Self::translate_key_input(logical) {
            let modifiers = self.modifiers_for(super::input::key_kind(key));
            tracing::debug!(
                "KeyboardInput translated path: logical_key={logical:?} physical_key={physical:?} key={key:?} mods=0x{modifiers:x} pressed={pressed}"
            );
            if pressed && let Some(ws) = self.frame_windows.get_by_winit_mut(window) {
                ws.set_mouse_hidden_for_typing(true);
            }
            let emacs_frame_id = self.emacs_frame_for_window_event(window);
            self.send_native_key(window, physical, InputEvent::Key { key, modifiers, pressed, emacs_frame_id }, ingress);
        } else if pressed {
            tracing::debug!(
                "KeyboardInput dropped after translation: logical_key={logical:?} physical_key={physical:?} text={:?} mods=0x{:x}",
                event.text, self.modifiers
            );
        }
    }

    /// One platform event can deliver several characters. Only the first
    /// key carries the time the platform delivered them.
    fn send_committed_text(
        &mut self,
        window: WindowId,
        event: &KeyEvent,
        text: &str,
        mut ingress: Option<EventTime>,
    ) -> bool {
        let modifiers = self.modifiers;
        let mut send = |key, modifiers| {
            let emacs_frame_id = self.emacs_frame_for_window_event(window);
            let input = InputEvent::Key { key, modifiers, pressed: true, emacs_frame_id };
            self.send_native_key(window, event.physical_key, input, ingress.take());
        };
        if let Some(key) = Self::translate_control_text(text, &event.logical_key) {
            let modifiers = super::input::control_text_modifiers(modifiers, cfg!(not(target_os = "macos")));
            tracing::debug!("KeyboardInput control text path: text={text:?} key={key:?} mods=0x{modifiers:x}");
            send(key, modifiers);
        } else if let Some(keys) = Self::translate_committed_text(text, modifiers) {
            tracing::debug!("KeyboardInput committed text path: text={text:?} keys={keys:?} mods=0x{modifiers:x}");
            for key in keys {
                tracing::debug!("Queueing text key event: key={key:?} mods=0x{modifiers:x}");
                send(key, modifiers);
            }
        } else {
            return false;
        }
        true
    }

    fn ime_event(&mut self, window: WindowId, event: Ime) {
        let Some(ws) = self.frame_windows.get_by_winit_mut(window) else { return };
        match event {
            // Surrounding-text support is not advertised by our IME policy.
            Ime::DeleteSurrounding { .. } => return,
            Ime::Disabled => {
                ws.set_ime_enabled(false);
                ws.clear_ime_preedit();
                tracing::info!("IME disabled");
                return;
            }
            Ime::Commit(text) => {
                tracing::debug!("IME Commit: '{text}'");
                ws.render.clear_ime_preedit();
                for ch in text.chars().filter(|ch| *ch != '\0') {
                    let event = self.comms.prepared_input(InputEvent::Key {
                        key: FrontendKey::Character(ch),
                        modifiers: 0,
                        pressed: true,
                        emacs_frame_id: self.emacs_frame_for_window_event(window),
                    });
                    self.send_after_pointer(event);
                }
                return;
            }
            Ime::Enabled => {
                ws.set_ime_enabled(true);
                ws.reset_ime_cursor_area();
                tracing::info!("IME enabled");
            }
            Ime::Preedit(text, cursor_range) => {
                tracing::debug!("IME Preedit: '{text}' cursor: {cursor_range:?}");
                ws.render.set_ime_preedit(text, cursor_range);
            }
        }
        if let Some(target) = ws.render.cursor.target_cloned() {
            Self::update_frame_window_ime_cursor_area_if_needed(ws, &target);
        }
    }
}

/// The transport mask for winit's modifier state: Alt is Emacs Meta and the
/// logo key (winit's `META`) is Super, either side alike. A Mac keyboard's
/// keys cook by the modifier policy instead (`modifier_sides`).
#[cfg(any(target_os = "linux", test))]
pub(super) fn transport_modifiers(state: winit::keyboard::ModifiersState) -> u32 {
    [
        (state.shift_key(), TransportModifierBit::Shift),
        (state.control_key(), TransportModifierBit::Ctrl),
        (state.alt_key(), TransportModifierBit::Meta),
        (state.meta_key(), TransportModifierBit::Super),
    ]
    .into_iter()
    .filter(|(down, _)| *down)
    .fold(0, |mask, (_, bit)| mask | bit.mask())
}

#[cfg(test)]
mod tests {
    use super::{NativeWindowId, SceneDraw, SubmissionResult, transport_modifiers};
    use crate::render_thread::frame_sched::{
        Cadence, DemandReason, FrameDemand, Invalidation, LoopWake, SceneArrival,
    };
    use romacs_display_protocol::TransportModifierBit::{Ctrl, Meta, Shift, Super};
    use winit::keyboard::ModifiersState;

    #[test]
    fn a_platform_tick_repaints_unless_occluded_or_already_served() {
        let mut app = crate::render_thread::tests::make_test_app();
        let id = NativeWindowId(0);
        let now = romacs_display_protocol::frame_time::observe_platform_now();
        app.frame_coordinator.tick_served_ahead(id);
        assert!(!app.redraw_plan(id, now).should_present());
        assert!(app.redraw_plan(id, now).reasons.contains(DemandReason::PlatformRedraw));
        app.frame_coordinator.set_occluded(id, true);
        assert!(!app.redraw_plan(id, now).should_present());
    }

    #[test]
    fn a_timed_out_scene_waits_for_the_coordinators_retry() {
        let mut app = crate::render_thread::tests::make_test_app();
        let id = NativeWindowId(0);
        let now = romacs_display_protocol::frame_time::observe_platform_now();
        app.frame_windows.get_mut(0).unwrap().scene = SceneDraw::Arrived { input: false };
        let demand = FrameDemand {
            invalidation: Invalidation::Repaint,
            cadence: Cadence::NextPresentation,
            reason: DemandReason::Redisplay,
        };
        app.frame_coordinator.submit_demand(id, demand, now);
        let plan = app.redraw_plan(id, now);
        assert!(plan.reasons.contains(DemandReason::Redisplay));
        app.finish_redraw(id, &plan, SubmissionResult::Timeout, now);
        assert_eq!(app.frame_windows.get(0).unwrap().scene, SceneDraw::Waiting);
        let service = app.frame_coordinator.service_deadlines(now);
        assert!(service.redraw.is_empty());
        let LoopWake::At(retry) = service.wake else { panic!("no retry armed") };
        let at = retry.event_time();
        assert_eq!(app.frame_coordinator.service_deadlines(at).redraw, [id]);
        let plan = app.redraw_plan(id, at);
        assert_eq!(plan.reasons.iter().collect::<Vec<_>>(), [DemandReason::Expose]);
        app.finish_redraw(id, &plan, SubmissionResult::Submitted, at);
        assert_eq!(app.frame_windows.get(0).unwrap().scene, SceneDraw::Drawn);
        let scene = SceneArrival { input: false, replaces_queued: false };
        assert!(!app.frame_coordinator.scene_slot_open(id, at, scene));
        assert!(app.frame_coordinator.scene_slot_open(id, at.plus(plan.tick.estimated_interval), scene));
    }

    #[test]
    fn winit_modifiers_map_to_the_transport_bits() {
        assert_eq!(transport_modifiers(ModifiersState::empty()), 0);
        assert_eq!(transport_modifiers(ModifiersState::SHIFT), Shift.mask());
        assert_eq!(transport_modifiers(ModifiersState::CONTROL), Ctrl.mask());
        assert_eq!(transport_modifiers(ModifiersState::ALT), Meta.mask(), "Alt is Emacs Meta");
        assert_eq!(transport_modifiers(ModifiersState::META), Super.mask(), "the logo key is Super");
        let all = ModifiersState::SHIFT | ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::META;
        assert_eq!(transport_modifiers(all), Shift.mask() | Ctrl.mask() | Meta.mask() | Super.mask());
    }
}

use super::RenderApp;
use crate::thread_comm::InputEvent;
use crate::host_types::FrontendKey;
#[cfg(any(target_os = "linux", test))]
use romacs_display_protocol::TransportModifierBit;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::PhysicalKey;
use winit::window::WindowId;

impl RenderApp {
    /// MODS are held now: the modifiers each key and click carries from
    /// here on.
    fn handle_modifiers_changed(&mut self, mods: winit::event::Modifiers) {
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
        let id = super::frame_sched::NativeWindowId(emacs_frame_id);
        let action = self.frame_coordinator.set_occluded(id, occluded);
        if action == super::frame_sched::PacingAction::RequestRedraw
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

    /// PLAN, a tick of window EMACS_FID that nothing we scheduled explains,
    /// replaced by what it draws; whether it draws. This is the one place
    /// that knows why the tick came: from the window system (expose, resize,
    /// first map) or from a recovery path that requests a redraw on the
    /// window directly. Both need the surface repainted, so the frame is
    /// granted under a reason of its own rather than rendered unattributed,
    /// unless a scene drawn ahead of this tick already did its work.
    fn grant_unexplained_tick(&mut self, emacs_fid: u64, plan: &mut super::frame_sched::FramePlan) -> bool {
        let dirty = self
            .frame_windows
            .get(emacs_fid)
            .is_some_and(|window_state| window_state.has_presentable_dirty_content());
        let id = super::frame_sched::NativeWindowId(emacs_fid);
        *plan = self.frame_coordinator.platform_redraw_plan(id, plan.tick, dirty);
        if !plan.should_present {
            super::frame_stats::count_plan(plan);
        }
        plan.should_present
    }

    /// Draw WINDOW_ID's next frame: what the platform's redraw asks for, and
    /// what a scene that just arrived does without waiting for it
    /// (`draw_fresh_scene').
    pub(super) fn draw_window(&mut self, window_id: WindowId) {
        self.complete_pending_scale_change(window_id);
        super::frame_stats::count(&super::frame_stats::REDRAW_EVENTS);
        if let Some(emacs_fid) = self.frame_windows.event_frame_for_winit(window_id) {
            use super::frame_sched::{FrameTick, NativeWindowId, PacingAction};
            let sched_id = NativeWindowId(emacs_fid);
            let now = romacs_display_protocol::frame_time::observe_platform_now();
            let estimated_interval = self
                .frame_windows
                .get(emacs_fid)
                .map(|window_state| {
                    std::time::Duration::from_secs_f64(
                        1.0 / f64::from(Self::window_max_rate(window_state).get()),
                    )
                })
                .unwrap_or(std::time::Duration::from_millis(16));
            let tick = FrameTick { frame_time: now, estimated_interval };
            let mut plan = self.frame_coordinator.begin_frame(sched_id, tick);
            // Occluded/hidden windows present nothing. begin_frame
            // already returns no work while ineligible; skipping the
            // render here makes that concrete and avoids servicing an
            // OS-delivered RedrawRequested for a surface the
            // compositor is not showing.
            if !self.frame_coordinator.is_eligible(sched_id) {
                super::frame_stats::count_plan(&plan);
                return;
            }
            if !plan.should_present && !self.grant_unexplained_tick(emacs_fid, &mut plan) {
                return;
            }
            super::frame_stats::count_plan(&plan);
            if plan.reasons.is_empty() {
                super::frame_stats::count(
                    &super::frame_stats::UNATTRIBUTED_SUBMISSION_ATTEMPTS,
                );
                debug_assert!(
                    false,
                    "every presented frame must name a demand reason (invariant 12)"
                );
            }
            if let Some(renderer) = self.renderer.as_mut() {
                renderer.set_frame_sample(plan.tick.sample());
            }
            if let Some(window_state) = self.frame_windows.get_mut(emacs_fid) {
                window_state.render.set_dirty(false);
            }
            let result = self.render_frame_window_hinted(emacs_fid, &plan);
            let finished = romacs_display_protocol::frame_time::observe_platform_now();
            super::frame_stats::count_drawn(&plan, result);
            if let Some(window) = self.frame_windows.get_mut(emacs_fid)
                && window.scene != super::state::SceneDraw::Drawn
            {
                // A failed draw is the coordinator's to retry, at its pace.
                window.scene = if result == super::frame_sched::SubmissionResult::Submitted {
                    self.frame_coordinator.scene_drawn(sched_id, finished, estimated_interval);
                    super::state::SceneDraw::Drawn
                } else {
                    super::state::SceneDraw::Waiting
                };
            }
            let action = self.frame_coordinator.finish_frame(sched_id, &plan, result, finished);
            if action == PacingAction::RequestRedraw
                && let Some(window_state) = self.frame_windows.get(emacs_fid)
            {
                window_state.request_redraw();
            }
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
        // On X11 and Windows, winit replays keys already held when a window
        // gains focus. That is state synchronization, not another editor or
        // menu command (GNU xterm.c handles focus separately from KeyPress).
        // Keep synthetic releases flowing to consumers such as webviews so
        // they can clear held-key state on focus loss. ModifiersChanged also
        // remains independent of this text/command admission boundary.
        if matches!(
            &event,
            WindowEvent::KeyboardInput {
                is_synthetic: true,
                event: KeyEvent {
                    state: ElementState::Pressed,
                    ..
                },
                ..
            }
        ) {
            return;
        }
        // Retirement precedes IME interception: a
        // release/focus loss cannot leave repeat authority behind there.
        match &event {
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
            return;
        }
        if self.lifecycle_flags.is_shutting_down() {
            tracing::debug!(
                "Dropping window event after shutdown requested: {:?}",
                event
            );
            return;
        }

        match event {
            WindowEvent::CloseRequested => {
                tracing::info!("Window close requested");
                let emacs_fid = self.emacs_frame_for_window_event(window_id);
                // Like GNU's DELETE_WINDOW_EVENT, this asks Lisp to decide.
                // Saving, confirmation dialogs, and delete-frame hooks still
                // need this window and the live render command receiver.
                self.send_window_close(emacs_fid);
            }

            WindowEvent::Destroyed => {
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

            WindowEvent::SurfaceResized(size) => {
                tracing::info!(
                    "WindowEvent::SurfaceResized: {}x{}",
                    size.width,
                    size.height
                );

                self.apply_native_surface_resize(window_id, size);
            }

            WindowEvent::Focused(focused) => self.handle_native_focus(window_id, focused),

            WindowEvent::Occluded(occluded) => {
                tracing::info!("WindowEvent::Occluded: {occluded}");
                if let Some(sched_id) = self.frame_windows.event_frame_for_winit(window_id) {
                    self.handle_window_occluded(sched_id, occluded);
                }
            }

            WindowEvent::KeyboardInput { event, .. } => {
                let KeyEvent {
                    logical_key,
                    state,
                    text,
                    physical_key,
                    repeat,
                    ..
                } = event;
                self.send_key_edge(physical_key, state == ElementState::Pressed, repeat);
                if self.key_is_the_systems(&logical_key) {
                    return;
                }
                if state == ElementState::Pressed
                    && !self.key_repeats.admit(window_id, physical_key, repeat)
                {
                    return;
                }
                let ingress = (state == ElementState::Pressed).then(|| self.key_press(window_id, physical_key, repeat));
                if state == ElementState::Pressed {
                    tracing::debug!(
                        "KeyboardInput: logical_key={:?} physical_key={:?} text={:?} mods={} ime={}",
                        logical_key,
                        physical_key,
                        text,
                        self.modifiers,
                        self.frame_windows
                            .primary_window()
                            .is_some_and(|ws| ws.render.has_ime_preedit())
                    );
                }
                let is_primary = self.frame_windows.is_primary_winit(window_id);
                let ime_preedit_active = self.frame_windows.get_by_winit(window_id).map_or_else(
                    || {
                        is_primary
                            && self
                                .frame_windows
                                .primary_window()
                                .is_some_and(|ws| ws.render.has_ime_preedit())
                    },
                    |ws| ws.render.has_ime_preedit(),
                );
                if ime_preedit_active {
                    tracing::debug!(
                        "IME preedit active, suppressing KeyboardInput: {:?}",
                        logical_key
                    );
                } else {
                    let mut handled_via_text = false;
                    if state == ElementState::Pressed
                        && Self::should_use_committed_text(&logical_key)
                        && let Some(ref txt) = text
                    {
                        let s = txt.as_str();
                        let ordinary_modifiers = self.modifiers;
                        if let Some(control_key) = Self::translate_control_text(s, &logical_key) {
                            let modifiers = super::input::control_text_modifiers(
                                ordinary_modifiers,
                                cfg!(not(target_os = "macos")),
                            );
                            tracing::debug!(
                                "KeyboardInput control text path: text={:?} key={:?} mods=0x{:x}",
                                s,
                                control_key,
                                modifiers
                            );
                            self.send_native_key(
                                window_id,
                                physical_key,
                                InputEvent::Key {
                                    key: control_key,
                                    modifiers,
                                    pressed: true,
                                    emacs_frame_id: self.emacs_frame_for_window_event(window_id),
                                },
                                ingress,
                            );
                            handled_via_text = true;
                        } else if let Some(keys) =
                            Self::translate_committed_text(s, ordinary_modifiers)
                        {
                            tracing::debug!(
                                "KeyboardInput committed text path: text={:?} keys={:?} mods=0x{:x}",
                                s,
                                keys,
                                ordinary_modifiers
                            );
                            // One platform event: its ingress goes with the first key.
                            let mut ingress = ingress;
                            for key in keys {
                                tracing::debug!(
                                    "Queueing text key event: key={:?} mods=0x{:x}",
                                    key,
                                    ordinary_modifiers
                                );
                                self.send_native_key(
                                    window_id,
                                    physical_key,
                                    InputEvent::Key {
                                        key,
                                        modifiers: ordinary_modifiers,
                                        pressed: true,
                                        emacs_frame_id: self
                                            .emacs_frame_for_window_event(window_id),
                                    },
                                    ingress.take(),
                                );
                            }
                            handled_via_text = true;
                        }
                    }
                    if !handled_via_text {
                        // `logical_key` is the layout's key with Shift applied
                        // and no command modifier folded in, which is what GNU
                        // reads for a command chord, so no per-event
                        // substitution is needed here.
                        let key = Self::translate_key_input(&logical_key);
                        if let Some(key) = key {
                            let key_modifiers = self.modifiers_for(super::input::key_kind(key));
                            tracing::debug!(
                                "KeyboardInput translated path: logical_key={:?} physical_key={:?} key={:?} mods=0x{:x} pressed={}",
                                logical_key,
                                physical_key,
                                key,
                                key_modifiers,
                                state == ElementState::Pressed
                            );
                            if state == ElementState::Pressed
                                && let Some(window_state) =
                                    self.frame_windows.get_by_winit_mut(window_id)
                            {
                                window_state.set_mouse_hidden_for_typing(true);
                            }
                            self.send_native_key(
                                window_id,
                                physical_key,
                                InputEvent::Key {
                                    key,
                                    modifiers: key_modifiers,
                                    pressed: state == ElementState::Pressed,
                                    emacs_frame_id: self.emacs_frame_for_window_event(window_id),
                                },
                                ingress,
                            );
                        } else if state == ElementState::Pressed {
                            tracing::debug!(
                                "KeyboardInput dropped after translation: logical_key={:?} physical_key={:?} text={:?} mods=0x{:x}",
                                logical_key,
                                physical_key,
                                text,
                                self.modifiers
                            );
                        }
                    }
                }
            }

            WindowEvent::PointerButton {
                state,
                button,
                position,
                primary,
                ..
            } => {
                if primary {
                    self.handle_cursor_moved(window_id, position);
                    if let Some(button) = button.mouse_button() {
                        self.handle_mouse_input(window_id, state, button);
                    }
                }
            }

            // A pointer that enters and stays sends no motion.
            WindowEvent::PointerMoved { position, .. } | WindowEvent::PointerEntered { position, .. } => {
                self.handle_cursor_moved(window_id, position);
            }

            WindowEvent::PointerLeft { .. } => {
                self.handle_cursor_left(window_id);
            }

            WindowEvent::MouseWheel {
                device_id,
                delta,
                phase,
            } => {
                self.handle_mouse_wheel(window_id, device_id, delta, phase);
            }

            WindowEvent::RedrawRequested => self.draw_window(window_id),

            WindowEvent::ModifiersChanged(mods) => self.handle_modifiers_changed(mods),

            WindowEvent::Ime(ime_event) => match ime_event {
                // Surrounding-text support is not advertised by our IME policy.
                winit::event::Ime::DeleteSurrounding { .. } => {}
                winit::event::Ime::Enabled => {
                    if let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) {
                        window_state.set_ime_enabled(true);
                        window_state.reset_ime_cursor_area();
                        if let Some(target) = window_state.render.cursor.target_cloned() {
                            Self::update_frame_window_ime_cursor_area_if_needed(
                                window_state,
                                &target,
                            );
                        }
                    } else if self.frame_windows.is_primary_winit(window_id) {
                        if let Some(window_state) = self.frame_windows.primary_window_mut() {
                            window_state.set_ime_enabled(true)
                        };
                        if let Some(window_state) = self.frame_windows.primary_window_mut() {
                            window_state.reset_ime_cursor_area()
                        };
                        if let Some(target) = self
                            .frame_windows
                            .primary_window()
                            .and_then(|ws| ws.render.cursor.target_cloned())
                        {
                            self.update_ime_cursor_area_if_needed(&target);
                        }
                    }
                    tracing::info!("IME enabled");
                }
                winit::event::Ime::Disabled => {
                    if let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) {
                        window_state.set_ime_enabled(false);
                        window_state.clear_ime_preedit();
                    } else if self.frame_windows.is_primary_winit(window_id) {
                        if let Some(window_state) = self.frame_windows.primary_window_mut() {
                            window_state.set_ime_enabled(false)
                        };
                        if let Some(ws) = self.frame_windows.primary_window_mut() {
                            ws.render.clear_ime_preedit()
                        };
                        if let Some(window_state) = self.frame_windows.primary_window_mut() {
                            window_state.reset_ime_cursor_area()
                        };
                    }
                    tracing::info!("IME disabled");
                }
                winit::event::Ime::Commit(text) => {
                    tracing::debug!("IME Commit: '{}'", text);
                    if let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) {
                        window_state.render.clear_ime_preedit();
                    } else if self.frame_windows.is_primary_winit(window_id)
                        && let Some(ws) = self.frame_windows.primary_window_mut()
                    {
                        ws.render.clear_ime_preedit()
                    };
                    for ch in text.chars() {
                        if ch != '\0' {
                            let event = self.comms.prepared_input(InputEvent::Key {
                                key: FrontendKey::Character(ch),
                                modifiers: 0,
                                pressed: true,
                                emacs_frame_id: self.emacs_frame_for_window_event(window_id),
                            });
                            self.send_after_pointer(event);
                        }
                    }
                }
                winit::event::Ime::Preedit(text, cursor_range) => {
                    tracing::debug!("IME Preedit: '{}' cursor: {:?}", text, cursor_range);
                    if let Some(window_state) = self.frame_windows.get_by_winit_mut(window_id) {
                        window_state
                            .render
                            .set_ime_preedit(text.clone(), cursor_range);
                        if let Some(target) = window_state.render.cursor.target_cloned() {
                            Self::update_frame_window_ime_cursor_area_if_needed(
                                window_state,
                                &target,
                            );
                        }
                    } else if self.frame_windows.is_primary_winit(window_id) {
                        if let Some(ws) = self.frame_windows.primary_window_mut() {
                            ws.render.set_ime_preedit(text.clone(), cursor_range)
                        };
                        if let Some(target) = self
                            .frame_windows
                            .primary_window()
                            .and_then(|ws| ws.render.cursor.target_cloned())
                        {
                            self.update_ime_cursor_area_if_needed(&target);
                        }
                    }
                }
            },

            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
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

            _ => {}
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
    use super::transport_modifiers;
    use romacs_display_protocol::TransportModifierBit::{Ctrl, Meta, Shift, Super};
    use winit::keyboard::ModifiersState;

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

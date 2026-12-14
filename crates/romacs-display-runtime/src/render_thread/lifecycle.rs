use super::RenderApp;
use super::frame_windows::{FrameLifecycle, NativeTextInputPolicy};
use super::state::{
    RenderGpuContext,
};
use romacs_display_protocol::frame_time::EventTime;
use std::sync::Arc;
use winit::event_loop::{ActiveEventLoop, ControlFlow};

/// How the primary window is made: TITLE, SIZE in editor pixels as PIXELS
/// counts them, MAXIMIZED or not, transparent, with the platform's identity.
pub(super) fn primary_window_attributes(
    pixels: super::PixelPolicy,
    event_loop: &dyn ActiveEventLoop,
    title: &str,
    (width, height): (u32, u32),
    maximized: bool,
) -> winit::window::WindowAttributes {
    let attrs = winit::window::WindowAttributes::default()
        .with_title(title)
        .with_surface_size(pixels.window_size(width, height))
        .with_maximized(maximized)
        .with_transparent(true);
    crate::window_identity::apply_platform_window_identity(attrs, event_loop)
}

impl RenderApp {
    /// WINDOW, just made, takes the GUI frame's text input policy, and on
    /// macOS the keyboard's modifier policy.
    #[cfg_attr(not(target_os = "macos"), expect(clippy::unused_self, reason = "the keyboard's modifier policy is macOS's alone"))]
    fn apply_window_input_policies(&mut self, window: &dyn winit::window::Window) {
        NativeTextInputPolicy::for_gui_frame().apply_to_window(window);
        #[cfg(target_os = "macos")]
        self.apply_option_key_policy(window);
    }

    /// Log the primary window's state the first time surfaces may be made.
    fn note_first_resume(&mut self) {
        if self.lifecycle_flags.resumed_seen {
            return;
        }
        let primary = self.frame_windows.primary_window();
        let (width, height) = primary.map_or((0, 0), |ws| ws.native_size());
        tracing::info!(
            "Render thread resumed: primary_window_exists={} size={}x{} title={:?}",
            primary.and_then(|ws| ws.window()).is_some(),
            width,
            height,
            primary.and_then(|primary| primary.lifecycle.pending_title())
        );
        self.lifecycle_flags.resumed_seen = true;
    }

    pub(super) fn handle_resumed(&mut self, event_loop: &dyn ActiveEventLoop) {
        self.note_first_resume();
        // With the GPU up, a pending primary is made on it instead
        // (`realize_pending`).
        let needs_native = self
            .frame_windows
            .primary_window()
            .is_some_and(|ws| !ws.lifecycle.is_active());
        if needs_native && self.gpu_startup.is_none() && self.gpu.is_none() {
            let (width, height, title) = {
                let primary = self.frame_windows.primary_window().unwrap();
                let (w, h) = primary.lifecycle.native_size();
                (w, h, primary.lifecycle.pending_title().unwrap_or_default().to_owned())
            };
            let attrs = primary_window_attributes(
                self.comms.pixel_policy,
                event_loop,
                &title,
                (width, height),
                self.comms.maximize_primary,
            );

            tracing::info!(
                "Render thread creating primary window: emacs_pixels={}x{} title={:?}",
                width,
                height,
                title
            );
            match event_loop.create_window(attrs).map_err(|error| error.to_string()) {
                Ok(window) => {
                    let window: Arc<dyn winit::window::Window> = Arc::from(window);
                    self.apply_window_input_policies(window.as_ref());

                    if self.clipboard.is_err() {
                        self.clipboard = crate::clipboard::ClipboardService::for_display(
                            event_loop.owned_display_handle(),
                            self.comms.facts_tx.clone(),
                        );
                        if let Err(err) = &self.clipboard {
                            tracing::error!("Failed to initialize clipboard service: {err}");
                        }
                    }

                    let raw_scale_factor = window.scale_factor();
                    let effective_scale = self.comms.pixel_policy.effective_scale(raw_scale_factor);
                    {
                        let primary = self.frame_windows.primary_window_mut().unwrap();
                        if let FrameLifecycle::Pending { scale_factor, .. } = &mut primary.lifecycle
                        {
                            *scale_factor = effective_scale;
                        }
                    }
                    tracing::info!(
                        "Display scale factor: raw={} effective={}",
                        raw_scale_factor,
                        effective_scale
                    );

                    let phys = window.surface_size();
                    {
                        let primary = self.frame_windows.primary_window_mut().unwrap();
                        if let FrameLifecycle::Pending {
                            width: pw,
                            height: ph,
                            ..
                        } = &mut primary.lifecycle
                        {
                            *pw = phys.width;
                            *ph = phys.height;
                        }
                    }
                    tracing::info!(
                        "Render thread: window created (physical {}x{})",
                        phys.width,
                        phys.height
                    );

                    let descriptor = crate::wgpu_instance_descriptor_with_display(
                        event_loop.owned_display_handle(),
                    );
                    let proxy = event_loop.create_proxy();
                    match super::gpu_startup::PendingGpu::start(window.clone(), descriptor, proxy, &mut self.gpu_workers) {
                        Ok(pending) => {
                            self.gpu_startup = Some(pending);
                            self.observe_pending_content(phys);
                        }
                        Err(error) => self.startup_error = Some(error),
                    }

                    self.frame_windows
                        .primary_window()
                        .unwrap()
                        .replay_pending_native_state(self.comms.pixel_policy, window.as_ref());
                    self.window_icon.apply(window.as_ref(), &event_loop.owned_display_handle());
                }
                Err(e) => {
                    tracing::error!("Failed to create window: {:?}", e);
                    self.startup_error = Some(e.to_string());
                }
            }
        }

    }

    /// The loop wake's work for the surfaces other threads feed: models,
    /// documents and the browser's frames; then a frame for each window
    /// showing a surface they wrote.
    fn service_surfaces(&mut self, now: romacs_display_protocol::frame_time::EventTime) {
        self.service_models(now);
        self.render_dirty_documents(now.into_instant());
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.service_external_frames();
        self.redraw_written_surfaces();
    }

    /// Mark dirty and redraw each top-level window whose last picture
    /// showed a surface installed, written or freed since the last call;
    /// the rest keep their scene and their retained raster. The frame is
    /// the scheduler's, under `DemandReason::ExternalSurface`, declared
    /// before the redraw is asked.
    pub(super) fn redraw_written_surfaces(&mut self) {
        use super::frame_sched::{Cadence, DemandReason, FrameDemand, Invalidation};
        let Some(renderer) = self.renderer.as_mut() else { return };
        let written = renderer.take_written_surfaces();
        if written.is_empty() {
            return;
        }
        let now = romacs_display_protocol::frame_time::observe_platform_now();
        let demand = FrameDemand {
            invalidation: Invalidation::Repaint,
            cadence: Cadence::NextPresentation,
            reason: DemandReason::ExternalSurface,
        };
        for (key, window_state) in &self.frame_windows.windows {
            if window_state.render.compositor.shows_any(&written) {
                self.frame_coordinator.submit_demand(key.native_id(), demand, now);
            }
        }
        self.frame_windows.redraw_windows_showing(&written);
    }

    pub(super) fn handle_about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        // One observation for the whole pass. Everything this pass ages,
        // schedules or services is dated to the same instant, so two windows
        // cannot disagree about what time it is and a deadline cannot be
        // serviced against a clock read taken after the work it gates.
        let now = romacs_display_protocol::frame_time::observe_platform_now();
        super::frame_stats::count(&super::frame_stats::EVENT_LOOP_WAKEUPS);
        if !self.lifecycle_flags.about_to_wait_seen {
            tracing::info!(
                "Render thread entered about_to_wait: primary_window_exists={} frame_windows={}",
                self.frame_windows
                    .primary_window()
                    .and_then(|ws| ws.window())
                    .is_some(),
                self.frame_windows.count()
            );
            self.lifecycle_flags.about_to_wait_seen = true;
        }
        if self.lifecycle_flags.is_shutting_down() {
            self.handle_exiting();
            event_loop.exit();
            return;
        }
        if self.gpu.is_none()
            && self.process_startup_commands() {
                self.handle_exiting();
                event_loop.exit();
                return;
            }
        if let Some(pending) = self.gpu_startup.take() {
            match pending.poll(&event_loop.create_proxy(), &mut self.gpu_workers) {
                Ok(super::gpu_startup::GpuPoll::Pending(pending)) => {
                    self.gpu_startup = Some(pending)
                }
                Ok(super::gpu_startup::GpuPoll::Ready(prepared)) => self.install_wgpu(prepared),
                Err(error) => {
                    self.startup_error = Some(error);
                    if !self.comms.keep_alive_without_frames {
                        event_loop.exit();
                    }
                    return;
                }
            }
        }
        // Device-loss recovery (SHADER_SURFACES.md: user shader hang → TDR):
        // latched by the wgpu device-lost callback, by a streak of
        // consecutive surface-Lost acquisitions, or by the debug simulation
        // command. Rebuild the whole GPU stack before doing anything else
        // with it.
        if let Some(at) = self.device_lost.retry_wait(now) {
            event_loop.set_control_flow(ControlFlow::WaitUntil(at.into_instant()));
            return;
        }
        if self.device_lost.take() {
            if self.process_startup_commands() {
                self.handle_exiting();
                event_loop.exit();
                return;
            }
            let recovered = self.recover_from_device_loss(event_loop);
            // A rebuild can take a while: observe again.
            let now = romacs_display_protocol::frame_time::observe_platform_now();
            if self.device_lost.record_recovery(recovered, now) {
                tracing::error!(
                    "GPU device unrecoverable: {} rebuilds in a row failed",
                    super::device_loss::MAX_FAILED_RECOVERIES
                );
                self.lifecycle_flags
                    .request_shutdown(super::state::RenderShutdownReason::GpuLost);
                self.handle_exiting();
                event_loop.exit();
                return;
            }
            if !recovered {
                // Retry in a second even if nothing else wakes the loop;
                // retry_wait holds earlier wakes off.
                event_loop.set_control_flow(ControlFlow::WaitUntil(
                    now.plus(std::time::Duration::from_secs(1)).into_instant(),
                ));
                return;
            }
        }
        // A newly seen validation error may have spoiled a frame: draw
        // every window again from its kept CPU frame.
        if self.device_lost.take_repaint() {
            self.frame_windows.mark_top_level_dirty();
            self.frame_windows
                .for_each_top_level_window(|window_state| window_state.request_redraw());
        }
        if self.gpu.is_none() {
            if self.process_startup_commands() {
                self.handle_exiting();
                event_loop.exit();
                return;
            }
            event_loop.set_control_flow(self.startup_control_flow());
            return;
        }
        self.service_surfaces(now);
        self.complete_pending_scale_changes();
        self.presentation_observer.dispatch_pending();
        if self.process_commands_with_waker(Some(event_loop.create_proxy())) {
            self.handle_exiting();
            event_loop.exit();
            return;
        }

        self.realize_pending(event_loop);
        self.frame_windows.settle_ready();

        self.refresh_frame_state();

        // Frame ingestion is the ownership edge for image textures. Publish
        // the newest accepted/queued presentation fence before decode uploads,
        // explicit retirements, or LRU pressure may physically release them.
        self.synchronize_image_residency();

        self.evict_images();

        self.update_overlay_motion(now);

        // Stage 2 of the frame scheduling plan: legacy activity latches are
        // reconciled into the persistent frame coordinator, which owns
        // one-shot redraw requests (coalesced per window) and the loop's
        // wake deadline. Continuous activity is paced at the estimated
        // display cadence instead of a 4 ms poll; new-content demand fires
        // immediately on its first frame after idle.
        self.draw_fresh_scene(now);
        self.declare_frame_demands(now);
        // Service the schedule before arming the wait. A deadline that has
        // come due is work, not a timeout: GNU's timer_check runs every ripe
        // timer and only then yields the pselect wait
        // (keyboard.c:4911-4945 -> process.c:5490). Demands whose producer
        // does not re-declare them every pass -- the bounded Expose retry
        // finish_frame arms after a present produces nothing -- have no other
        // path from deadline to frame, and arming an elapsed WaitUntil returns
        // immediately, so the loop would spin at zero wait forever.
        let service = self.frame_coordinator.service_deadlines(now);
        for id in &service.redraw {
            super::frame_stats::count(&super::frame_stats::DEADLINE_SERVICED_REDRAWS);
            if let Some(window_state) = self.frame_windows.get(id.0) {
                window_state.request_redraw();
            }
        }
        match self.next_wake_deadline(service.wake, now) {
            Some(deadline) => event_loop.set_control_flow(ControlFlow::WaitUntil(deadline)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn next_wake_deadline(
        &mut self,
        wake: super::frame_sched::LoopWake,
        now: EventTime,
    ) -> Option<std::time::Instant> {
        let mut deadline = match wake {
            super::frame_sched::LoopWake::At(at) => Some(at.instant()),
            super::frame_sched::LoopWake::Idle => None,
        };
        // Foreign Wayland feedback can be queued without another winit
        // application event. Drain it on a bounded diagnostics-only wake;
        // do not manufacture a redraw to obtain a presentation receipt.
        if let Some(receipt_poll) = self.presentation_observer.dispatch_deadline(now) {
            let receipt_poll = receipt_poll.into_instant();
            deadline = Some(deadline.map_or(receipt_poll, |d| d.min(receipt_poll)));
        }
        // Model loads, picks and wheel quiet deadlines complete with no
        // further input (design §4.2, §5).
        if let Some(model_wake) = self.model_deadline(now.into_instant()) {
            deadline = Some(deadline.map_or(model_wake, |d| d.min(model_wake)));
        }
        // Document pages and answers arrive from the engine's threads.
        if self.documents_busy() {
            let poll = now.plus(super::documents::ENGINE_POLL).into_instant();
            deadline = Some(deadline.map_or(poll, |d| d.min(poll)));
        }
        if let Some(animation) = self.service_text_animations(now.into_instant()) {
            deadline = Some(deadline.map_or(animation, |d| d.min(animation)));
        }
        if let Some(face) = self.service_face_transitions(now.into_instant()) {
            deadline = Some(deadline.map_or(face, |d| d.min(face)));
        }
        if let Some(pointer) = self.surface_pointers.deadline() {
            let pointer = pointer.into_instant();
            deadline = Some(deadline.map_or(pointer, |d| d.min(pointer)));
        }
        if let Some(busy) = self.busy_toast_deadline() {
            let busy = busy.into_instant();
            deadline = Some(deadline.map_or(busy, |d| d.min(busy)));
        }
        // Last, so the line counts this pass's requests.
        if let Some(stats) = self.stats_lines.service(now) {
            let stats = stats.into_instant();
            deadline = Some(deadline.map_or(stats, |d| d.min(stats)));
        }
        deadline
    }

    /// Advance each transition in its own window, waking at the earliest deadline.
    fn service_face_transitions(&mut self, now: std::time::Instant) -> Option<std::time::Instant> {
        self.frame_windows.windows.values_mut().filter_map(|window| {
            let compositor = &mut window.render.compositor;
            if compositor.face_transitions.tick(now) {
                compositor.current_scene_generation = super::frame_state::next_scene_generation();
                window.render.mark_dirty();
                window.request_redraw();
            }
            window.render.compositor.face_transitions.deadline()
        }).min()
    }

    /// Draw a scene the evaluator just sent, now. The platform holds a redraw
    /// until the last frame's callback. A commit before the compositor's
    /// next frame can replace the queued image. A key's scene draws when the surface
    /// replaces queued images; any other, with the display's slot spent,
    /// takes the platform's pace (`FrameCoordinator::scene_slot_open`). A
    /// redraw already asked for still brings its tick, which this draw has
    /// served (`FrameCoordinator::tick_served_ahead`).
    fn draw_fresh_scene(&mut self, now: EventTime) {
        let mut arrived = self.frame_windows.windows.values()
            .filter(|ws| matches!(ws.scene, super::state::SceneDraw::Arrived { .. }))
            .map(|ws| ws.render.emacs_frame_id);
        let Some(first) = arrived.next() else { return };
        // No allocation when only one root has changed.
        let others: Vec<_> = arrived.collect();
        self.draw_arrival(first, now);
        for id in others { self.draw_arrival(id, now); }
    }

    fn draw_arrival(&mut self, frame: u64, now: EventTime) {
        use super::frame_sched::{Cadence, DemandReason, FrameDemand, Invalidation, NativeWindowId, SceneArrival};
        use super::state::SceneDraw;
        let Some(window_state) = self.frame_windows.get_mut(frame) else { return };
        let SceneDraw::Arrived { input } = window_state.scene else { return };
        let Some(window_id) = window_state.window().map(|window| window.id()) else {
            return;
        };
        let replaces_queued = window_state.lifecycle.native()
            .is_some_and(super::frame_windows::GuiFrameNativeWindowState::replaces_queued_images);
        let id = NativeWindowId(frame);
        if !self.frame_coordinator.scene_slot_open(id, now, SceneArrival { input, replaces_queued }) {
            window_state.scene = SceneDraw::Waiting;
            window_state.request_redraw();
            return;
        }
        let requested = self.frame_coordinator.request_pending(id);
        self.frame_coordinator.submit_demand(
            id,
            FrameDemand {
                invalidation: Invalidation::Repaint,
                cadence: Cadence::NextPresentation,
                reason: DemandReason::Redisplay,
            },
            now,
        );
        self.draw_window(window_id);
        if requested && self.frame_windows.get(frame).is_some_and(|ws| ws.scene == SceneDraw::Drawn) {
            self.frame_coordinator.tick_served_ahead(id);
        }
    }

    /// Reconcile the legacy activity latches into the persistent frame
    /// coordinator: declare demand for active signals, retract reasons whose
    /// signals ceased, and execute the coordinator's one-shot redraw
    /// requests. Continuous demand is paced at the estimated display cadence
    /// (the plan's bounded synthetic clock); this replaced the legacy 4 ms
    /// active poll.
    fn declare_frame_demands(&mut self, now: EventTime) {
        use super::frame_sched::{
            Cadence, DemandReason, FrameDemand, Invalidation, NativeWindowId, PacingAction,
        };

        // The coordinator is keyed by the event frame id: 0 for the primary
        // window before Emacs adopts it, the Emacs frame id afterwards
        // (matching RedrawRequested dispatch).
        let legacy_repaint = Invalidation::Repaint;

        // Shader-surface signals remain process-wide. Video is
        // presentation-indexed below and never wakes unrelated windows.
        let surfaces_active = self.has_active_shader_surfaces();
        // Destroyed windows must not keep waking the loop.
        let live: std::collections::HashSet<NativeWindowId> = self
            .frame_windows
            .windows
            .keys()
            .map(|key| key.native_id())
            .collect();
        self.frame_coordinator
            .prune_windows(|id| live.contains(&id));

        for (key, window_state) in &self.frame_windows.windows {
            let id = key.native_id();
            if window_state.window().is_none() {
                // A window with no native surface cannot render; drop any
                // scheduling state so a stale outstanding-request token or
                // deadline cannot survive to its activation.
                self.frame_coordinator.remove_window(id);
                continue;
            }
            let max_rate = Self::window_max_rate(window_state);

            // Stage 6: each active animation family (and dirty content)
            // submits its own typed demand so diagnostics can attribute the
            // demand, rather than one opaque catch-all.
            let effect_demands = [(
                window_state.has_presentable_dirty_content(),
                DemandReason::Redisplay,
                max_rate,
            )];
            let mut action = PacingAction::Sleep;
            for (active, reason, rate) in effect_demands {
                if active {
                    let a = self.frame_coordinator.submit_demand(
                        id,
                        FrameDemand {
                            invalidation: legacy_repaint,
                            cadence: Cadence::MaxRate(rate),
                            reason,
                        },
                        now,
                    );
                    if a == PacingAction::RequestRedraw {
                        action = PacingAction::RequestRedraw;
                    }
                } else {
                    self.frame_coordinator.retract(id, reason);
                }
            }

            // Shader surfaces may cap their animation rate (`:fps`): when they
            // are the demand, throttle the compositor cadence to the max of
            // their caps so an ambient background shader lets the frame idle
            // instead of pinning it at display refresh (battery).
            let surface_rate = if surfaces_active {
                let capped = self.shader_surface_demand_rate(u32::from(max_rate.get()));
                std::num::NonZeroU16::new(capped.min(u32::from(max_rate.get())) as u16)
                    .unwrap_or(max_rate)
            } else {
                max_rate
            };

            for (active, reason, rate) in [
                (surfaces_active, DemandReason::ShaderSurface, surface_rate),
            ] {
                if active {
                    let media_action = self.frame_coordinator.submit_demand(
                        id,
                        FrameDemand {
                            invalidation: legacy_repaint,
                            cadence: Cadence::MaxRate(rate),
                            reason,
                        },
                        now,
                    );
                    if media_action == PacingAction::RequestRedraw {
                        action = PacingAction::RequestRedraw;
                    }
                } else {
                    self.frame_coordinator.retract(id, reason);
                }
            }

            if action == PacingAction::RequestRedraw {
                window_state.request_redraw();
            }
        }
    }

    /// Convert a monitor-reported refresh rate into the scheduler's display
    /// limit. A real, low refresh rate is preserved: the limit must never make
    /// an effect run faster than the display can present. Missing or zero
    /// reports fall back to 60 Hz, and implausibly high reports are bounded.
    pub(super) fn display_rate_limit(refresh_rate_millihertz: Option<u32>) -> std::num::NonZeroU16 {
        let hz = refresh_rate_millihertz
            .filter(|millihertz| *millihertz != 0)
            .map(|millihertz| {
                (u64::from(millihertz) / 1_000)
                    .clamp(1, 240)
                    .try_into()
                    .expect("the display-rate bound fits u16")
            })
            .unwrap_or(60);
        std::num::NonZeroU16::new(hz).expect("the display-rate limit is non-zero")
    }

    /// Estimated maximum presentation cadence for a window, derived from the
    /// current monitor and defaulting to 60 Hz when it is unavailable.
    pub(super) fn window_max_rate(
        window_state: &super::frame_windows::GuiFrameWindowState,
    ) -> std::num::NonZeroU16 {
        let reported_millihertz = window_state
            .window()
            .and_then(|window| window.current_monitor())
            .and_then(|monitor| monitor.current_video_mode())
            .and_then(|mode| mode.refresh_rate_millihertz().map(|rate| rate.get()));
        Self::display_rate_limit(reported_millihertz)
    }

    pub(super) fn observe_pending_content(&mut self, surface: winit::dpi::PhysicalSize<u32>) {
        if let Some(pending) = &self.gpu_startup {
            let window = pending.window();
            let (width, height) = super::state::emacs_pixels_from_window_size(
                surface.width,
                surface.height,
                self.comms.pixel_policy.effective_scale(window.scale_factor()),
            );
            self.pending_content_size.observe_content(width, height);
        }
    }

    pub(super) fn cancel_gpu_startup(&mut self) {
        if let Some(pending) = self.gpu_startup.take() {
            // While a native window exists these fields track its observed
            // surface. A new creation consumes editor dimensions instead;
            // restore the last usable observation before dropping the window
            // so retries add the next safe area only once. The native window
            // may already be destroyed; do not query its size during teardown.
            if let Some(primary) = self.frame_windows.primary_window_mut()
                && let FrameLifecycle::Pending { width, height, .. } = &mut primary.lifecycle
            {
                *width = self.pending_content_size.width;
                *height = self.pending_content_size.height;
            }
            // The run reports its GPU startup as cancelled.  Only the reply
            // is dropped: the worker's thread stays in `gpu_workers`, joined
            // when the app ends, never left inside a driver at exit.
            self.gpu_startup_cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
            drop(pending);
        }
    }

    pub(super) fn handle_exiting(&mut self) {
        // Release pending native surfaces before any display teardown. Workers
        // retain only GPU objects; wgpu-core owns the descriptor's independent
        // OwnedDisplayHandle until its backend instances have been destroyed.
        self.cancel_gpu_startup();
        self.gpu_workers.join_all();
        self.startup_commands.clear();
        // Explicitly drop wgpu resources while the Wayland connection is still alive.
        // Without this, RenderApp's implicit drop happens AFTER the event loop's
        // Wayland display is torn down, causing SEGV in eglTerminate → dri2_teardown_wayland.
        //
        // wgpu uses internal Arc reference counting: the Adapter holds Arc<Instance>,
        // and Device/Surface/Texture objects hold indirect Arc references back to it.
        // Even after .take()'ing all Option fields, other RenderApp fields (transition
        // textures, child frames, etc.) may still hold transitive Arc references that
        // keep the EGL Instance alive until the final implicit drop of RenderApp —
        // at which point the Wayland connection is already torn down.
        //
        // Solution: leak the adapter to prevent eglTerminate from ever running.
        // The OS reclaims all GPU resources on process exit anyway.
        tracing::info!("Event loop exiting, cleaning up GPU resources");

        self.window_icon.shutdown();
        self.presentation_observer.shutdown();

        // The Wayland clipboard borrows Winit's wl_display. Stop its worker
        // before dropping any native windows or the event-loop connection.
        drop(std::mem::replace(
            &mut self.clipboard,
            Err("display is shutting down".to_owned()),
        ));

        // The import threads end, and their textures go, before the device.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.shutdown_external_frames();
        drop(self.renderer.take());
        self.note_renderer_lost();
        // Drop adopted primary state (surface holds wl_surface proxy if on Wayland)
        drop(self.frame_windows.take_primary_window());
        // Drop multi-window state (secondary surfaces)
        self.frame_windows.destroy_all();
        // Leak the adapter to prevent eglTerminate crash on Wayland.
        // The adapter's Drop triggers eglTerminate → dri2_teardown_wayland which
        // SEGVs if the Wayland connection is already gone. Since we're exiting,
        // the OS will reclaim all GPU/EGL resources.
        if let Some(gpu) = self.gpu.take() {
            let RenderGpuContext {
                instance,
                adapter,
                device,
                queue,
            } = gpu;
            drop(device);
            drop(queue);
            drop(instance);
            std::mem::forget(adapter);
        }

        tracing::info!("GPU resources cleaned up");
    }
}

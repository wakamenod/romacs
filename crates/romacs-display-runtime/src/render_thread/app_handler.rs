use super::RenderApp;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

impl RenderApp {
    /// Called only for the exact currently pending native window. Late events
    /// for an older WindowId never enter this boundary.
    pub(super) fn retire_pending_primary(&mut self) {
        let frame = self.frame_windows.primary_event_frame_id();
        self.cancel_gpu_startup();
        self.frame_windows
            .reject_ready(frame, "Native window closed during GPU startup");
        self.retire_primary_window();
        if frame != 0 {
            self.send_window_close(frame);
        }
    }

    /// DEVICE's raw input: its motion is a capture's relative motion.
    pub(super) fn handle_device_event(&mut self, device: Option<winit::event::DeviceId>, event: winit::event::DeviceEvent) {
        if let winit::event::DeviceEvent::PointerMotion { delta } = event {
            self.pointer_device_motion(device, delta);
        }
    }
}

impl ApplicationHandler for RenderApp {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        self.presentation_observer.attach(event_loop.owned_display_handle());
        self.handle_resumed(event_loop);
    }

    fn window_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        // A capture's escapes run first, never behind the evaluator.
        self.pointer_window_event(window_id, &event);
        if self
            .gpu_startup
            .as_ref()
            .is_some_and(|pending| pending.window_id() == window_id)
        {
            if let WindowEvent::SurfaceResized(size) = &event {
                self.observe_pending_content(*size);
            }
            if matches!(event, WindowEvent::CloseRequested | WindowEvent::Destroyed) {
                if self.comms.keep_alive_without_frames {
                    self.retire_pending_primary();
                    return;
                }
                self.comms
                    .send_input(crate::thread_comm::InputEvent::WindowClose { emacs_frame_id: 0 });
                self.lifecycle_flags
                    .request_shutdown(super::state::RenderShutdownReason::StartupCancelled);
                self.handle_exiting();
                event_loop.exit();
            }
            // Read current size/scale from the native window upon completion.
            return;
        }
        self.handle_window_event(event_loop, window_id, event);
    }

    fn destroy_surfaces(&mut self, _event_loop: &dyn ActiveEventLoop) {
        // Workers own no native surface. Dropping a pending attempt destroys
        // its surface synchronously and rejects every later worker result.
        // A subsequent can_create_surfaces starts a fresh attempt.
        self.cancel_gpu_startup();
    }

    fn device_event(&mut self, _: &dyn ActiveEventLoop, device: Option<winit::event::DeviceId>, event: winit::event::DeviceEvent) {
        self.handle_device_event(device, event);
    }

    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        self.flush_surface_pointer(romacs_display_protocol::frame_time::observe_platform_now());
        #[cfg(target_os = "macos")]
        self.ime_feed(event_loop);
        self.handle_about_to_wait(event_loop);
        // Readiness decided in this pass goes out with it.
        self.send_answers(event_loop);
    }

    fn proxy_wake_up(&mut self, _event_loop: &dyn ActiveEventLoop) {
        // Waking is enough: the real about_to_wait drains commands after all
        // pending native events. Running that pass here creates/destroys popup
        // surfaces in the middle of winit's dispatch iteration.
    }
}

impl Drop for RenderApp {
    fn drop(&mut self) {
        self.handle_exiting();
    }
}

//! Opt-in native presentation receipts; observations never drive rendering.
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
use wayland::PresentationObserver as Native;

/// Off Linux no compositor protocol for receipts is spoken: nothing is
/// requested and nothing arrives.
#[cfg(not(target_os = "linux"))]
mod none {
    use romacs_display_protocol::frame_time::EventTime;

    pub(crate) struct PresentationObserver;

    impl PresentationObserver {
        pub(crate) fn new() -> Self { Self }
        pub(crate) fn attach(&mut self, _: winit::event_loop::OwnedDisplayHandle) {}
        pub(crate) fn before_present(&mut self, _: &dyn winit::window::Window, _: u64, _: romacs_display_protocol::PresentationId, _: (u32, u32), _: f64) {}
        pub(crate) fn dispatch_deadline(&mut self, _: EventTime) -> Option<EventTime> { None }
        pub(crate) fn dispatch_pending(&mut self) {}
        pub(crate) fn shutdown(&mut self) {}
    }
}
#[cfg(not(target_os = "linux"))]
use none::PresentationObserver as Native;

pub(crate) struct PresentationObserver {
    wayland: Native,
}
impl PresentationObserver {
    pub(crate) fn new() -> Self {
        Self {
            wayland: Native::new(),
        }
    }
    /// Winit's display, where receipts are requested.
    pub(crate) fn attach(&mut self, display: winit::event_loop::OwnedDisplayHandle) {
        self.wayland.attach(display);
    }
    pub(crate) fn before_present(
        &mut self,
        window: &dyn winit::window::Window,
        frame: u64,
        layout: romacs_display_protocol::PresentationId,
        size: (u32, u32),
        scale: f64,
    ) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(RawWindowHandle::Wayland(_)) = window.window_handle().map(|handle| handle.as_raw()) {
            self.wayland.before_present(window, frame, layout, size, scale);
        }
    }
    pub(crate) fn dispatch_deadline(
        &mut self,
        now: romacs_display_protocol::frame_time::EventTime,
    ) -> Option<romacs_display_protocol::frame_time::EventTime> {
        self.wayland.dispatch_deadline(now)
    }
    pub(crate) fn dispatch_pending(&mut self) {
        self.wayland.dispatch_pending();
    }
    pub(crate) fn shutdown(&mut self) {
        self.wayland.shutdown();
    }
}

//! The primary window's native side: the winit window and its wgpu surface,
//! and how text input is enabled on it.

use romacs_display_protocol::px;
use std::sync::Arc;

use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::window::{
    ImeCapabilities, ImeEnableRequest, ImeHint, ImePurpose, ImeRequest, ImeRequestData, Window,
};

use crate::render_thread::state::ImeCursorArea;
use romacs_display_protocol::{DeviceScale, SurfaceState};

/// Native window/surface state for a top-level GUI frame.
pub(crate) struct GuiFrameNativeWindowState {
    pub window: Arc<dyn Window>,
    /// Absent during device-loss recovery; the retained native window stays live.
    pub surface: Option<wgpu::Surface<'static>>,
    /// Backend of the adapter this surface presents through; wgpu surfaces
    /// do not expose it, and the GL resize quirk needs it.
    pub surface_backend: wgpu::Backend,
    pub surface_config: wgpu::SurfaceConfiguration,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
}

impl GuiFrameNativeWindowState {
    /// Start with the physical dimensions used to configure this surface.
    pub(in crate::render_thread) fn configured(
        window: Arc<dyn Window>,
        surface: wgpu::Surface<'static>,
        surface_config: wgpu::SurfaceConfiguration,
        surface_backend: wgpu::Backend,
        scale_factor: f64,
    ) -> Self {
        Self {
            window,
            surface: Some(surface),
            surface_backend,
            width: surface_config.width,
            height: surface_config.height,
            surface_config,
            scale_factor,
        }
    }

    /// Whether the compositor blends this surface's alpha; on an opaque
    /// surface frame transparency would only darken the frame.
    pub(in crate::render_thread) fn composites_alpha(&self) -> bool {
        crate::render_thread::bootstrap::blends_premultiplied(self.surface_backend, self.surface_config.alpha_mode)
    }

    /// Whether a present replaces an image still queued for the display
    /// (`pacing::replaces_queued`), so a frame may draw ahead of the refresh.
    pub(in crate::render_thread) fn replaces_queued_images(&self) -> bool {
        crate::presentation::pacing::replaces_queued(self.surface_config.present_mode)
    }

    pub(in crate::render_thread) fn content_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub(in crate::render_thread) fn surface_state(&self) -> SurfaceState {
        if self.surface.is_none() {
            return SurfaceState::Suspended;
        }
        SurfaceState::from_device_size(
            self.width,
            self.height,
            DeviceScale::new(px::narrow(self.scale_factor)).expect("validated native scale"),
        )
        .expect("validated native surface")
    }

    /// Bring the present surface to `surface_config`'s geometry after a
    /// window resize, encoding the backend quirk in one place: GL's
    /// emulated swapchain needs a rebuilt window surface, every other
    /// backend reconfigures the existing one.  Returns true when the
    /// surface object was replaced.
    pub(in crate::render_thread) fn surface_configure_or_rebuild(
        &mut self,
        device: &wgpu::Device,
        instance: &wgpu::Instance,
    ) -> bool {
        let Some(surface) = self.surface.as_mut() else { return false };
        let mut replaced = false;
        if self.surface_backend == wgpu::Backend::Gl {
            match instance.create_surface(self.window.clone()) {
                Ok(new) => {
                    *surface = new;
                    replaced = true;
                }
                // A stale surface is better than losing the present path.
                Err(error) => tracing::warn!("surface rebuild after resize failed: {error:?}"),
            }
        }
        surface.configure(device, &self.surface_config);
        replaced
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::render_thread) struct NativeTextInputPolicy {
    pub(in crate::render_thread) ime_allowed_on_create: bool,
    pub(in crate::render_thread) initial_cursor_area: ImeCursorArea,
}

impl NativeTextInputPolicy {
    pub(in crate::render_thread) fn for_gui_frame() -> Self {
        Self {
            ime_allowed_on_create: true,
            initial_cursor_area: ImeCursorArea {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
        }
    }

    pub(in crate::render_thread) fn apply_to_window(self, window: &dyn Window) {
        let request = if self.ime_allowed_on_create {
            // Enabling declares the capabilities the IME may drive from here
            // on, so the initial cursor area rides along with the request that
            // enables the cursor-area capability instead of trailing it.
            let capabilities = ImeCapabilities::new()
                .with_hint_and_purpose()
                .with_cursor_area();
            let data = ImeRequestData::default()
                .with_hint_and_purpose(ImeHint::NONE, ImePurpose::Normal)
                .with_cursor_area(
                    PhysicalPosition::new(
                        f64::from(self.initial_cursor_area.x),
                        f64::from(self.initial_cursor_area.y),
                    )
                    .into(),
                    PhysicalSize::new(
                        f64::from(self.initial_cursor_area.width),
                        f64::from(self.initial_cursor_area.height),
                    )
                    .into(),
                );
            let enable = ImeEnableRequest::new(capabilities, data)
                .expect("every requested IME capability carries its initial value");
            ImeRequest::Enable(enable)
        } else {
            ImeRequest::Disable
        };
        let _ = window.request_ime_update(request);
    }
}

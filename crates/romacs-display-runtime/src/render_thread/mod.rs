//! Render thread implementation.
//!
//! Owns winit event loop, wgpu, GLib/WebKit. Runs at native VSync.

mod app_handler;
mod asset_commands;
mod bootstrap;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod external_frames;
#[cfg(target_os = "macos")]
mod ime_feed;
pub(crate) mod busy_toast;
pub(crate) mod child_frames;
mod command_processing;
mod cursor;
mod cursor_runtime;
#[cfg(all(test, target_os = "linux"))]
#[path = "tests/deferred_gui_native_test.rs"]
mod deferred_gui_native_test;
mod device_loss;
mod display_selection;
mod face_transitions;
mod frame_compositor;
mod frame_cost;
mod frame_ingest;
mod frame_sched;
mod frame_state;
pub(crate) mod frame_stats;
pub(crate) mod frame_windows;
mod gpu_startup;
mod input;
mod key_repeat;
#[cfg(any(target_os = "macos", test))]
mod modifier_sides;
#[cfg(test)]
#[path = "tests/legacy_frame_admission_test.rs"]
mod legacy_frame_admission_test;
mod lifecycle;
mod media;
mod models;
mod monitors;
mod documents;
mod page_scenes;
mod pointer_capture;
mod pointer_events;
pub(in crate::render_thread) mod render_pass;
mod render_quality;
#[cfg(test)]
#[path = "tests/render_thread_test.rs"]
mod runtime_tests;
mod scroll_input;
mod startup;
mod surface_ime;
mod surface_pointer;
mod state;
mod text_animations;
#[cfg(test)]
#[path = "tests/core_free_paint_test.rs"]
mod tests;
#[cfg(test)]
#[path = "tests/texture_discipline_test.rs"]
mod texture_discipline_test;

/// Place FRAME as the given frame under the given parent (0 for a root), at
/// the given offset in it and stacking order, with its border and
/// background alpha.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_frame(
    frame: &mut romacs_display_protocol::FrameGlyphBuffer,
    frame_id: romacs_display_protocol::DisplayFrameId,
    parent_id: romacs_display_protocol::DisplayFrameId,
    parent_x: f32,
    parent_y: f32,
    z_order: i32,
    border_width: f32,
    border_color: romacs_display_protocol::Color,
    background_alpha: f32,
) {
    use romacs_display_protocol::{ParentFrameRect, PresentedFramePlacement};
    let outer = ParentFrameRect::new(parent_x, parent_y, frame.width, frame.height)
        .expect("a test frame's placement is valid");
    let parent = (parent_id.get() != 0).then_some(parent_id);
    frame.frame_placement = PresentedFramePlacement::new(frame_id, frame.presentation_id, parent, outer, z_order);
    frame.border_width = border_width;
    frame.border_color = border_color;
    frame.background_alpha = background_alpha;
}

mod surface_resize;
#[cfg(test)]
#[path = "tests/time_discipline_test.rs"]
mod time_discipline_test;
mod ui_commands;
mod window_commands;
mod window_events;

pub(crate) use bootstrap::run_render_loop_current_thread;
pub(crate) use bootstrap::build_render_event_loop;
pub use display_selection::DisplaySelection;
pub(crate) use display_selection::PixelPolicy;
pub(crate) use startup::InitialWindowSize;
pub use startup::{RenderLoopError, RenderLoopExit, SessionEnd};
pub use state::RenderShutdownReason;
pub(crate) use surface_pointer::PointerCommand;
use state::{ImeCursorArea, RenderApp};

pub use romacs_renderer_wgpu::SvgResourceContext;
/// Complete CPU semantic decoding, independent of render-loop service.
pub use romacs_renderer_wgpu::image_cache::{
    SemanticImageDecoded, SemanticImageDecoder, SemanticImageRequest,
    SemanticImageSequenceReservation, SemanticImageSource,
};
/// Header-only image geometry, for placing an image whose pixels have not been
/// decoded yet (see `romacs_renderer_wgpu::image_probe`).
pub use romacs_renderer_wgpu::image_probe::{ImageProbeSource, probe_image_layout};

use winit::event_loop::EventLoopProxy;

/// Whether `ROMACS_DIAGNOSTICS=1` asks for diagnostics on stderr.
fn diagnostics() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ROMACS_DIAGNOSTICS").is_some_and(|v| v == "1"))
}

pub(crate) type RenderEventLoopProxy = EventLoopProxy;
pub(crate) type RenderEventLoop = winit::event_loop::EventLoop;

// All GPU caches (image, video, webkit) are managed by WgpuRenderer

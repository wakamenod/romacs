//! Romacs Display Runtime
//!
//! A GPU-accelerated display engine for Romacs using wgpu.
//!
//! # Architecture
//!
//! ```text
//! Editor Runtime (Rust) ──► Scene Graph ──► wgpu ──► GPU
//! ```

// Backend/window entry points and GPU-plumbing helpers take many positional
// parameters (geometry, handles, callbacks); folding them into structs is a
// separate refactor, so this bulk category is allowed crate-wide.
#![allow(clippy::too_many_arguments)]
// Unsafe code lives in `wayland_guest`, `macos_app` and
// `macos_input_source` alone, behind safe functions.
#![deny(unsafe_code)]

#[cfg(any(target_os = "macos", test))]
mod app_quit;
pub mod backend;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod external_frames;
/// The browser import thread for tests outside this crate.
#[cfg(all(target_os = "linux", feature = "browser-testing"))]
pub use external_frames::testing as browser_testing;
pub(crate) mod clipboard;
pub mod host_types;
pub mod input_bridge;
#[cfg(target_os = "macos")]
mod macos_app;
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "HIToolbox's input sources have no safe binding")]
mod macos_input_source;
pub mod paint_host;
mod presentation;
mod presentation_feedback;
pub mod thread_comm;
#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "winit and smithay-clipboard hand out Wayland objects only as raw pointers")]
mod wayland_guest;
#[cfg(target_os = "linux")]
mod wayland_toplevel_icon;
mod window_icon;
mod window_identity;

pub mod render_thread;

pub use romacs_renderer_wgpu::supports_graphical_face_attribute;

/// Shader-surface composition/validation (re-exported so the frontend can
/// naga-validate user WGSL on the Lisp thread without a renderer dependency).
pub mod shader_surface {
    pub use romacs_renderer_wgpu::shader_surface::*;
}

/// Native model view types.
pub mod model {
    pub use romacs_renderer_wgpu::model::ModelView;
}

pub(crate) use render_thread::frame_stats::FrameSchedSnapshot;

/// Read the current process-global frame-scheduling counters.
///
/// Safe to call from any thread — the counters are relaxed atomics — so the
/// diagnostics server can sample frame timing without touching the render
/// thread's state.
pub fn frame_metrics_snapshot() -> FrameSchedSnapshot {
    render_thread::frame_stats::snapshot()
}

/// The paints other processes (the browser among them) made that were
/// imported into their surfaces' textures and dropped since the process
/// started, (IMPORTED, DROPPED), from any thread.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[must_use]
pub fn browser_paint_counts() -> (u64, u64) {
    external_frames::paint_counts()
}

/// No other process paints a surface off Linux (`external_frames` imports
/// DMA-BUFs), so none was imported or dropped.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[must_use]
pub fn browser_paint_counts() -> (u64, u64) {
    (0, 0)
}

pub(crate) fn wgpu_instance_descriptor_with_display(
    display: winit::event_loop::OwnedDisplayHandle,
) -> wgpu::InstanceDescriptor {
    wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(display))
}

#[cfg(test)]
mod tests;

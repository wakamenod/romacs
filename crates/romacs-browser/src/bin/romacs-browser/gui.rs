//! A framed helper's start: the display it draws for, before CEF runs.
//!
//! The session's first request after the hello names the GPU's render node
//! and the formats it samples. The helper binds its Wayland endpoint for
//! them, points Chromium at it through the environment while no other
//! thread runs, serves it, and greets the display runtime on the frame
//! socket.

use std::os::unix::net::UnixStream;
#[cfg(target_os = "linux")]
use std::path::Path;

use romacs_browser::control::Receiver;
#[cfg(target_os = "linux")]
use romacs_browser::display::{self, DisplayEndpoint};
use romacs_browser::frames::Frames;
use romacs_browser_proto::Request;

use crate::ffi;

/// What a framed helper runs with.
pub struct Gui {
    /// Kept serving until the helper ends.
    #[cfg(target_os = "linux")]
    pub endpoint: DisplayEndpoint,
    /// macOS: no endpoint: Chromium draws on the Mac's own GPU.
    #[cfg(target_os = "macos")]
    pub endpoint: NoEndpoint,
    pub frames: Frames,
    /// Chromium's switches for the endpoint and the GPU.
    pub switches: Vec<String>,
}

/// Read the display from `receiver`, serve its endpoint, and adopt
/// `frames_fd`.
/// Call it before any thread of the helper's runs.
///
/// # Errors
/// A line for the session: `display-missing:` when the first request is no
/// display, else `display-failed:`.
#[cfg(target_os = "linux")]
pub fn start(frames_fd: i32, receiver: &mut Receiver) -> Result<Gui, String> {
    let Some(Request::Display { render_node, formats }) = receiver.next_request() else {
        return Err("display-missing: a helper with a frame socket needs the display before any other request".into());
    };
    let failed = |error: String| format!("display-failed: {error}");
    let node = display::render_node(render_node).map_err(failed)?;
    let bound = display::bind(render_node, &formats).map_err(failed)?;
    point_chromium_at(bound.socket());
    let endpoint = bound.serve().map_err(failed)?;
    let stream = ffi::adopt(frames_fd).map(UnixStream::from).map_err(|error| failed(format!("no frame socket at {frames_fd}: {error}")))?;
    let frames = Frames::new(stream).map_err(|error| failed(format!("greeting the display runtime: {error}")))?;
    Ok(Gui { endpoint, frames, switches: display::switches(&node) })
}

/// macOS: what stands for the endpoint, which a Mac does without.
#[cfg(target_os = "macos")]
pub struct NoEndpoint;

/// macOS: read the display (its render node and formats mean
/// nothing here: the helper paints pixels into shared memory) and adopt
/// `frames_fd`.
///
/// # Errors
/// As on Linux.
#[cfg(target_os = "macos")]
pub fn start(frames_fd: i32, receiver: &mut Receiver) -> Result<Gui, String> {
    let Some(Request::Display { .. }) = receiver.next_request() else {
        return Err("display-missing: a helper with a frame socket needs the display before any other request".into());
    };
    let failed = |error: String| format!("display-failed: {error}");
    let stream = ffi::adopt(frames_fd).map(UnixStream::from).map_err(|error| failed(format!("no frame socket at {frames_fd}: {error}")))?;
    let frames = Frames::new(stream).map_err(|error| failed(format!("greeting the display runtime: {error}")))?;
    Ok(Gui { endpoint: NoEndpoint, frames, switches: Vec::new() })
}

/// Have Chromium, and the processes it starts, connect to SOCKET and no
/// other Wayland display. The user's `XDG_RUNTIME_DIR`, session bus and
/// X display stay: Chromium's Ozone platform is Wayland, so it opens no
/// X connection to draw.
#[cfg(target_os = "linux")]
fn point_chromium_at(socket: &Path) {
    // SAFETY: UNSAFE(no crate sets the environment safely; it alone names Chromium's display)
    // The helper calls this before CEF starts and before it spawns any
    // thread that reads the environment: the endpoint's is not yet serving.
    unsafe {
        std::env::set_var("WAYLAND_DISPLAY", socket);
        std::env::remove_var("WAYLAND_SOCKET");
    }
}

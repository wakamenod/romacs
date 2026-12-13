//! The macOS application around Romacs's windows: its Dock icon.
//!
//! The Dock shows the application icon (`assets/macos-app-icon.svg`): the
//! window icon's mark on macOS's application icon tile.
//!
//! Run on the main thread, inside the event loop.
//!
//! The Dock icon's setter is unsafe in objc2-app-kit, and no crate in
//! `Cargo.lock` covers it safely; the site is fenced here, with its reason.

use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage};
use objc2_foundation::NSData;

use crate::window_icon::{RasterizedWindowIcon, decode_svg_icon};

const APP_ICON_SVG: &[u8] = include_bytes!("../assets/macos-app-icon.svg");
/// The Dock draws an icon up to 256 points: 512 pixels on a Retina screen.
const APP_ICON_SIZE: u32 = 512;

/// The application icon, rasterized for the Dock.
pub(crate) fn load_app_icon() -> Option<RasterizedWindowIcon> {
    decode_svg_icon(APP_ICON_SVG, APP_ICON_SIZE)
}

/// Show the application icon in the Dock: an application with no bundle
/// has none of its own.
pub(crate) fn set_dock_icon() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(png) = load_app_icon().and_then(|icon| icon.png()) else {
        tracing::warn!("Failed to rasterize the Dock icon");
        return;
    };
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(&png)) else {
        tracing::warn!("AppKit refused the Dock icon");
        return;
    };
    // SAFETY: the image is a live NSImage; AppKit may not take nil here,
    // and none is given.
    // UNSAFE(objc2-app-kit marks the setter unsafe for a nil image; no crate in Cargo.lock sets the Dock icon safely)
    #[expect(unsafe_code, reason = "the Dock icon, never nil")]
    unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
}

#[cfg(test)]
#[path = "tests/macos_app_icon_test.rs"]
mod tests;

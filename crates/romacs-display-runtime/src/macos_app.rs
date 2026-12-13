//! The macOS application around Romacs's windows: its Dock icon.
//!
//! Run on the main thread, inside the event loop.
//!
//! The Dock icon's setter is unsafe in objc2-app-kit, and no crate in
//! `Cargo.lock` covers it safely; the site is fenced here, with its reason.

use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage};
use objc2_foundation::NSData;

use crate::window_icon::RasterizedWindowIcon;

/// Show ICON in the Dock: an application with no bundle has none of its own.
pub(crate) fn set_dock_icon(icon: &RasterizedWindowIcon) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(png) = icon.png() else {
        tracing::warn!("Failed to encode the Dock icon");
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

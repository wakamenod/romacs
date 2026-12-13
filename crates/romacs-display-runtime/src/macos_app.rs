//! The macOS application around Romacs's windows: its Dock icon, and which
//! Command keys its menu takes.
//!
//! Winit makes the application menu (About, Services, Hide, Hide Others,
//! Quit) when AppKit finishes launching. A menu's key equivalent takes its
//! key before any window sees it, so while Command is not Emacs's super,
//! the Command keys go to Emacs instead: Command+Q is M-q when
//! `mac-command-modifier' is `meta', as GNU's NS port gives every Command
//! chord to Emacs unless Command is super (`performKeyEquivalent:`,
//! `src/nsterm.m`).
//!
//! The Dock shows the application icon (`assets/macos-app-icon.svg`): the
//! window icon's mark on macOS's application icon tile.
//!
//! Run on the main thread, inside the event loop.
//!
//! The Dock icon's setter is unsafe in objc2-app-kit, and no crate in
//! `Cargo.lock` covers it safely; the site is fenced here, with its reason.

use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage, NSMenu, NSMenuItem};
use objc2_foundation::{NSData, NSString};

use crate::window_icon::{RasterizedWindowIcon, decode_svg_icon};

const APP_ICON_SVG: &[u8] = include_bytes!("../assets/macos-app-icon.svg");
/// The Dock draws an icon up to 256 points: 512 pixels on a Retina screen.
const APP_ICON_SIZE: u32 = 512;

/// The application icon, rasterized for the Dock.
pub(crate) fn load_app_icon() -> Option<RasterizedWindowIcon> {
    decode_svg_icon(APP_ICON_SVG, APP_ICON_SIZE)
}

/// The menu items whose Command keys are Emacs's while Command is not
/// super, by their action: AppKit's Hide, Hide Others and Quit.
const MENU_KEY_ACTIONS: [&str; 3] = ["hide:", "hideOtherApplications:", "terminate:"];

/// The application menu's items, each with the key it had when Romacs
/// first saw it.
pub(crate) struct MenuKeys {
    items: Vec<(Retained<NSMenuItem>, Retained<NSString>)>,
    released: bool,
}

impl MenuKeys {
    /// The application menu's Hide, Hide Others and Quit, as winit made
    /// them; none before AppKit made the menu, or off the main thread.
    pub(crate) fn take() -> Self {
        let items = MainThreadMarker::new()
            .and_then(|mtm| NSApplication::sharedApplication(mtm).mainMenu())
            .map(|menu| keyed_items(&menu))
            .unwrap_or_default();
        Self { items, released: false }
    }

    /// Whether none was found: AppKit had made no menu yet.
    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The menu's keys go to Emacs (RELEASE) or back to the menu.
    pub(crate) fn release(&mut self, release: bool) {
        if self.released == release {
            return;
        }
        self.released = release;
        let none = NSString::new();
        for (item, key) in &self.items {
            item.setKeyEquivalent(if release { &none } else { key });
        }
    }
}

/// MENU's items, its submenus' too, that `MENU_KEY_ACTIONS` names, each
/// with its key.
fn keyed_items(menu: &NSMenu) -> Vec<(Retained<NSMenuItem>, Retained<NSString>)> {
    let mut found = Vec::new();
    for item in menu.itemArray().iter() {
        if let Some(submenu) = item.submenu() {
            found.extend(keyed_items(&submenu));
        }
        let named = item.action().is_some_and(|action| MENU_KEY_ACTIONS.contains(&action.name().to_str().unwrap_or("")));
        if named {
            let key = item.keyEquivalent();
            found.push((item, key));
        }
    }
    found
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

//! The macOS application around Romacs's windows: its Dock icon, which
//! Command keys its menu takes, and its answer to a request to quit.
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
//! The menu's Quit, the Dock's Quit and a logout all ask the application
//! delegate whether to quit; Romacs's delegate puts the question to Lisp
//! (`crate::app_quit`). Winit sets no delegate of its own.
//!
//! Run on the main thread, inside the event loop.
//!
//! The Dock icon's setter and the delegate's class are unsafe in objc2 and
//! objc2-app-kit, and no crate in `Cargo.lock` covers them safely; each
//! site is fenced here, with its reason.

use crossbeam_channel::Sender;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage, NSMenu, NSMenuItem};
use objc2_foundation::{NSData, NSString};

use crate::thread_comm::InputEvent;
use crate::window_icon::{RasterizedWindowIcon, decode_svg_icon};

pub(crate) use quit_delegate::QuitDelegate;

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

/// Make Romacs's delegate the application's, putting each request to quit
/// on INPUT for Lisp. The application holds its delegate weakly: the caller
/// keeps the one returned for as long as the event loop runs. None off the
/// main thread.
pub(crate) fn install_quit_delegate(input: Sender<InputEvent>) -> Option<Retained<QuitDelegate>> {
    let mtm = MainThreadMarker::new()?;
    let delegate = QuitDelegate::new(mtm, input);
    NSApplication::sharedApplication(mtm).setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    Some(delegate)
}

#[expect(unsafe_code, reason = "an Objective-C class: AppKit's application delegate")]
mod quit_delegate {
    use std::cell::Cell;

    use crossbeam_channel::Sender;
    use objc2::rc::Retained;
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2::runtime::{NSObject, NSObjectProtocol};
    use objc2_app_kit::{NSApplication, NSApplicationDelegate, NSApplicationTerminateReply};

    use crate::app_quit::{QuitAnswer, ask_lisp_to_quit};
    use crate::thread_comm::InputEvent;

    /// Where the delegate puts a request to quit, and whether AppKit waits
    /// on Lisp's answer to one.
    pub(crate) struct Ivars {
        input: Sender<InputEvent>,
        pending: Cell<bool>,
    }

    define_class!(
        // SAFETY: NSObject may be subclassed, and the class has no Drop.
        // UNSAFE(objc2 declares every Objective-C class through this unsafe attribute; no crate in Cargo.lock defines one safely)
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "RomacsQuitDelegate"]
        #[ivars = Ivars]
        pub(crate) struct QuitDelegate;

        // SAFETY: NSObjectProtocol asks nothing of its implementer.
        // UNSAFE(objc2 conforms a class to a protocol only through unsafe impl; no crate in Cargo.lock does so safely)
        unsafe impl NSObjectProtocol for QuitDelegate {}

        // SAFETY: the one method's signature is the protocol's.
        // UNSAFE(objc2 conforms a class to a protocol only through unsafe impl; no crate in Cargo.lock does so safely)
        unsafe impl NSApplicationDelegate for QuitDelegate {
            // SAFETY: `applicationShouldTerminate:` takes the application
            // and returns an NSApplicationTerminateReply, as declared.
            // UNSAFE(objc2 binds a method to its selector only through this unsafe attribute; no crate in Cargo.lock does so safely)
            #[unsafe(method(applicationShouldTerminate:))]
            fn should_terminate(&self, _sender: &NSApplication) -> NSApplicationTerminateReply {
                let ivars = self.ivars();
                match ask_lisp_to_quit(&ivars.input, ivars.pending.get()) {
                    QuitAnswer::Later => {
                        ivars.pending.set(true);
                        NSApplicationTerminateReply::TerminateLater
                    }
                    QuitAnswer::Cancel => NSApplicationTerminateReply::TerminateCancel,
                }
            }
        }
    );

    impl QuitDelegate {
        pub(super) fn new(mtm: MainThreadMarker, input: Sender<InputEvent>) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(Ivars { input, pending: Cell::new(false) });
            // SAFETY: NSObject's `init` takes nothing and returns the object.
            // UNSAFE(objc2 sends `init` to a superclass only through msg_send; no crate in Cargo.lock does so safely)
            unsafe { msg_send![super(this), init] }
        }

        /// Whether AppKit waits on Lisp's answer to a request to quit.
        pub(crate) fn waits(&self) -> bool {
            self.ivars().pending.get()
        }

        /// Lisp ended the request AppKit waits on without ending the
        /// session: refuse it, so a logout stops. Nothing when none waits.
        pub(crate) fn decline(&self) {
            if self.ivars().pending.replace(false) {
                NSApplication::sharedApplication(self.mtm()).replyToApplicationShouldTerminate(false);
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/macos_app_icon_test.rs"]
mod tests;

//! The input method for a buffer that composes its text itself
//! (`romacs_display_protocol::surface_ime`): while the evaluator says the
//! selected buffer does, each preedit and commit goes to it as an
//! `InputEvent::SurfaceIme` instead of the display's own preedit and keys,
//! and the input method's candidate window stands at the buffer's anchor.
//!
//! A composition ends once: when the route leaves the buffer that holds
//! one (another buffer composes, or the display does), the buffer keeps
//! the text it was shown (Lisp finishes it), and the OS's input method
//! drops its own copy, so it never commits it again elsewhere.

use romacs_display_protocol::surface_ime::{SurfaceIme, SurfaceImeEvent, SurfaceImeStep, char_selection};
use winit::event::Ime;

use super::RenderApp;
use super::cursor::CursorTarget;
use crate::thread_comm::InputEvent;

/// Where the input method's steps go: to the buffer that composes itself
/// (`wish`), or to the display's own preedit (None).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SurfaceImeRoute {
    wish: Option<SurfaceIme>,
    /// The buffer was handed a composition it has not seen end.
    open: bool,
}

impl SurfaceImeRoute {
    /// The buffer's wish, when it knows where its composition stands.
    pub(super) fn anchored(&self) -> Option<SurfaceIme> {
        self.wish.filter(|wish| wish.anchor.is_some())
    }
}

/// IME's step as the buffer reads it; None for what the display keeps
/// (enabling, disabling, surrounding text).
fn step(ime: &Ime) -> Option<SurfaceImeEvent> {
    match ime {
        Ime::Preedit(text, selection) => Some(SurfaceImeEvent::Preedit { text: text.clone(), selection: char_selection(text, *selection) }),
        Ime::Commit(text) => Some(SurfaceImeEvent::Commit(text.clone())),
        Ime::Enabled | Ime::Disabled | Ime::DeleteSurrounding { .. } => None,
    }
}

/// Whether EVENT leaves a composition open: a preedit with text.
fn opens(event: &SurfaceImeEvent) -> bool {
    matches!(event, SurfaceImeEvent::Preedit { text, .. } if !text.is_empty())
}

/// Make the OS's input method drop the composition it holds, without
/// committing it: `AppKit`'s input context discards its marked text, and
/// winit's view (`unmarkText`) its own, reporting an empty preedit.
#[cfg(target_os = "macos")]
fn drop_os_composition() {
    use objc2_app_kit::{NSTextInputClient, NSTextInputContext};
    let Some(mtm) = objc2::MainThreadMarker::new() else { return };
    if let Some(context) = NSTextInputContext::currentInputContext(mtm) {
        context.client().unmarkText();
    }
}

/// Elsewhere the composing buffer is not the default (the
/// `romacs-browser-ime-in-page` option), and winit offers no reset that
/// drops a composition without committing it; nothing is done.
#[cfg(not(target_os = "macos"))]
fn drop_os_composition() {}

impl RenderApp {
    /// Hand IME to the buffer that composes itself, if one does: whether
    /// it took it. An empty preedit with no composition open is dropped.
    pub(super) fn route_surface_ime(&mut self, ime: &Ime) -> bool {
        let Some(wish) = self.surface_ime.wish else { return false };
        let Some(event) = step(ime) else { return false };
        let was_open = std::mem::replace(&mut self.surface_ime.open, opens(&event));
        if !was_open && matches!(&event, SurfaceImeEvent::Preedit { .. }) && !self.surface_ime.open {
            return true;
        }
        self.place_surface_ime(wish);
        let event = self.comms.prepared_input(InputEvent::SurfaceIme(SurfaceImeStep { owner: wish.owner, event }));
        self.send_after_pointer(event);
        true
    }

    /// The evaluator's word on the selected buffer: it composes itself
    /// (WISH), or not (None), when the next frame puts the input method
    /// back at the cursor. A composition open in another buffer is
    /// dropped from the OS's input method: that buffer keeps its text.
    pub(super) fn set_surface_ime(&mut self, wish: Option<SurfaceIme>) {
        let before = std::mem::replace(&mut self.surface_ime.wish, wish);
        if before.map(|w| w.owner) != wish.map(|w| w.owner) && std::mem::take(&mut self.surface_ime.open) {
            romacs_browser_proto::trace::note("surface-ime: route left an open composition; dropped from the input method");
            drop_os_composition();
        }
        if let Some(wish) = wish {
            if let Some(window) = self.frame_windows.primary_window_mut() {
                window.render.clear_ime_preedit();
            }
            self.place_surface_ime(wish);
        }
    }

    /// Put the input method's candidate window at WISH's anchor, once the
    /// buffer knows where its composition stands. The anchor is in WISH's
    /// frame's units; the primary window shows every frame, a child frame
    /// at its offset.
    pub(super) fn place_surface_ime(&mut self, wish: SurfaceIme) {
        let Some(anchor) = wish.anchor else { return };
        let Some(window) = self.frame_windows.primary_window_mut() else { return };
        let frame = if wish.frame == 0 { window.render.emacs_frame_id } else { wish.frame };
        let target = CursorTarget::new(0, (anchor.x, anchor.y, anchor.width, anchor.height), frame);
        let area = Self::ime_cursor_area_for_window_target(window, &target);
        window.update_ime_cursor_area(area);
    }
}

#[cfg(test)]
mod tests {
    use super::{SurfaceImeEvent, opens};

    #[test]
    fn only_a_preedit_with_text_leaves_a_composition_open() {
        assert!(opens(&SurfaceImeEvent::Preedit { text: "にほん".into(), selection: None }));
        assert!(!opens(&SurfaceImeEvent::Preedit { text: String::new(), selection: None }));
        assert!(!opens(&SurfaceImeEvent::Commit("日本".into())));
    }
}

//! The platform's request to quit the application, put to Lisp.
//!
//! macOS asks an application to quit from its menu's Quit (Command+Q), the
//! Dock's Quit, and a logout, restart or shutdown. Romacs answers that it
//! will say later (`NSTerminateLater`) and queues the event `ns-power-off`,
//! which ns-win.el binds to `save-buffers-kill-emacs` and Romacs's Lisp to
//! the command that runs it (`romacs-macos-power-off`): Lisp offers to
//! save, runs `kill-emacs-query-functions` and `kill-emacs-hook`, and ends
//! the session; or it stays, and tells the display so
//! (`PaintSender::decline_quit`), which refuses the request, and a logout
//! stops. `AppKit` waits for the answer in a loop of its own, which the event
//! loop cannot return through: a session that ends meanwhile ends from
//! inside it, through its own end (`PaintHost::run`), and the process's
//! exit lets a waiting logout go on. `kill-emacs` ends the event loop
//! without asking `AppKit` to quit, so Lisp's own quit never comes back this
//! way.

use crossbeam_channel::{Sender, TrySendError};

use crate::host_types::FrontendKey;
use crate::thread_comm::InputEvent;

/// The event a request to quit is to Lisp, as GNU's NS port names it.
pub(crate) const QUIT_EVENT: &str = "ns-power-off";

/// What the application answers a request to quit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuitAnswer {
    /// Lisp has the request: the application answers once Lisp has, by
    /// ending the session or declining.
    Later,
    /// The application stays: Lisp is still deciding an earlier request,
    /// or there was no room to ask, and the user asks again.
    Cancel,
}

/// The request to quit as a key event: pressed, with no modifier and no
/// frame of its own.
pub(crate) fn quit_event() -> InputEvent {
    InputEvent::Key { key: FrontendKey::Event(QUIT_EVENT), modifiers: 0, pressed: true, emacs_frame_id: 0 }
}

/// Queue a request to quit on INPUT, unless Lisp is deciding one already
/// (PENDING), and say what to answer. A full queue drops it without
/// waiting, as `AppKit`'s thread must not block on a busy evaluator. With no
/// evaluator left to read it the session is ending on its own, through its
/// own exit: the answer waits for that end too.
pub(crate) fn ask_lisp_to_quit(input: &Sender<InputEvent>, pending: bool) -> QuitAnswer {
    if pending {
        return QuitAnswer::Cancel;
    }
    match input.try_send(quit_event()) {
        Ok(()) | Err(TrySendError::Disconnected(_)) => QuitAnswer::Later,
        Err(TrySendError::Full(_)) => {
            tracing::warn!("The input queue is full: the request to quit is dropped");
            QuitAnswer::Cancel
        }
    }
}

#[cfg(test)]
#[path = "tests/app_quit_test.rs"]
mod tests;

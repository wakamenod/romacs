//! macOS: feed the primary window the IME events a real input method
//! would, from the file `ROMACS_IME_FEED` names, so a composition can be
//! tried from a script, without the OS's input. Each line, tab-separated:
//! `enabled`, `disabled`, `preedit TEXT [START END]` (byte offsets; a bare
//! `preedit` is the cancel winit reports), `commit TEXT`.

use winit::event::{Ime, WindowEvent};
use winit::event_loop::ActiveEventLoop;

use super::RenderApp;

fn parse(line: &str) -> Option<Ime> {
    let mut fields = line.split('\t');
    match fields.next()? {
        "enabled" => Some(Ime::Enabled),
        "disabled" => Some(Ime::Disabled),
        "commit" => Some(Ime::Commit(fields.next().unwrap_or_default().to_string())),
        "preedit" => {
            let text = fields.next().unwrap_or_default().to_string();
            let start = fields.next().and_then(|f| f.parse().ok());
            let end = fields.next().and_then(|f| f.parse().ok());
            let range = if text.is_empty() { None } else { Some((start.unwrap_or(text.len()), end.unwrap_or(text.len()))) };
            Some(Ime::Preedit(text, range))
        }
        _ => None,
    }
}

impl RenderApp {
    /// Feed the lines of the feed file, if it is there, then remove it.
    pub(super) fn ime_feed(&mut self, event_loop: &dyn ActiveEventLoop) {
        static FEED: std::sync::OnceLock<Option<std::ffi::OsString>> = std::sync::OnceLock::new();
        // HOST(std::env::var_os, pure): the file a script feeds input through, named once.
        let Some(path) = FEED.get_or_init(|| std::env::var_os("ROMACS_IME_FEED")) else { return };
        // HOST(std::fs::read_to_string, take): the script's lines, read without waiting.
        let Ok(text) = std::fs::read_to_string(path) else { return };
        // HOST(std::fs::remove_file, take): the lines are consumed, so each is fed once.
        let _ = std::fs::remove_file(path);
        let Some(id) = self.frame_windows.primary_window().and_then(|ws| ws.window()).map(|w| w.id()) else { return };
        for line in text.lines() {
            let Some(ime) = parse(line) else { continue };
            romacs_browser_proto::trace::note(&format!("inject {}", line.replace('\t', " ")));
            self.handle_window_event(event_loop, id, WindowEvent::Ime(ime));
            let area = self.frame_windows.primary_window().and_then(super::frame_windows::GuiFrameWindowState::last_ime_cursor_area);
            romacs_browser_proto::trace::note(&format!("ime-area {area:?}"));
        }
    }
}

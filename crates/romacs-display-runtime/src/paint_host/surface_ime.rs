//! What Lisp tells the display about a buffer that composes the input
//! method's text itself, as a browser page does.

use romacs_display_protocol::surface_ime::SurfaceIme;

use super::PaintSender;
use crate::thread_comm::{ConfigCommand, RenderCommand};

impl PaintSender {
    /// Whether the selected buffer composes the input method's text itself
    /// (Some, with where its composition stands): the display then draws
    /// no preedit and sends each step as an `InputEvent::SurfaceIme`.
    ///
    /// # Errors
    /// The render thread is gone.
    pub fn set_surface_ime(&self, wish: Option<SurfaceIme>) -> Result<(), String> {
        romacs_display_protocol::call_count::count("sender.set_surface_ime");
        let result = self.commands
            .send(RenderCommand::Config(ConfigCommand::SurfaceIme(wish)))
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }
}

//! UI overlay, animation, and effect render commands.

use super::RenderApp;
use crate::thread_comm::ConfigCommand;

impl RenderApp {
    pub(super) fn handle_config(&mut self, cmd: ConfigCommand) {
        match cmd {
            ConfigCommand::SetVisualConfig(config) => {
                self.requested_visual_config = config;
                self.apply_requested_visual_config();
                self.frame_windows.mark_top_level_dirty();
            }
            ConfigCommand::KeyEdges(on) => self.key_edges = on,
            ConfigCommand::Pointer(command) => self.handle_pointer_command(command),
            ConfigCommand::SurfaceIme(wish) => self.set_surface_ime(wish),
            #[cfg(target_os = "macos")]
            ConfigCommand::ModifierPolicy(policies) => self.set_modifier_policy(policies),
            #[cfg(target_os = "macos")]
            ConfigCommand::DeclineQuit => self.decline_quit(),
            #[cfg(target_os = "macos")]
            ConfigCommand::InputSource { query, request } => self.answer_input_source(&query, request),
        }
    }
}

#[cfg(target_os = "macos")]
impl RenderApp {
    /// Lisp ended the platform's request to quit without ending the
    /// session: AppKit's waiting `terminate:` is refused.
    fn decline_quit(&self) {
        if let Some(delegate) = &self.quit_delegate {
            delegate.decline();
        }
    }

    /// Answer Lisp's QUERY about the input sources as REQUEST's reply,
    /// after telling the source a selection left selected. Off the main
    /// thread, where TIS is never asked, the answer is none.
    fn answer_input_source(&self, query: &romacs_display_protocol::input_source::InputSourceRequest, request: u64) {
        use crate::thread_comm::{Fact, Reply};
        let answer = match objc2::MainThreadMarker::new() {
            Some(on_main) => {
                let answer = crate::macos_input_source::answer(on_main, query);
                if query.selects() {
                    self.comms.tell(Fact::InputSource(crate::macos_input_source::selected(on_main)));
                }
                answer
            }
            None => query.no_answer(),
        };
        self.comms.tell(Fact::Reply { request, reply: Reply::InputSource(answer) });
    }
}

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
            #[cfg(target_os = "macos")]
            ConfigCommand::ModifierPolicy(policies) => self.set_modifier_policy(policies),
            #[cfg(target_os = "macos")]
            ConfigCommand::DeclineQuit => self.decline_quit(),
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
}

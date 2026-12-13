//! What Lisp tells macOS's application through the sender: the modifier
//! keys of a Mac keyboard. Other platforms have none, and say so.

use romacs_display_protocol::modifier_policy::ModifierPolicies;

use super::PaintSender;
#[cfg(target_os = "macos")]
use crate::thread_comm::{ConfigCommand, RenderCommand};

impl PaintSender {
    /// What each modifier key of a Mac keyboard is to Emacs from now on
    /// (GNU's `ns-command-modifier` and kin), for each kind of event: the
    /// keys held cook by it, and an Option key it gives no modifier
    /// composes characters. True: the display honours it.
    ///
    /// # Errors
    /// The render thread is gone.
    #[cfg(target_os = "macos")]
    pub fn set_modifier_policy(&self, policies: ModifierPolicies) -> Result<bool, String> {
        romacs_display_protocol::call_count::count("sender.set_modifier_policy");
        let result = self.commands
            .send(RenderCommand::Config(ConfigCommand::ModifierPolicy(policies)))
            .map(|()| true)
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }

    /// Only macOS has a Mac keyboard: nothing is sent, and false says the
    /// display does not honour the policy.
    ///
    /// # Errors
    /// None here.
    #[cfg(not(target_os = "macos"))]
    pub fn set_modifier_policy(&self, policies: ModifierPolicies) -> Result<bool, String> {
        romacs_display_protocol::call_count::count("sender.set_modifier_policy");
        let _ = policies;
        Ok(false)
    }
}

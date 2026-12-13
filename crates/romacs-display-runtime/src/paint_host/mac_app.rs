//! What Lisp tells macOS's application through the sender: the modifier
//! keys of a Mac keyboard, Lisp's answer to the platform's request to
//! quit, and its requests about the keyboard input sources. Other
//! platforms have none of these, and say so.

use romacs_display_protocol::input_source::{InputSourceAnswer, InputSourceRequest};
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

    /// The platform's request to quit, which Lisp got as `ns-power-off`,
    /// ended without ending the session: on macOS, AppKit's pending
    /// `terminate:` is refused, so a logout that waits on it stops
    /// (`crate::app_quit`). True: the display, which asks Lisp whether to
    /// quit, took it.
    ///
    /// # Errors
    /// The render thread is gone.
    #[cfg(target_os = "macos")]
    pub fn decline_quit(&self) -> Result<bool, String> {
        romacs_display_protocol::call_count::count("sender.decline_quit");
        let result = self.commands
            .send(RenderCommand::Config(ConfigCommand::DeclineQuit))
            .map(|()| true)
            .map_err(|error| error.to_string());
        self.proxy.wake_up();
        result
    }

    /// No other platform asks Lisp whether to quit: false.
    ///
    /// # Errors
    /// None here.
    #[cfg(not(target_os = "macos"))]
    pub fn decline_quit(&self) -> Result<bool, String> {
        romacs_display_protocol::call_count::count("sender.decline_quit");
        Ok(false)
    }

    /// QUERY's answer from macOS's keyboard input sources. A read of the
    /// selected source is answered from the one the display last told,
    /// without waiting; the rest the main thread reads and selects
    /// (`crate::macos_input_source`), and the evaluator waits for it, for
    /// at most a second.
    ///
    /// # Errors
    /// The render thread is gone, or did not answer in time.
    #[cfg(target_os = "macos")]
    pub fn input_source(&self, query: InputSourceRequest) -> Result<Option<InputSourceAnswer>, String> {
        if let Some(kept) = query.kept_answer(self.facts.input_source().as_ref()) {
            romacs_display_protocol::call_count::count("sender.selected_input_source");
            return Ok(Some(kept));
        }
        romacs_display_protocol::call_count::count("sender.input_source");
        self.request_reply(
            "input source",
            |_expires_at, request| RenderCommand::Config(ConfigCommand::InputSource { query, request }),
            |reply| match reply {
                crate::thread_comm::Reply::InputSource(answer) => Ok(Some(answer)),
                other => Err(format!("input source request answered {other:?}")),
            },
        )
    }

    /// Only macOS has input sources Romacs reads: no answer.
    ///
    /// # Errors
    /// None here.
    #[cfg(not(target_os = "macos"))]
    #[expect(clippy::needless_pass_by_value, reason = "macOS's twin sends QUERY to the main thread")]
    pub fn input_source(&self, query: InputSourceRequest) -> Result<Option<InputSourceAnswer>, String> {
        romacs_display_protocol::call_count::count("sender.input_source");
        let _ = query;
        Ok(None)
    }
}

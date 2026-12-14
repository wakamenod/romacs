//! Owned native transport payloads, independent of evaluator values.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrontendKey {
    Character(char),
    Keysym(u32),
    /// An event the platform sends that no key makes, by the name the
    /// keymaps bind: `ns-power-off`, macOS's request to quit
    /// (`crate::app_quit`).
    Event(&'static str),
}

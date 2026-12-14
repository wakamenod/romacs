//! The system this build is for, as GNU's configure names it: the values
//! of `system-type` (emacs.c:3500) and `system-configuration`
//! (emacs.c:3517), which packages branch on.

/// `system-type`: `darwin` on macOS, `gnu/linux` elsewhere.
pub(crate) const SYSTEM_TYPE: &str = if cfg!(target_os = "macos") { "darwin" } else { "gnu/linux" };

/// `EMACS_CONFIGURATION`: this host's triple in `config.guess`'s spelling.
pub(crate) const CONFIGURATION: &str = if cfg!(target_os = "macos") {
    if cfg!(target_arch = "x86_64") { "x86_64-apple-darwin" } else { "aarch64-apple-darwin" }
} else if cfg!(target_arch = "x86_64") {
    "x86_64-pc-linux-gnu"
} else if cfg!(target_arch = "aarch64") {
    "aarch64-unknown-linux-gnu"
} else {
    "unknown-unknown-linux-gnu"
};

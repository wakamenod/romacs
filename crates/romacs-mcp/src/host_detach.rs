//! `romacs-agent-host --detach ARG...`: start the host again with ARGS in a
//! session of its own and return at once, as `setsid --fork` does. The host
//! outlives its starter, its terminal and its process group; it is how
//! Romacs starts a supervisor it does not run as a systemd unit, on Linux
//! and macOS alike (`romacs-agent--detached`).
//!
//! romacs-keeper detaches itself much the same way (`romacs_keeper::run`),
//! but that start is not this one: the keeper clears its environment,
//! moves to `/` and waits on a pipe until it listens, where the host keeps
//! the environment and directory its harness is to run in and its starter
//! waits for nothing, as with `setsid --fork`.

use std::process::{Command, Stdio};

/// How this run of the host was started.
pub(crate) enum Mode {
    /// To run here, as it was started.
    Run,
    /// To start itself again detached ([`detach`]) and return.
    Detach,
    /// By [`detach`]: to run in a session of its own ([`become_session`]).
    Detached,
}

/// The mode ARGS ask for, and ARGS without the flag that asks it.
pub(crate) fn mode(mut args: Vec<String>) -> (Mode, Vec<String>) {
    let mode = match args.first().map(String::as_str) {
        Some("--detach") => Mode::Detach,
        Some("--detached") => Mode::Detached,
        _ => return (Mode::Run, args),
    };
    args.remove(0);
    (mode, args)
}

/// Start this program again with `--detached` and ARGS, and return once
/// it is started, never waiting for it. Its standard streams are
/// `/dev/null`, not the starter's: a pipe the starter was given would end
/// with the Romacs that read it, and the host's next diagnostic would
/// then fail on it (and Rust's `eprintln!` panics on a write that fails).
pub(crate) fn detach(args: Vec<String>) -> Result<(), String> {
    let program = std::env::current_exe().map_err(|e| format!("own executable: {e}"))?;
    Command::new(program).arg("--detached").args(args)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .spawn().map(drop).map_err(|e| format!("cannot start a detached host: {e}"))
}

/// Lead a new session, with no controlling terminal. The process
/// [`detach`] started leads no process group, so this never fails.
pub(crate) fn become_session() { let _ = rustix::process::setsid(); }

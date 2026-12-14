//! The compile identity, which keys every artifact (`Config::identity`),
//! and whether a process can have one at all.
//!
//! A process compiles only while it can. One whose compile world cannot be
//! made (its store unusable) starts no compile process from then on, at a
//! load or in the background, and a load with no artifact reads source. A
//! compile process another started, which booted on its compile world
//! (`Config::compiler`) and restored none, starts none either: the one it
//! would start could restore none too, and would boot from source and
//! start another, a file further down the chain each time. A compile
//! process started by hand or by an install's compile stage boots on no
//! compile world: as a session's do, its loads' compiles make one. A process
//! whose compile process found no compile world (a failed build the world
//! store backs off from, a builder still running) starts none for a while
//! (`PAUSES`), then tries again. Each says why once, on standard error.
use super::{Configured, configured, store};
use crate::host;
use serde_json::{Value as Json, json};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// Why a process has no compile identity (`Config::identity`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoIdentity {
    /// No compile world yet, or one built from files since changed: a
    /// load compiles, whose compile process makes it, or reads source.
    Pending,
    /// No compile world can be made for this process, for the reason
    /// given (its store unusable, say): every load reads source.
    Unavailable(String),
}

/// The exit status of a compile process that has no compile world to key
/// its compile by: the process that started it, with no identity either,
/// pauses its compiles (`Configured::after_compile`).
pub const NO_COMPILE_WORLD_EXIT: i32 = 3;

/// How long a process starts no compile after its Nth compile process
/// that found no compile world, in seconds, the last for every one after:
/// as the world store backs off a failed build, whose retry a compile
/// process then asks for. Each try costs one boot from source.
const PAUSES: [u64; 3] = [60, 600, 3600];

/// Whether this process loads compiled Lisp with no compile identity to
/// key it by, asked now when nothing has asked it yet.
#[must_use]
pub fn no_compile_world() -> bool {
    configured().is_some_and(|configured| configured.identity().is_none())
}

/// What a process knows of its compile identity.
pub(super) struct Identity {
    // CELL(Plain)
    known: OnceLock<String>,
    /// Why none can be had, once that is known (`Configured::give_up`).
    // CELL(Plain)
    unavailable: OnceLock<String>,
    /// How many compile processes found no compile world, and until when
    /// no compile starts (`Configured::after_compile`).
    // CELL(Plain)
    paused: Mutex<(usize, Option<std::time::Instant>)>,
    /// Set once this process said why it compiles nothing (`say_off`).
    // CELL(Plain)
    told: OnceLock<()>,
}

impl Identity {
    /// Nothing known yet.
    pub(super) fn new() -> Identity {
        Identity { known: OnceLock::new(), unavailable: OnceLock::new(),
                   paused: Mutex::new((0, None)), told: OnceLock::new() }
    }

    /// The identity, once made.
    pub(super) fn known(&self) -> Option<&str> {
        self.known.get().map(String::as_str)
    }

    /// Why no identity can be had, once that is known.
    pub(super) fn unavailable(&self) -> Option<&str> {
        self.unavailable.get().map(String::as_str)
    }

    /// Whether no compile starts now, after a compile that found no world.
    pub(super) fn paused(&self) -> bool {
        self.paused.lock().unwrap_or_else(PoisonError::into_inner).1.is_some_and(|until| host::monotonic() < until)
    }

    /// Pause compiles after one more compile process found no compile
    /// world: the pause, in seconds.
    pub(super) fn pause(&self) -> u64 {
        let mut paused = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
        let seconds = PAUSES[paused.0.min(PAUSES.len() - 1)];
        *paused = (paused.0 + 1, Some(host::monotonic() + Duration::from_secs(seconds)));
        seconds
    }
}

impl Configured {
    /// The compile identity, asked of the embedder while pending: None
    /// while it is, or once none can be had (`give_up`).
    pub(super) fn identity(&self) -> Option<&str> {
        if let Some(identity) = self.identity.known() {
            return Some(identity);
        }
        if self.identity.unavailable().is_some() {
            return None;
        }
        match (self.config.identity)() {
            Ok(identity) => Some(self.identity.known.get_or_init(|| identity)),
            Err(NoIdentity::Pending) => None,
            Err(NoIdentity::Unavailable(why)) => {
                self.give_up(why);
                None
            }
        }
    }

    /// Whether this process starts no compile process again: none can be
    /// had here (`give_up`), or it is a compile process another started
    /// (`nested`) with none: it restored its compile world as it booted
    /// (`Config::compiler`), or could not, so an identity still pending is
    /// none for good.
    pub(super) fn stopped(&self) -> bool {
        self.identity.known().is_none() && (self.nested || self.identity.unavailable().is_some())
    }

    /// Whether a load that missed may start a compile process now: once an
    /// identity is known, or while it is pending, outside a compile process
    /// another started and a pause (`after_compile`). Asks nothing of the
    /// embedder: the load asked already (`stored`).
    pub(super) fn may_compile(&self) -> bool {
        self.identity.known().is_some() || !(self.stopped() || self.identity.paused())
    }

    /// After a compile process ended with STATUS, None when it was killed
    /// at its deadline: one that found no compile world, while this process
    /// has no identity either, pauses compiles (`PAUSES`), as the world
    /// store backs off the build that failed. Any other end leaves the
    /// identity pending and compiles going: a compile killed (at its
    /// deadline, by its user, out of memory), or one whose world went stale
    /// meanwhile (a Lisp file it read edited), says nothing of the world.
    pub(super) fn after_compile(&self, status: Option<std::process::ExitStatus>) {
        if status.and_then(|status| status.code()) == Some(NO_COMPILE_WORLD_EXIT) && self.identity().is_none() {
            let seconds = self.identity.pause();
            let log = store::generation(&self.config.store).join("compile.log");
            let why = format!("a compile found no compile world (its log is {})", log.display());
            self.say_off(json!({"off": why, "retry_in": seconds}));
        }
    }

    /// No compile identity can be had in this process, for WHY: it starts
    /// no compile process from now on, and says so (`say_off`).
    fn give_up(&self, why: String) {
        if self.identity.unavailable.set(why).is_ok() && let Some(why) = self.identity.unavailable() {
            self.say_off(json!({"off": why}));
        }
    }

    /// Say NOTICE, why this process compiles nothing, with its store: once,
    /// and only if it compiles at all (a worker VM, which reads the store
    /// only, says nothing).
    fn say_off(&self, mut notice: Json) {
        if !self.config.compiler.is_empty() && self.identity.told.set(()).is_ok() {
            notice["store"] = json!(self.config.store);
            host::event_line("romacs-compiled-lisp", &notice);
        }
    }
}

//! The quit wake pipes: one per quit signal a host shares, which the host's
//! input thread writes a byte to when it counts a C-g for a busy evaluator
//! (`QuitSignal::interrupt`), and which that signal's quittable waits poll
//! beside their own descriptors, as a worker's waits poll its isolate wake
//! pipe. The quit word's flags, not the bytes, say what happened.
//!
//! The pipes are kept here by their signal's key, not in the signal: a
//! `QuitSignal` goes into world images, which hold no descriptor. Each
//! signal's own pipe keeps a wait of one VM from draining a press meant for
//! another's. A forked worker inherits them and never polls them (its waits
//! poll its own isolate wake pipe).
use rustix::io::Errno;
use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Each quit signal's pipe, by the signal's key.
static PIPES: Mutex<BTreeMap<usize, Arc<QuitWake>>> = Mutex::new(BTreeMap::new());

/// A quit wake pipe: closed when its signal forgets it and no wait holds it.
#[derive(Debug)]
pub struct QuitWake {
    read: OwnedFd,
    write: OwnedFd,
}

impl QuitWake {
    /// The read end, for a wait to poll while it holds this.
    // HOST(pure): the pipe's descriptor number
    #[must_use]
    pub fn fd(&self) -> RawFd {
        self.read.as_raw_fd()
    }

    /// Wake the wait polling this: one byte, never blocking the caller, the
    /// input thread. A full pipe has woken the wait already, so EAGAIN is
    /// dropped.
    // HOST(escape, internal): a byte to the process's own wake pipe
    pub fn wake(&self) {
        while rustix::io::write(&self.write, &[0]) == Err(Errno::INTR) {}
    }

    /// Empty the pipe: what woke a wait is in the quit word.
    // HOST(take): empties the wake pipe: consumed host input
    pub fn drain(&self) {
        let mut bytes = [0u8; 64];
        loop {
            match rustix::io::read(&self.read, &mut bytes) {
                Ok(n) if n > 0 => {}
                Err(Errno::INTR) => {}
                _ => return,
            }
        }
    }
}

fn pipes() -> MutexGuard<'static, BTreeMap<usize, Arc<QuitWake>>> {
    PIPES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The pipe of the signal KEY names, made at the first ask; None when it
/// cannot be made, or in a world build, which makes no descriptor: a wait
/// then looks at the quit word in slices.
// HOST(acquisition, internal): a nonblocking pipe that never leaves the process
pub fn quit_wake(key: usize) -> Option<Arc<QuitWake>> {
    let mut pipes = pipes();
    if let Some(wake) = pipes.get(&key) {
        return Some(wake.clone());
    }
    if super::record::capturing() {
        return None;
    }
    let (read, write) = super::platform::pipe(true).ok()?;
    Some(pipes.entry(key).or_insert_with(|| Arc::new(QuitWake { read, write })).clone())
}

/// The pipe of the signal KEY names, if a wait made it.
// HOST(pure): a lookup of the pipes made
#[must_use]
pub fn made_quit_wake(key: usize) -> Option<Arc<QuitWake>> {
    pipes().get(&key).cloned()
}

/// The signal KEY names is gone: its pipe closes once no wait holds it.
// HOST(pure): drops the process's own pipe, which nothing outside it reads
pub fn forget_quit_wake(key: usize) {
    pipes().remove(&key);
}

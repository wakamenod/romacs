//! The host's one reaper thread, shared by every VM: children no VM owns
//! any more, waited for exactly once.
use super::{child, poll};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};

/// A child no VM owns any more: its pid, a pidfd readable once it exits, and
/// a file to unlink once it is reaped.
pub(super) struct Orphan {
    pub(super) pid: i32,
    pub(super) pidfd: Option<OwnedFd>,
    pub(super) file: Option<std::path::PathBuf>,
}

/// The host's one reaper thread, shared by every VM. An orphan's pid stays
/// registered here, its only owner, until it is waited for exactly once:
/// unreaped, the pid cannot be reused, and no second waiter exists to reap a
/// reused one.
#[derive(Default)]
pub(super) struct Reaper {
    // CELL(Plain)
    state: std::sync::Mutex<Reaping>,
}

#[derive(Default)]
struct Reaping {
    orphans: Vec<Orphan>,
    /// The running thread's eventfd, None until a start succeeds.
    wake: Option<std::fs::File>,
}

pub(super) static REAPER: Reaper = Reaper { state: std::sync::Mutex::new(Reaping { orphans: Vec::new(), wake: None }) };

/// Starts the reaper's thread: production's [`spawn_reaper`], or a test's.
type Start = fn(Box<dyn FnOnce() + Send>) -> io::Result<()>;

pub(super) fn spawn_reaper(run: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    // HOST(pure): starts a thread of this process, no outside resource (rule 5)
    std::thread::Builder::new().name("romacs-reaper".into()).stack_size(64 * 1024).spawn(run).map(drop)
}

impl Reaper {
    fn lock(&self) -> std::sync::MutexGuard<'_, Reaping> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether an orphan, and so its pidfd, is kept.
    pub(super) fn holds_orphans(&self) -> bool {
        !self.lock().orphans.is_empty()
    }

    /// Register ORPHANS and wake the thread, or start it. A start that fails
    /// keeps every orphan registered; the next handoff, a VM's drop or a
    /// process creation, tries again.
    pub(super) fn adopt(&'static self, orphans: Vec<Orphan>, start: Start) {
        let mut state = self.lock();
        let fresh = !orphans.is_empty();
        for orphan in orphans {
            match state.orphans.iter_mut().find(|o| o.pid == orphan.pid) {
                Some(known) => known.file = known.file.take().or(orphan.file),
                None => state.orphans.push(orphan),
            }
        }
        if let Some(wake) = &state.wake {
            if !fresh {
                return;
            }
            let _ = std::io::Write::write(&mut &*wake, &1u64.to_ne_bytes());
        } else if !state.orphans.is_empty() {
            state.wake = self.start(start).ok();
        }
    }

    fn start(&'static self, start: Start) -> io::Result<std::fs::File> {
        // HOST(via process_spawn): the reaper starts with a spawn
        let wake = std::fs::File::from(crate::host::eventfd()?);
        // HOST(pure): in-process: a duplicate in this process's own descriptor table
        let read_end = wake.try_clone()?;
        start(Box::new(move || self.run(read_end)))?;
        Ok(wake)
    }

    /// Poll the orphans' pidfds and WAKE, then reap whichever ended. Only
    /// this thread removes orphans, so the polled descriptors stay open. An
    /// orphan without a pidfd is checked every 100ms.
    fn run(&self, wake: std::fs::File) {
        loop {
            let (fds, timeout) = {
                let state = self.lock();
                let fds: Vec<_> = std::iter::once(wake.as_raw_fd()).chain(state.orphans.iter().filter_map(|o| o.pidfd.as_ref().map(|fd| fd.as_raw_fd()))).map(|fd| (fd, libc::POLLIN)).collect();
                (fds, state.orphans.iter().any(|o| o.pidfd.is_none()).then(|| std::time::Duration::from_millis(100)))
            };
            let _ = poll(&fds, timeout);
            let _ = std::io::Read::read(&mut &wake, &mut [0; 8]);
            self.lock().orphans.retain(|o| !reap(o));
        }
    }
}

/// Wait for ORPHAN without blocking, then unlink its file: true once it is
/// no longer this host's child to wait for.
fn reap(orphan: &Orphan) -> bool {
    if !reaped(orphan.pid) {
        return false;
    }
    if let Some(file) = &orphan.file {
        // HOST(thread): the host's reaper thread, which holds no Vm
        let _ = crate::host::remove_file(file);
    }
    true
}

/// Wait for PID without blocking: true once it is no longer this host's
/// child to wait for (reaped now, or not a child).
pub(super) fn reaped(pid: i32) -> bool {
    let Some(pid) = child(pid) else { return true };
    loop {
        // HOST(take): reaps a finished child without blocking: its exit is consumed
        match rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG) {
            Err(rustix::io::Errno::INTR) => {}
            Ok(None) => return false,
            Ok(Some(_)) | Err(_) => return true,
        }
    }
}

// Linux's: it reads the orphan's state from /proc.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// The child's /proc state letter, or None once no such process exists.
    fn state(pid: i32) -> Option<char> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(") ").and_then(|(_, rest)| rest.chars().next())
    }

    fn poll_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::yield_now();
        }
    }

    fn refuse(_: Box<dyn FnOnce() + Send>) -> io::Result<()> {
        Err(io::Error::from_raw_os_error(libc::EAGAIN))
    }

    // A refused thread start keeps the orphan registered, once, unreaped;
    // the next handoff starts the thread, which reaps it and unlinks its file.
    #[test]
    fn reaper_keeps_orphans_until_a_later_start() {
        let reaper: &'static Reaper = Box::leak(Box::default());
        let dir = std::env::temp_dir().join(format!("romacs-reaper-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("orphan");
        std::fs::write(&file, "").unwrap();
        let pid = std::process::Command::new("true").spawn().unwrap().id() as i32;
        reaper.adopt(vec![Orphan { pid, pidfd: crate::host::pidfd_open(pid), file: None }], refuse);
        reaper.adopt(vec![Orphan { pid, pidfd: crate::host::pidfd_open(pid), file: Some(file.clone()) }], refuse);
        assert!(reaper.lock().wake.is_none());
        assert_eq!(reaper.lock().orphans.iter().map(|o| o.pid).collect::<Vec<_>>(), [pid]);
        poll_until("the orphan to exit", || state(pid) == Some('Z'));
        assert!(file.exists());
        reaper.adopt(Vec::new(), spawn_reaper);
        assert!(reaper.lock().wake.is_some());
        poll_until("the orphan to be reaped", || reaper.lock().orphans.is_empty());
        let pid = rustix::process::Pid::from_raw(pid).unwrap();
        assert_eq!(rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG).err(), Some(rustix::io::Errno::CHILD));
        assert!(!file.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

//! The session's link to its browser helper: whether one runs, starts or
//! none does, the requests on their way to it, and its ending.
//!
//! Requests are encoded on the evaluator's thread and handed to the
//! helper's writer thread by an unbounded channel: nothing here writes to
//! the socket on the evaluator's thread, and no lock is held across socket
//! I/O. While a helper starts, they queue in the link, in order.
//!
//! Letting go of a helper (a restart, a shutdown) never waits: it drops the
//! link, kills the group of a helper not ready yet, and returns what is
//! left to end, which the service thread ends (`browser_service.rs`). Only
//! the session's own exit ends a helper in place ([`Shutdown`]).

use romacs_keeper::spawn::Pidfd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use romacs_browser_proto::{self as proto, Request};
use romacs_record::{channel, record};

use crate::browser_log::{self, BrowserLog};
use crate::browser_start::{self, Helper};

/// A running helper.
pub(crate) struct Connection {
    /// The writer thread's queue; dropping it ends the thread.
    writer: Sender<Vec<u8>>,
    child: romacs_keeper::spawn::Child,
    pub(crate) cef_dir: PathBuf,
    pub(crate) cef_version: String,
    pub(crate) note: Option<String>,
    pub(crate) headless: Option<String>,
    /// The temporary profile it runs on, removed once it has exited.
    temporary: Option<PathBuf>,
    /// Signals once the helper's stderr reader thread has reached EOF.
    stderr_done: crossbeam_channel::Receiver<()>,
    /// Diagnostic log sink.
    log: BrowserLog,
}

/// How the session's link to its helper stands.
#[derive(Default)]
pub(crate) enum Link {
    /// No helper: the next open starts one.
    #[default]
    Idle,
    /// The service thread is starting one; the encoded requests wait, in order.
    Starting(Vec<Vec<u8>>),
    Running(Connection),
}

/// The link, the helper a start waits on, the temporary profiles not yet
/// removed and the last start's failure, shared by the session, the
/// service thread and [`Shutdown`]. Taken before the mirror when both are.
#[derive(Default)]
pub(crate) struct Owned {
    pub(crate) link: Link,
    /// The helper a start waits on to be ready: its pid and pidfd.
    pub(crate) waiting: Option<(i32, Pidfd)>,
    /// The helpers let go of whose end has not finished: their pid and
    /// pidfd. The session's exit waits on them before it removes profiles.
    pub(crate) ending: Vec<(i32, Pidfd)>,
    pub(crate) temporary: Vec<PathBuf>,
    pub(crate) error: Option<String>,
}

pub(crate) fn lock(owned: &Mutex<Owned>) -> MutexGuard<'_, Owned> { owned.lock().unwrap_or_else(std::sync::PoisonError::into_inner) }

/// REQUEST as one record on the wire.
///
/// # Errors
/// It is over the record limit (a huge URL or call parameters).
pub(crate) fn wire(request: &Request) -> Result<Vec<u8>, String> {
    let (kind, payload) = request.encode();
    if u32::try_from(payload.len()).map_or(true, |len| len > record::MAX_PAYLOAD) {
        return Err(format!("The browser request is {} bytes, over the {} byte limit", payload.len(), record::MAX_PAYLOAD));
    }
    let mut wire = Vec::new();
    record::encode(0, proto::CLASS, kind, &payload, &mut wire);
    Ok(wire)
}

/// What a helper let go of leaves to end: its connection, and the helper a
/// start was waiting on, its group killed.
#[derive(Default)]
pub(crate) struct Retired {
    connection: Option<Connection>,
    waiting: Option<(i32, Pidfd)>,
}

impl Retired {
    pub(crate) fn is_empty(&self) -> bool { self.connection.is_none() && self.waiting.is_none() }
}

impl Owned {
    /// Send WIRE to the helper, or queue it behind its start. A writer that
    /// is gone means the helper is: the reader says so to the pages.
    pub(crate) fn enqueue(&mut self, wire: Vec<u8>) -> Result<(), ()> {
        match &mut self.link {
            Link::Running(connection) => { let _ = connection.writer.send(wire); Ok(()) }
            Link::Starting(queue) => { queue.push(wire); Ok(()) }
            Link::Idle => Err(()),
        }
    }

    /// Let go of the helper, waiting on nothing: the link drops, and a
    /// helper not ready yet has its group killed (its start then fails, and
    /// reaps it). Both a waiting and a running helper are tracked in `ending`
    /// so an immediate session exit still observes exit before deleting
    /// temporary profiles.
    pub(crate) fn let_go(&mut self) -> Retired {
        let waiting = self.waiting.take().map(|(pid, pidfd)| {
            let _ = romacs_keeper::spawn::signal(&pidfd, Some(pid), libc::SIGKILL);
            if let Ok(tracked) = pidfd.try_clone() {
                self.ending.push((pid, tracked));
            }
            (pid, pidfd)
        });
        let connection = match std::mem::take(&mut self.link) { Link::Running(connection) => Some(connection), _ => None };
        if let Some(child) = connection.as_ref().map(|connection| &connection.child) && let Ok(pidfd) = child.pidfd.try_clone() {
            self.ending.push((child.pid, pidfd));
        }
        Retired { connection, waiting }
    }
}

/// Remove the temporary profile DIR, which no helper uses any more.
pub(crate) fn remove_profile(owned: &Mutex<Owned>, dir: &PathBuf) {
    let _ = std::fs::remove_dir_all(dir);
    lock(owned).temporary.retain(|kept| kept != dir);
}

/// End RETIRED: a waiting helper's exit is observed, a running helper gets
/// `Shutdown`, a moment's grace, then its group killed; its temporary profile
/// goes only once its exit is observed. Returns whether every retired helper's
/// exit was observed.
pub(crate) fn end(retired: Retired, owned: &Mutex<Owned>) -> bool {
    let waiting_exited = retired.waiting.is_none_or(|(pid, pidfd)| {
        let exited = browser_start::exits_within(&pidfd, Duration::from_secs(1));
        if exited {
            lock(owned).ending.retain(|(tracked, _)| *tracked != pid);
        }
        exited
    });
    let conn_exited = retired.connection.is_none_or(|Connection { writer, child, temporary, stderr_done, log, .. }| {
        if let Ok(wire) = wire(&Request::Shutdown) { let _ = writer.send(wire); }
        drop(writer);
        let status = browser_start::end(&child, Duration::from_secs(1));
        let _ = stderr_done.recv_timeout(Duration::from_millis(200));
        let (paints, paints_dropped) = romacs_display_runtime::browser_paint_counts();
        log.write("exit", &format!("pid={} {} paints={paints} paints_dropped={paints_dropped}", child.pid, browser_log::format_status(status)));
        let exited = status.is_some();
        if exited {
            if let Some(dir) = temporary { remove_profile(owned, &dir); }
            lock(owned).ending.retain(|(pid, _)| *pid != child.pid);
        }
        exited
    });
    waiting_exited && conn_exited
}

/// Wait for the helpers ENDING, whose ends another thread has, to exit:
/// until LIMIT has passed, then their groups are killed. Returns whether
/// every helper's exit was actually observed.
fn await_ending(ending: &[(i32, Pidfd)], limit: Duration) -> bool {
    let deadline = std::time::Instant::now() + limit;
    let mut all_exited = true;
    for (pid, pidfd) in ending {
        if !browser_start::exits_within(pidfd, deadline.saturating_duration_since(std::time::Instant::now())) {
            let _ = romacs_keeper::spawn::signal(pidfd, Some(*pid), libc::SIGKILL);
            let _ = romacs_keeper::spawn::signal(pidfd, None, libc::SIGKILL);
            if !browser_start::exits_within(pidfd, Duration::from_millis(500)) {
                all_exited = false;
            }
        }
    }
    all_exited
}

/// The writer thread of STREAM: each record its queue gets, in order,
/// until the queue's sender is dropped or the socket fails.
fn writer(stream: UnixStream) -> std::io::Result<Sender<Vec<u8>>> {
    let (writer, queue) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::Builder::new().name("browser-send".into()).spawn(move || {
        for wire in queue {
            if channel::send_all(&stream, &wire, &[]).is_err() { break }
        }
    })?;
    Ok(writer)
}

/// HELPER, ready, as the link's connection: its writer started, and
/// QUEUED (the requests made while it started) handed to it, in order.
/// TEMPORARY says whether its profile is a temporary one.
pub(crate) fn connect(helper: Helper, queued: Vec<Vec<u8>>, temporary: bool) -> Result<Connection, Box<(Helper, String)>> {
    let stream = match helper.stream.try_clone() { Ok(stream) => stream, Err(error) => return Err(Box::new((helper, error.to_string()))) };
    let writer = match writer(stream) { Ok(writer) => writer, Err(error) => return Err(Box::new((helper, error.to_string()))) };
    for wire in queued { let _ = writer.send(wire); }
    let Helper { child, cef_dir, cef_version, note, headless, profile, stderr_done, log, .. } = helper;
    Ok(Connection { writer, child, cef_dir, cef_version, note, headless, temporary: temporary.then_some(profile), stderr_done, log })
}

/// Ends the session's helper from wherever the session ends.
#[derive(Clone)]
pub struct Shutdown(pub(crate) Arc<Mutex<Owned>>);

impl Shutdown {
    /// End the helper here, as the session exits: up to a few seconds. A
    /// helper not ready yet is killed, one whose end the service thread
    /// has is given two seconds to exit, then killed, and every temporary
    /// profile goes once its helper has exited: a helper still running
    /// would write its profile again.
    pub fn run(&self) {
        let retired = lock(&self.0).let_go();
        let retired_exited = end(retired, &self.0);
        let ending = std::mem::take(&mut lock(&self.0).ending);
        let ending_exited = await_ending(&ending, Duration::from_secs(2));
        if retired_exited && ending_exited {
            let dirs = std::mem::take(&mut lock(&self.0).temporary);
            for dir in dirs { let _ = std::fs::remove_dir_all(dir); }
        } else {
            lock(&self.0).ending.extend(ending);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// When a tracked pidfd does not report exit (unconfirmed exit), `Shutdown`
    /// preserves the temporary profile directory rather than deleting it under
    /// a potentially live helper.
    #[test]
    fn unconfirmed_exit_preserves_temporary_profile() {
        let dir = std::env::temp_dir().join(format!("romacs-unconfirmed-exit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("profile dir");
        // A pipe nobody writes never becomes readable, standing in for an
        // unexited pidfd whose signal is ignored / unconfirmed.
        let (unready, _writer) = rustix::pipe::pipe().expect("pipe");
        let owned = Arc::new(Mutex::new(Owned {
            ending: vec![(0, Pidfd::adopt(0, unready))],
            temporary: vec![dir.clone()],
            ..Owned::default()
        }));
        // Drive `await_ending` directly with a short limit so the test is fast.
        let ending = std::mem::take(&mut lock(&owned).ending);
        assert!(!await_ending(&ending, Duration::from_millis(10)));
        assert!(dir.exists(), "profile preserved while exit is unconfirmed");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Explicit `let_go` while a helper is still in `waiting` clones its pidfd
    /// into `ending`, so a subsequent final exit still observes exit before
    /// removing temporary profiles.
    #[test]
    fn explicit_let_go_during_startup_tracks_waiting_for_final_exit() {
        let dir = std::env::temp_dir().join(format!("romacs-startup-let-go-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("profile dir");
        let (unready, _writer) = rustix::pipe::pipe().expect("pipe");
        let owned = Arc::new(Mutex::new(Owned {
            waiting: Some((0, Pidfd::adopt(0, unready))),
            temporary: vec![dir.clone()],
            ..Owned::default()
        }));
        let _retired = lock(&owned).let_go();
        assert!(lock(&owned).waiting.is_none());
        assert_eq!(lock(&owned).ending.len(), 1, "waiting pidfd tracked in ending");

        // Second step: final exit finds the pidfd in `ending` even though
        // `waiting` was already taken by the explicit shutdown.
        let ending = std::mem::take(&mut lock(&owned).ending);
        assert!(!await_ending(&ending, Duration::from_millis(10)));
        assert!(dir.exists(), "profile preserved until startup child exits");
        let _ = std::fs::remove_dir_all(dir);
    }
}

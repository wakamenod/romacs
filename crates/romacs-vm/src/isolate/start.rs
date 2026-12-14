//! A worker's start (`isolate.rs`): its control socket and the life line
//! that ends it with its spawner, and the hello of a worker that refuses
//! the boot its spawner asked for.
use super::{Kind, Payload, Peer, hello};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

/// How long a worker has to end after SIGTERM, past `isolate-kill-timeout`,
/// the spawner's own escalation while it lives.
const TERMINATION_SECONDS: u32 = 2;

/// A worker's start: descriptor FD taken as the control socket, SIGTERM
/// once its spawner is gone (`host::end_with_spawner`), the spawner PARENT
/// checked against the pid this process has now (a parent gone before
/// leaves another), and the isolate signals caught.
///
/// # Errors
/// Why the socket or the life line could not be taken.
pub fn worker_socket(fd: i32, parent: Option<i32>) -> std::result::Result<OwnedFd, String> {
    // Before any VM: a zygote must hold no thread, and an isolate inherits
    // whatever asks for them.
    crate::gc_mark::forbid_threads();
    // UNSAFE(a descriptor inherited by number has no safe owner: from_raw_fd is unsafe)
    // SAFETY: the launcher put the socket at FD and nothing else owns it, so
    // this one owner closes it once.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // HOST(thread): the isolate worker's own startup, before its VM serves
    crate::host::end_with_spawner(socket.as_fd()).map_err(|e| e.to_string())?;
    if let Some(parent) = parent && crate::host::parent_pid() != parent {
        return Err(format!("isolate worker: parent {parent} is gone"));
    }
    // HOST(thread): the isolate worker's own startup, before its VM serves
    crate::host::catch_isolate_signals().map_err(|e| e.to_string())?;
    crate::host::limit_termination(TERMINATION_SECONDS);
    Ok(socket)
}

/// A worker that cannot boot as its spawner asked, for REASON: its hello
/// over SOCKET says `unavailable` and why, in place of a boot. The spawner
/// settles the worker's jobs with that (the `world-refused` row in
/// `lisp/vm/isolate-lifecycle.el`) and ends the worker, rather than starting it
/// again. Until then the socket stays open, however long the spawner
/// takes, so a job it writes meanwhile finds a worker, not a closed
/// socket, and is settled by the refusal; and a zygote's unforked children
/// die only after it. What arrives meanwhile is read and dropped, but for
/// the sockets of children a zygote is asked to fork: those stay open with
/// the worker, so a job posted to such a child finds it until the refusal
/// is handled. A spawner gone closes the socket, or its death signal ends
/// the worker.
///
/// # Errors
///
/// When the hello cannot be sent or the socket read.
pub fn refuse(socket: OwnedFd, reason: &str) -> std::result::Result<(), String> {
    // HOST(thread): the isolate worker's own startup, before its VM serves
    let _ = crate::host::set_nonblocking(socket.as_fd());
    let text = hello(&format!("{REFUSED}\n{}", reason.replace('\n', " ")));
    let mut peer = Peer::new(socket);
    peer.send(Kind::Hello, 0, &Payload::Text(text), true).map_err(|e| e.to_string())?;
    while !peer.closed {
        worker_poll(&[(peer.socket.as_raw_fd(), libc::POLLIN)], None).map_err(|e| e.to_string())?;
        peer.receive(&mut |_| {}).map_err(|e| e.to_string())?;
        peer.inbox.retain(|frame| matches!(frame.payload, Payload::Socket(_)));
    }
    Ok(())
}

/// A worker's poll of FDS within TIMEOUT, looking for its spawner's end
/// each `host::SPAWNER_LOOK` meanwhile (`host::end_if_orphaned`): the
/// SIGTERM it sends wakes the wait through the wake pipe.
pub(super) fn worker_poll(fds: &[(std::os::fd::RawFd, i16)], timeout: Option<std::time::Duration>) -> std::io::Result<Vec<i16>> {
    let Some(look) = crate::host::SPAWNER_LOOK else { return crate::subprocess::poll(fds, timeout) };
    let deadline = timeout.map(|timeout| crate::host::monotonic() + timeout);
    loop {
        let left = deadline.map(|deadline| deadline.saturating_duration_since(crate::host::monotonic()));
        let ready = crate::subprocess::poll(fds, Some(left.map_or(look, |left| left.min(look))))?;
        if ready.iter().any(|&r| r != 0) || left.is_some_and(|left| left <= look) || crate::host::end_if_orphaned() {
            return Ok(ready);
        }
    }
}

/// The boot a refusing worker's hello names (`refuse`).
const REFUSED: &str = "unavailable";

/// The reason a worker's hello TEXT gives for refusing to boot as asked
/// (`refuse`), or None for a worker that booted.
pub(crate) fn refusal(text: &str) -> Option<&str> {
    let mut lines = text.splitn(4, '\n').skip(2);
    (lines.next() == Some(REFUSED)).then(|| lines.next().unwrap_or(""))
}

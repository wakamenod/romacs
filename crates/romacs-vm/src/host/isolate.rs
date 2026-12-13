//! Isolate worker processes (`isolate.rs`): their packet control sockets,
//! passed descriptors, isolate and user signals, zygote/mark-twin forks, and
//! thread/process inspection helpers.
use std::ffi::OsString;
use std::io;
use std::os::fd::{BorrowedFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

use super::clock::reset_instruction_counter;
use super::inspect::{forget_inherited, note_sigusr2_inspect};
use super::os;
use super::process::{clear_termination, command, set_process_name, wake_termination_pipe};
use super::record::{Fact, building, gate, p_read};
use super::store::set_blocking;
use super::sys;

/// FD nonblocking: a worker's inherited control socket.
// HOST(escape): changes a descriptor's flags: no inverse (the closing rule)
pub fn set_nonblocking(fd: BorrowedFd<'_>) -> io::Result<()> {
    set_blocking(fd, false)
}

/// A connected pair of close-on-exec, nonblocking `SOCK_SEQPACKET` sockets:
/// one packet per `send_packet`, received whole or not at all; a full
/// buffer makes a send fail with `WouldBlock` rather than wait. macOS has
/// no unix `SOCK_SEQPACKET`, so there a stream pair carries the same
/// packets (`packet_stream::pair`).
// HOST(acquisition): a pipe, socket pair, eventfd or pty: a descriptor made
pub fn socketpair() -> io::Result<(OwnedFd, OwnedFd)> {
    gate(|| "socketpair".into())?;
    #[cfg(target_os = "linux")]
    { super::platform::socketpair(rustix::net::SocketType::SEQPACKET, true).map_err(os) }
    #[cfg(target_os = "macos")]
    { super::packet_stream::pair() }
}

/// BYTES as one packet on SOCKET, with FD passed beside it (`SCM_RIGHTS`);
/// `WouldBlock` when the peer's buffer is full (a bounded queue).
// HOST(escape): a packet to an isolate worker: a send
pub fn send_packet(socket: BorrowedFd<'_>, bytes: &[u8], fd: Option<BorrowedFd<'_>>) -> io::Result<()> {
    gate(|| "sendmsg".into())?;
    #[cfg(target_os = "linux")]
    { sendmsg_packet(socket, bytes, fd) }
    #[cfg(target_os = "macos")]
    { super::packet_stream::send(socket, bytes, fd) }
}

/// `send_packet`'s sendmsg.
#[cfg(target_os = "linux")]
fn sendmsg_packet(socket: BorrowedFd<'_>, bytes: &[u8], fd: Option<BorrowedFd<'_>>) -> io::Result<()> {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage};
    let fds = fd.as_slice();
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !fds.is_empty() {
        control.push(SendAncillaryMessage::ScmRights(fds));
    }
    loop {
        match rustix::net::sendmsg(socket, &[io::IoSlice::new(bytes)], &mut control, rustix::net::SendFlags::NOSIGNAL) {
            Ok(_) => return Ok(()),
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(os(error)),
        }
    }
}

/// One packet from SOCKET, up to CAPACITY bytes, with the descriptors passed
/// beside it (close-on-exec); None once the peer has closed. A packet the
/// buffer cannot hold whole is an error, never a prefix.
// HOST(block): one packet, consumed; an inherited socket whose O_NONBLOCK could not be set can wait
// (rule 2); on socketpair's nonblocking sockets it never does: a take. SCM_RIGHTS fds are part of it
pub fn recv_packet(socket: BorrowedFd<'_>, capacity: usize) -> io::Result<Option<(Vec<u8>, Vec<OwnedFd>)>> {
    #[cfg(target_os = "linux")]
    { recvmsg_packet(socket, capacity) }
    #[cfg(target_os = "macos")]
    { super::packet_stream::recv(socket, capacity) }
}

/// `recv_packet`'s recvmsg.
#[cfg(target_os = "linux")]
fn recvmsg_packet(socket: BorrowedFd<'_>, capacity: usize) -> io::Result<Option<(Vec<u8>, Vec<OwnedFd>)>> {
    use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, ReturnFlags};
    let mut bytes = vec![0u8; capacity];
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let received = loop {
        match rustix::net::recvmsg(socket, &mut [io::IoSliceMut::new(&mut bytes)], &mut control, rustix::net::RecvFlags::CMSG_CLOEXEC) {
            Ok(received) => break received,
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(os(error)),
        }
    };
    let fds: Vec<OwnedFd> = control.drain().flat_map(|message| match message {
        RecvAncillaryMessage::ScmRights(fds) => fds.collect(),
        _ => Vec::new(),
    }).collect();
    if received.bytes == 0 && fds.is_empty() { return Ok(None); }
    if received.flags.contains(ReturnFlags::TRUNC) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "isolate packet larger than its buffer"));
    }
    bytes.truncate(received.bytes);
    Ok(Some((bytes, fds)))
}

/// `PIDFD_SIGNAL_PROCESS_GROUP` (linux/pidfd.h, Linux 6.9): SIGNAL goes to
/// the process group of the process PIDFD names.
#[cfg(target_os = "linux")]
const PIDFD_SIGNAL_PROCESS_GROUP: libc::c_uint = 1 << 2;

/// SIGNAL through PIDFD, to the process PID names or, with GROUP, to its
/// whole process group (Linux 6.9 and later; `EINVAL` before). A pidfd
/// names one process for good, so this never reaches a reused pid: a
/// reaped process gives `ESRCH`, while its group, still alive without it,
/// is signalled. PID is macOS's alone.
///
/// # Errors
/// `ESRCH` once the process is reaped, `EINVAL` for a group before Linux
/// 6.9, or the call's other errors.
#[cfg(target_os = "linux")]
// HOST(escape): a signal to a process
pub fn pidfd_send_signal(pidfd: BorrowedFd<'_>, pid: i32, signal: i32, group: bool) -> io::Result<()> {
    gate(|| format!("pidfd signal {signal}"))?;
    let _ = pid;
    sys::pidfd_send_signal(pidfd, signal, if group { PIDFD_SIGNAL_PROCESS_GROUP } else { 0 })
}

/// SIGNAL to PID or, with GROUP, to the process group PID leads, while
/// PIDFD, a kqueue watching PID's exit (`pidfd_open`), says it has not
/// exited; after, `ESRCH`. A worker this process spawned is its own child,
/// unreaped until it is waited for, so its pid stays its own while it is
/// signalled. A zygote's child is its zygote's to reap: between the queue's
/// answer and the kill it could exit, be reaped and its pid be taken
/// again. That window is a few instructions wide; closing it needs a
/// signal by process identity, which macOS lacks.
///
/// # Errors
/// `ESRCH` once the process has exited, or kill's error.
#[cfg(target_os = "macos")]
// HOST(escape): a signal to a process
pub fn pidfd_send_signal(pidfd: BorrowedFd<'_>, pid: i32, signal: i32, group: bool) -> io::Result<()> {
    use rustix::event::{PollFd, PollFlags, Timespec};
    gate(|| format!("pidfd signal {signal}"))?;
    let exited = rustix::event::poll(&mut [PollFd::new(&pidfd, PollFlags::IN)], Some(&Timespec { tv_sec: 0, tv_nsec: 0 })).map_err(os)? > 0;
    if exited || pid <= 0 { return Err(io::Error::from_raw_os_error(libc::ESRCH)); }
    sys::kill(if group { -pid } else { pid }, signal)
}

/// PIDFD as it may travel beside a packet to another process: none on
/// macOS, where a kqueue cannot be sent (`EINVAL`, refusing the whole
/// message); the receiver opens its own by pid (`pidfd_received`).
// HOST(pure): which descriptor a send would pass: no host access
#[must_use]
pub fn pidfd_passable(pidfd: Option<&OwnedFd>) -> Option<BorrowedFd<'_>> {
    use std::os::fd::AsFd;
    pidfd.filter(|_| cfg!(target_os = "linux")).map(AsFd::as_fd)
}

/// The pidfd PASSED beside a report of process PID; on macOS, where none
/// is passed (`pidfd_passable`), one this process opens by PID. The report
/// is the reporter's while PID has not been reaped, so the pid is still
/// PID's: a process reaped and its pid taken again in between would be
/// watched in its place, a pid wrap within the report's flight.
// HOST(acquisition): a pidfd: a descriptor made
#[must_use]
pub fn pidfd_received(pid: i32, passed: Option<OwnedFd>) -> Option<OwnedFd> {
    if cfg!(target_os = "linux") || passed.is_some() { passed } else { super::process::pidfd_open(pid) }
}

/// Let go of PIDFD in a child forked from the process that opened it. On
/// macOS a kqueue does not come through a fork: its number is already
/// free in the child, and may name another descriptor by now, so it is
/// forgotten, never closed. A pidfd is closed.
// HOST(escape): closes an inherited descriptor (forgets it on macOS), with no inverse (the closing rule)
pub fn release_inherited_pidfd(pidfd: OwnedFd) {
    #[cfg(target_os = "linux")]
    drop(pidfd);
    #[cfg(target_os = "macos")]
    let _ = std::os::fd::IntoRawFd::into_raw_fd(pidfd);
}

/// prctl(PR_SET_PDEATHSIG): SIGNAL once the thread that made this process
/// exits. The caller checks `parent_pid` after, for a parent gone before.
// HOST(escape): sets the kernel's death signal: a process attribute the host keeps
pub fn set_parent_death_signal(signal: i32) -> io::Result<()> {
    gate(|| "pdeathsig".into())?;
    let signal = rustix::process::Signal::from_named_raw(signal).ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
    super::platform::parent_death_signal(signal).map_err(os)
}

/// SIGTERM to this worker once its spawner, the peer of SOCKET (its
/// control socket), is gone. On Linux the parent-death signal: the spawner
/// is the parent. macOS has none, so there SOCKET's hang-up is watched
/// (`watch_spawner`), and, since another process could hold the
/// spawner's end open, its parent too (`end_if_orphaned`).
// HOST(escape): sets the kernel's death signal or a socket's signal owner: a process attribute the host keeps
pub(crate) fn end_with_spawner(socket: BorrowedFd<'_>) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    { let _ = socket; set_parent_death_signal(libc::SIGTERM) }
    #[cfg(target_os = "macos")]
    { watch_spawner(socket) }
}

/// In a worker on macOS: its control socket, whose hang-up means its
/// spawner is gone (`watch_spawner`), or -1. A raw number, as a signal
/// handler reads it: the socket stays open while it is set, held by the
/// worker's peer until the process ends, and a child forked from a zygote
/// clears it (`forget_spawner`) before the zygote's socket is dropped.
#[cfg(target_os = "macos")]
static SPAWNER_SOCKET: AtomicI32 = AtomicI32::new(-1);

/// SIGIO: a worker's control socket changed. Its hang-up, or its parent
/// gone, is the spawner's end, met as Linux's death signal meets it:
/// SIGTERM to this process. A frame arriving is no news here; the
/// socket's own wait reads it.
#[cfg(target_os = "macos")]
extern "C" fn note_socket_change(_: libc::c_int) {
    // The interrupted code's errno is put back: poll, getppid and kill may set it.
    let errno = errno::errno();
    let fd = SPAWNER_SOCKET.load(Ordering::SeqCst);
    // Async-signal-safe: poll, getppid, getpid and kill.
    if (fd >= 0 && sys::hung_up(fd)) || orphaned() { end_self(); }
    errno::set_errno(errno);
}

/// Whether this process's parent is gone: macOS gives an orphan to
/// launchd, pid 1. A worker's parent is its spawner, or for a child forked
/// from a zygote its zygote, which itself ends with its spawner.
/// Async-signal-safe.
#[cfg(target_os = "macos")]
fn orphaned() -> bool {
    std::os::unix::process::parent_id() == 1
}

/// SIGTERM to this process, the worker's termination. Async-signal-safe.
#[cfg(target_os = "macos")]
fn end_self() {
    let _ = sys::kill(rustix::process::getpid().as_raw_nonzero().get(), libc::SIGTERM);
}

/// How long a worker's wait on its sockets may go before it looks again
/// for its spawner's end (`end_if_orphaned`). A socket's hang-up is the
/// life line, and on macOS a program another thread of the spawner started
/// between the socket's creation and its close-on-exec flag holds the
/// spawner's end open, as a mark twin's child does until its alarm
/// (twin.rs): there it looks each second. Linux's death signal needs no
/// look.
pub(crate) const SPAWNER_LOOK: Option<std::time::Duration> =
    if cfg!(target_os = "linux") { None } else { Some(std::time::Duration::from_secs(1)) };

/// SIGTERM to this worker if its parent is gone (on macOS; never on
/// Linux, where the death signal ends it): whether it was sent.
// HOST(escape): a signal to this process
pub(crate) fn end_if_orphaned() -> bool {
    #[cfg(target_os = "macos")]
    if orphaned() {
        end_self();
        return true;
    }
    false
}

/// Watch SOCKET for its spawner's end: SIGIO (`O_ASYNC`, owned by this
/// process) at each change of it, whose handler sends SIGTERM once it has
/// hung up. No thread and no descriptor is added, so a worker that becomes
/// a zygote still forks. A spawner gone before is seen at once, a SIGIO
/// coming at a change and never for a state.
#[cfg(target_os = "macos")]
fn watch_spawner(socket: BorrowedFd<'_>) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    gate(|| "spawner watch".into())?;
    sys::catch_signal(libc::SIGIO, note_socket_change, libc::SA_RESTART)?;
    SPAWNER_SOCKET.store(socket.as_raw_fd(), Ordering::SeqCst);
    sys::own_signals(socket)?;
    rustix::fs::fcntl_setfl(socket, rustix::fs::fcntl_getfl(socket).map_err(os)? | rustix::fs::OFlags::ASYNC).map_err(os)?;
    note_socket_change(libc::SIGIO);
    Ok(())
}

/// In a child forked from a zygote, which adopts a socket of its own: its
/// zygote's control socket is not its life line. Its own is watched once
/// adopted (`end_with_spawner`), and its zygote's end is its spawner's to
/// act on. On Linux the death signal names the zygote instead.
#[cfg(target_os = "macos")]
fn forget_spawner() {
    SPAWNER_SOCKET.store(-1, Ordering::SeqCst);
}

// HOST(pure): a process, user or system query
pub fn parent_pid() -> i32 {
    if building() {
        p_read(Fact::Pid, "ppid".into());
        return 0;
    }
    crate::host_calls::counted("ppid", || std::os::unix::process::parent_id() as i32)
}

/// The worker's end of an isolate's signals: SIGUSR1 notes an interrupt for
/// the engine's safepoints, SIGTERM a termination for its loop. Either
/// also writes a byte to the wake pipe, which the worker's isolate wait
/// polls: the signal may land on any of the process's threads (the main
/// one waits in a join), so only the pipe reliably ends a blocked wait.
static INTERRUPT: AtomicBool = AtomicBool::new(false);
static TERMINATE: AtomicBool = AtomicBool::new(false);
/// Seconds a worker has to end after its first SIGTERM, or 0: no limit
/// (`limit_termination`).
static TERMINATE_LIMIT: AtomicU32 = AtomicU32::new(0);
/// The wake pipe's read and write ends, or -1.
static WAKE_READ: AtomicI32 = AtomicI32::new(-1);
static WAKE_WRITE: AtomicI32 = AtomicI32::new(-1);

fn wake_isolate_wait() {
    let fd = WAKE_WRITE.load(Ordering::SeqCst);
    // Async-signal-safe; a full pipe already wakes the wait.
    if fd >= 0 { sys::wake(fd); }
}

extern "C" fn note_interrupt(_: libc::c_int) {
    INTERRUPT.store(true, Ordering::SeqCst);
    wake_isolate_wait();
}

extern "C" fn note_terminate(_: libc::c_int) {
    let first = !TERMINATE.swap(true, Ordering::SeqCst);
    // alarm(2) is async-signal-safe; SIGALRM's default action ends the
    // process, whatever it is blocked in.
    let seconds = TERMINATE_LIMIT.load(Ordering::SeqCst);
    if first && seconds > 0 { sys::alarm(seconds); }
    wake_isolate_wait();
}

/// The read end of the wake pipe, once `catch_isolate_signals' made it.
// HOST(pure): the wake pipe's descriptor number
pub fn isolate_wake_fd() -> Option<RawFd> {
    let fd = WAKE_READ.load(Ordering::SeqCst);
    (fd >= 0).then_some(fd)
}

/// Empty the wake pipe: the flags, not the bytes, say what happened.
// HOST(take): empties the wake pipe: consumed host input
pub fn drain_isolate_wake() {
    if let Some(fd) = isolate_wake_fd() {
        sys::drain(fd);
    }
}

/// For `romacs--test-block' alone (prims/block_test_hooks.rs): write the
/// file READY, then sleep SECONDS polling nothing, std's sleep retrying a
/// signal's EINTR, so no signal ends the wait. Test builds only.
// HOST(acquisition): the test hook that blocks, but first makes the file READY (acquisition comes first)
#[cfg(any(test, feature = "test-hooks"))]
pub fn test_block(ready: &Path, seconds: u64) -> io::Result<()> {
    std::fs::write(ready, b"")?;
    std::thread::sleep(std::time::Duration::from_secs(seconds));
    Ok(())
}

/// A worker ends within SECONDS of its first SIGTERM: a termination is a
/// flag its loop reads, which a worker blocked inside a primitive never
/// does, and with its spawner gone nothing else would end it.
// HOST(pure): a process-wide flag of this process: no host access
pub fn limit_termination(seconds: u32) {
    TERMINATE_LIMIT.store(seconds, Ordering::SeqCst);
}

// HOST(acquisition): installs the SIGUSR1 and SIGTERM handlers and makes the wake pipe
pub fn catch_isolate_signals() -> io::Result<()> {
    if WAKE_READ.load(Ordering::SeqCst) < 0 {
        use std::os::fd::IntoRawFd;
        gate(|| "isolate wake pipe".into())?;
        let (read, write) = super::platform::pipe(true).map_err(os)?;
        // For the process's life: a handler may write to it at any time.
        WAKE_WRITE.store(write.into_raw_fd(), Ordering::SeqCst);
        WAKE_READ.store(read.into_raw_fd(), Ordering::SeqCst);
    }
    for (signal, handler) in [(libc::SIGUSR1, note_interrupt as extern "C" fn(libc::c_int)), (libc::SIGTERM, note_terminate)] {
        gate(|| format!("handle signal {signal}"))?;
        sys::catch_signal(signal, handler, 0)?;
    }
    Ok(())
}

/// An interrupt or a termination was signalled and not yet taken: two
/// relaxed loads, for the engine's safepoints.
// HOST(pure): looks at a signal flag, takes nothing
#[expect(clippy::inline_always, reason = "polled on every evaluator safepoint")]
#[inline(always)]
pub fn interrupt_pending() -> bool {
    INTERRUPT.load(Ordering::Relaxed) || TERMINATE.load(Ordering::Relaxed)
}

/// What the engine's safepoints poll: an interrupt or termination, or a
/// user signal that arrived since one last looked, which may be a debug
/// event (`Vm::take_debug_event'). Three relaxed loads.
// HOST(pure): looks at a signal flag, takes nothing
#[expect(clippy::inline_always, reason = "polled on every evaluator safepoint")]
#[inline(always)]
pub fn safepoint_pending() -> bool {
    interrupt_pending() || USER_SIGNAL_ARRIVED.load(Ordering::Relaxed)
}

/// keyboard.c handle_user_signal: SIGUSR1 and SIGUSR2 are input, counted
/// here until read as `sigusr1' and `sigusr2' events, never the end of the
/// process. An isolate worker gives SIGUSR1 its own meaning afterwards
/// (`catch_isolate_signals').
static USER_SIGNALS: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
/// In the order store_user_signal_events reads them: GNU's list holds
/// SIGUSR2 first, the one registered last.
const USER_SIGNAL_EVENTS: [(libc::c_int, &str); 2] = [(libc::SIGUSR2, "sigusr2"), (libc::SIGUSR1, "sigusr1")];
/// A user signal arrived since a safepoint last looked: it may name
/// `debug-on-event', which GNU's handler acts on at once
/// (`Vm::take_debug_event').
static USER_SIGNAL_ARRIVED: AtomicBool = AtomicBool::new(false);

extern "C" fn note_user_signal(signal: libc::c_int) {
    let index = usize::from(signal == libc::SIGUSR1);
    USER_SIGNALS[index].fetch_add(1, Ordering::SeqCst);
    USER_SIGNAL_ARRIVED.store(true, Ordering::SeqCst);
    // SIGUSR2 also asks for a snapshot, which `debug-on-event' leaves alone.
    if signal == libc::SIGUSR2 {
        note_sigusr2_inspect();
    }
    // A waiting session wakes to read it, as GNU's select returns on a
    // signal; write(2) is async-signal-safe, and the end is non-blocking.
    wake_termination_pipe();
}

/// Forget that a user signal arrived: the safepoints stop asking.
// HOST(pure): clears a flag of this process: no host access
pub fn clear_user_signal_arrival() {
    USER_SIGNAL_ARRIVED.store(false, Ordering::SeqCst);
}

/// The user signal events, in USER_SIGNAL_EVENTS's order: bit I of a mask
/// is the Ith.
pub const USER_SIGNAL_NAMES: [&str; 2] = [USER_SIGNAL_EVENTS[0].1, USER_SIGNAL_EVENTS[1].1];

/// Whether a user signal of MASK is pending: one relaxed load each, for a
/// native probe (a search, a process wait) to stop for a debug event.
// HOST(pure): looks at a signal flag, takes nothing
#[inline]
pub fn user_signal_waiting(mask: u8) -> bool {
    USER_SIGNALS.iter().enumerate().any(|(i, count)| mask & 1 << i != 0 && count.load(Ordering::Relaxed) != 0)
}

/// Take one pending user signal of each event in MASK: whether any was.
// HOST(take): takes a signal the host delivered: consumed, nonblocking
pub fn take_user_signals(mask: u8) -> bool {
    USER_SIGNALS.iter().enumerate().filter(|&(i, count)| {
        mask & 1 << i != 0 && count.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok()
    }).count() != 0
}

// HOST(acquisition): installs the SIGUSR1 and SIGUSR2 handlers
pub fn catch_user_signals() -> io::Result<()> {
    for (signal, _) in USER_SIGNAL_EVENTS {
        sys::catch_signal(signal, note_user_signal, libc::SA_RESTART)?;
    }
    Ok(())
}

/// A pending user signal's event, SIGUSR2's first, taking it.
// HOST(take): takes a signal the host delivered: consumed, nonblocking
pub fn take_user_signal() -> Option<&'static str> {
    USER_SIGNALS.iter().zip(USER_SIGNAL_EVENTS).find_map(|(count, (_, event))| {
        count.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .ok().map(|_| event)
    })
}

/// Take the pending interrupt, if any.
// HOST(take): takes a signal the host delivered: consumed, nonblocking
pub fn take_interrupt() -> bool {
    INTERRUPT.swap(false, Ordering::SeqCst)
}

// HOST(pure): looks at a signal flag, takes nothing
pub fn terminate_pending() -> bool {
    TERMINATE.load(Ordering::SeqCst)
}

/// A termination's one `quit`: true the first time after SIGTERM, so the
/// engine leaves the Lisp it runs once and the worker's loop can end.
static TERMINATE_QUIT: AtomicBool = AtomicBool::new(false);

// HOST(take): takes a signal the host delivered: consumed, nonblocking
pub fn take_terminate_quit() -> bool {
    TERMINATE.load(Ordering::SeqCst) && !TERMINATE_QUIT.swap(true, Ordering::SeqCst)
}

/// A worker process: PROGRAM with ARGS after `--isolate 0`, SOCKET as its
/// standard input, this process's stderr. Its standard output is null: a
/// worker's Lisp is batch, but the output it would write (`ding''s BEL,
/// `princ' to t) is no one's, and this process's may be a session's log.
/// It runs this process's runtime tree, named to it as `ROMACS_RUNTIME_ROOT`,
/// wherever PROGRAM lies: workers are accepted by build, not by place.
/// Its pid; the caller reaps.
/// Spawned, never forked, as a world builder is (`World::start_builder`):
/// no pre_exec, so no driver's atfork handler runs.
// HOST(acquisition): starts a child process (a spawn)
pub fn spawn_isolate(program: &Path, args: &[OsString], socket: OwnedFd) -> io::Result<i32> {
    let mut command = command(program)?;
    command.arg("--isolate").arg("0").args(args).stdin(socket).stdout(std::process::Stdio::null());
    if let Ok(root) = super::env::found_runtime() { command.env("ROMACS_RUNTIME_ROOT", root); }
    Ok(command.spawn()?.id() as i32)
}

/// End this process now with CODE: no destructor, atexit handler or
/// buffered output of it runs, so a forked child leaves nothing it shares
/// with its parent flushed twice.
// HOST(escape): ends the process: its parent sees it
pub fn exit_at_once(code: i32) -> ! {
    sys::exit_at_once(code)
}

/// This process was forked from a zygote (`fork_isolate`).
static FORKED: AtomicBool = AtomicBool::new(false);

/// The threads of this process other than its main thread and the
/// caller: those a fork from the caller would lose. A thread the system
/// started for a framework counts: a `CoreFoundation` call that left one
/// makes a zygote refuse to fork, rightly. A thread just joined stays
/// listed while the kernel ends it, about 100 µs (`pthread_join` returns
/// before Linux drops its /proc/self/task entry, and macOS its Mach
/// port): one listed is asked again, up to 5 ms, before it is named.
///
/// # Errors
/// Reading the thread list failed.
// HOST(pure): a process, user or system query
pub fn other_threads() -> io::Result<Vec<i32>> {
    let mut found = listed_threads()?;
    for _ in 0..50 {
        if found.is_empty() { break; }
        std::thread::sleep(std::time::Duration::from_micros(100));
        found = listed_threads()?;
    }
    Ok(found)
}

/// The threads /proc/self/task lists now, but the main thread and the
/// caller.
#[cfg(target_os = "linux")]
fn listed_threads() -> io::Result<Vec<i32>> {
    let (main, caller) = (std::process::id() as i32, sys::thread_id());
    let mut others = Vec::new();
    for entry in std::fs::read_dir("/proc/self/task")? {
        let tid = entry?.file_name().to_string_lossy().parse::<i32>().map_err(io::Error::other)?;
        if tid != main && tid != caller { others.push(tid); }
    }
    Ok(others)
}

/// The threads `task_threads` lists now, by Mach port as `thread_id`
/// names them, but the main thread and the caller.
#[cfg(target_os = "macos")]
fn listed_threads() -> io::Result<Vec<i32>> {
    let (main, caller) = (sys::main_thread(), sys::thread_id());
    Ok(sys::threads()?.into_iter().filter(|&port| port != main).map(|port| i32::try_from(port).unwrap_or(i32::MAX))
        .filter(|&port| port != caller).collect())
}

/// fork(2) from a zygote isolate, which checked that no thread but the
/// caller and its parked main thread exists (`other_threads`): 0 in the child, whose one
/// thread is the caller, else the child's pid. The child resets what is
/// its own with `forked_child_reset`.
// HOST(acquisition): starts a child process (a spawn)
pub fn fork_isolate() -> io::Result<i32> {
    // Every signal is blocked across the fork: the parent puts its mask back
    // at once, the child only at the end of `forked_child_reset`, so a signal
    // sent the child meanwhile (its spawner's held SIGTERM, at the fork
    // report) waits in the kernel instead of being cleared with the zygote's.
    let saved = sys::block_signals();
    let pid = fork();
    match pid {
        Ok(0) => {
            FORKED.store(true, Ordering::SeqCst);
            *FORK_MASK.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(saved);
        }
        _ => sys::restore_signals(&saved),
    }
    pid
}

/// In a child `fork_isolate` made: the signal mask to put back once its
/// reset is done. Only the forking thread touches it, the child's only one.
static FORK_MASK: std::sync::Mutex<Option<sys::SignalMask>> = std::sync::Mutex::new(None);

/// The signal mask a forked child puts back when its reset ends, however
/// it ends (`forked_child_reset`).
struct RestoreForkMask(Option<sys::SignalMask>);

impl Drop for RestoreForkMask {
    // HOST(pure): this thread's own signal mask, which no other party observes, put back
    fn drop(&mut self) {
        if let Some(mask) = self.0.take() { sys::restore_signals(&mask); }
    }
}

/// fork(2) from a process whose other threads run on (a mark twin's,
/// `twin.rs`): 0 in the child, else the child's pid. The child has the
/// caller's thread alone, so a lock another thread held stays held in it:
/// the allocator's is held across the fork (`arena::across_fork`), and the
/// child takes no other lock and ends with `exit_at_once`. It reads only
/// what the forking thread itself wrote, which is what lets the fork be a
/// lazy one where the heap is in a file (`romacs_allocator::file_heap`). On
/// Linux it dies with the forking thread, even one that ends without
/// unwinding (`_exit`). macOS has no parent-death signal: there SIGALRM
/// ends it LIFETIME after the fork, whose default action nothing here
/// changes, and a write to its parent's pipe fails once the parent is gone.
/// Either way it ends at once if its parent was gone before it could ask.
// HOST(acquisition): starts a child process (a spawn)
pub(crate) fn fork_threaded(lifetime: std::time::Duration) -> io::Result<i32> {
    let parent = std::process::id();
    let pid = crate::world::arena::across_fork(|| romacs_allocator::file_heap::lazily(fork))?;
    if pid != 0 { return Ok(pid); }
    #[cfg(target_os = "linux")]
    let bounded = { let _ = lifetime; set_parent_death_signal(libc::SIGKILL).is_ok() };
    #[cfg(target_os = "macos")]
    let bounded = { sys::alarm(u32::try_from(lifetime.as_secs()).unwrap_or(u32::MAX).max(1)); true };
    if !bounded || std::os::unix::process::parent_id() != parent { exit_at_once(0); }
    Ok(0)
}

fn fork() -> io::Result<i32> {
    gate(|| "fork".into())?;
    sys::fork()
}

/// Whether this process is a child forked from a zygote: it ends with
/// `exit`, since no main thread is left to return to.
// HOST(pure): a process, user or system query
pub fn forked_child() -> bool {
    FORKED.load(Ordering::SeqCst)
}

/// In a child just forked from ZYGOTE: its process name, no signal noted
/// yet, a wake pipe of its own (the zygote's would wake both), SIGTERM
/// once the zygote is gone (fork clears it; on macOS the spawner sends it,
/// `forget_spawner`), and its own instruction counter (the inherited one
/// counts the zygote's thread).
// HOST(acquisition): in a forked child: its own wake pipe and handlers, then its name and death signal
pub fn forked_child_reset(zygote: i32) -> io::Result<()> {
    // What was sent the child since the fork is its own: delivered once the
    // reset is done, however it ends.
    let _restore = RestoreForkMask(FORK_MASK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take());
    set_process_name("romacs-worker")?;
    // Every signal the zygote had pending is the zygote's, not the child's:
    // its quits, its termination, its user signals (input the zygote never
    // read), and an inspection asked of it.
    INTERRUPT.store(false, Ordering::SeqCst);
    TERMINATE.store(false, Ordering::SeqCst);
    TERMINATE_QUIT.store(false, Ordering::SeqCst);
    clear_termination();
    for count in &USER_SIGNALS { count.store(0, Ordering::SeqCst); }
    USER_SIGNAL_ARRIVED.store(false, Ordering::SeqCst);
    forget_inherited();
    for end in [WAKE_READ.swap(-1, Ordering::SeqCst), WAKE_WRITE.swap(-1, Ordering::SeqCst)] {
        if end >= 0 { let _ = sys::close(end); }
    }
    catch_isolate_signals()?;
    reset_instruction_counter();
    #[cfg(target_os = "linux")]
    set_parent_death_signal(libc::SIGTERM)?;
    #[cfg(target_os = "macos")]
    forget_spawner();
    if parent_pid() != zygote {
        return Err(io::Error::other(format!("zygote {zygote} is gone")));
    }
    Ok(())
}

/// The calling thread's id.
// HOST(pure): a process, user or system query
pub fn thread_id() -> i32 {
    crate::host_calls::counted("tid", sys::thread_id)
}

/// The processors thread TID may run on: how many, and a digest of which;
/// None once it is gone.
#[cfg(target_os = "linux")]
// HOST(pure): a process, user or system query
pub fn thread_affinity(tid: i32) -> Option<(u32, u64)> {
    use std::hash::{Hash, Hasher};
    let cpus = rustix::thread::sched_getaffinity(rustix::process::Pid::from_raw(tid)).ok()?;
    let (mut count, mut digest) = (0, std::collections::hash_map::DefaultHasher::new());
    for cpu in 0..rustix::thread::CpuSet::MAX_CPU {
        let set = cpus.is_set(cpu);
        count += u32::from(set);
        set.hash(&mut digest);
    }
    Some((count, digest.finish()))
}

/// None: macOS binds no thread to processors.
#[cfg(target_os = "macos")]
#[must_use]
// HOST(pure): a process, user or system query
pub fn thread_affinity(_tid: i32) -> Option<(u32, u64)> { None }

/// PID's proportional set size, in kilobytes (/proc/PID/smaps_rollup);
/// None once it is gone.
#[cfg(target_os = "linux")]
// HOST(pure): a process, user or system query
pub fn process_pss(pid: i32) -> Option<u64> {
    let rollup = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
    rollup.lines().find_map(|line| line.strip_prefix("Pss:")?.split_whitespace().next()?.parse().ok())
}

/// PID's physical footprint, in kilobytes; None once it is gone. macOS
/// has no proportional set size: a page a zygote's children share counts
/// whole in each (ledger/divergences/VM2-ISOLATE-MACOS-FOOTPRINT.md).
#[cfg(target_os = "macos")]
// HOST(pure): a process, user or system query
#[must_use]
pub fn process_pss(pid: i32) -> Option<u64> {
    sys::footprint(pid).map(|bytes| bytes / 1024)
}

/// Wait at GATE, a pipe's read end, until one byte arrives (true) or the
/// write end closes unwritten (false); a termination ends the wait too.
// HOST(escape): waits for the gate's byte, then closes its read end, which a later write sees as
// EPIPE (rule 1: escape first)
pub fn await_gate(gate: OwnedFd) -> bool {
    let mut byte = [0u8];
    loop {
        match rustix::io::read(&gate, &mut byte) {
            Ok(1) => return true,
            Err(rustix::io::Errno::INTR) if !terminate_pending() => {}
            _ => return false,
        }
    }
}

/// Open GATE, the write end `await_gate` waits on: one byte, then closed.
// HOST(escape): writes the gate's byte, waking the process that waits
pub fn open_gate(gate: OwnedFd) -> io::Result<()> {
    self::gate(|| "gate".into())?;
    rustix::io::write(&gate, &[1u8]).map(drop).map_err(os)
}

#[cfg(test)]
mod tests {
    /// A thread just joined is no other thread: a fork right after the join
    /// is not refused for it.
    #[test]
    fn a_joined_thread_is_not_another_thread() {
        if !crate::alone_tests::in_child() { return; }
        for _ in 0..200 {
            std::thread::spawn(|| {}).join().unwrap();
            assert_eq!(super::other_threads().unwrap(), Vec::<i32>::new());
        }
    }
}

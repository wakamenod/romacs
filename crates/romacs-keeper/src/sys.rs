//! The keeper's system calls that differ between Linux and macOS, each a
//! Linux original beside its macOS twin.
//!
//! - A process descriptor ([`process_fd`]): Linux's pidfd; on macOS a
//!   kqueue watching the process's exit, which polls readable once the
//!   process has exited, as a pidfd does. Signals and waits there go by
//!   pid ([`signal_process`], [`wait_process`]), and only while the queue
//!   says the process has not exited: an unreaped process's pid names it.
//!   A process another parent reaps can still lose its pid between that
//!   check and the signal, which only a pidfd rules out.
//! - SIGCHLD as a descriptor ([`child_signals`]): Linux's signalfd; a
//!   kqueue's `EVFILT_SIGNAL` on macOS. Both keep the signal blocked.
//! - The peer of a unix socket ([`peer_pid`], [`peer_uid`]): `SO_PEERCRED`,
//!   or `LOCAL_PEERTOKEN`'s audit token and `getpeereid` on macOS.
//! - When a process started ([`process_start`]): `/proc`'s clock ticks
//!   since boot, or `proc_pidinfo`'s microseconds since the epoch.
//! - Orphans ([`become_subreaper`]): macOS has no subreaper, so a child's
//!   orphaned descendants go to launchd there, not to the keeper.
//! - The pty's slave ([`pty_slave`]), pipes and socketpairs made
//!   close-on-exec, the running executable, entropy, and what the forked
//!   child calls before its `execve` ([`errno`], [`close_between`]).

use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::PathBuf;

use rustix::process::Pid;

/// A descriptor that polls readable once PID has exited.
#[cfg(target_os = "linux")]
pub(crate) fn process_fd(pid: Pid) -> io::Result<OwnedFd> { Ok(rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty())?) }

/// A descriptor that polls readable once PID has exited: a kqueue with
/// `NOTE_EXIT` on PID. macOS refuses to watch a process that has already
/// exited (`ESRCH`, for a zombie too), so then it is [`exited_queue`].
#[cfg(target_os = "macos")]
pub(crate) fn process_fd(pid: Pid) -> io::Result<OwnedFd> {
    use rustix::event::kqueue::{Event, EventFilter, EventFlags, ProcessEvents};
    let queue = rustix::event::kqueue::kqueue()?;
    let exit = Event::new(EventFilter::Proc { pid, flags: ProcessEvents::EXIT }, EventFlags::ADD, std::ptr::null_mut());
    match register(&queue, exit) {
        Err(rustix::io::Errno::SRCH) => exited_queue(),
        result => result.map(|()| queue).map_err(io::Error::from),
    }
}

/// A kqueue that polls readable at once, as one watching a process that
/// has exited: it holds a user event that has fired.
#[cfg(target_os = "macos")]
fn exited_queue() -> io::Result<OwnedFd> {
    use rustix::event::kqueue::{Event, EventFilter, EventFlags, UserDefinedFlags, UserFlags};
    let queue = rustix::event::kqueue::kqueue()?;
    let fired = EventFilter::User { ident: 0, flags: UserFlags::TRIGGER, user_flags: UserDefinedFlags::new(0) };
    register(&queue, Event::new(fired, EventFlags::ADD, std::ptr::null_mut()))?;
    Ok(queue)
}

/// Add EVENT to QUEUE, taking no events.
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "kevent: see the SAFETY comment")]
fn register(queue: &OwnedFd, event: rustix::event::kqueue::Event) -> rustix::io::Result<()> {
    let mut none: [rustix::event::kqueue::Event; 0] = [];
    // SAFETY: the event names a pid, a signal or a user event, never a
    // descriptor, and carries a null user pointer, so nothing it refers to
    // can go stale while QUEUE lives.
    // UNSAFE(rustix's kevent is unsafe for the descriptors events may name)
    unsafe { rustix::event::kqueue::kevent_timespec(queue, &[event], &mut none[..], Some(&rustix::event::Timespec { tv_sec: 0, tv_nsec: 0 })) }.map(drop)
}

/// Whether the process FD watches has exited, without waiting.
#[cfg(target_os = "macos")]
fn exited(fd: BorrowedFd<'_>) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec};
    rustix::event::poll(&mut [PollFd::new(&fd, PollFlags::IN)], Some(&Timespec { tv_sec: 0, tv_nsec: 0 })).is_ok_and(|ready| ready > 0)
}

/// Send the named SIGNAL to the process FD names.
#[cfg(target_os = "linux")]
pub(crate) fn signal_process(fd: BorrowedFd<'_>, _pid: i32, signal: rustix::process::Signal) -> io::Result<()> {
    Ok(rustix::process::pidfd_send_signal(fd, signal)?)
}

/// Send the named SIGNAL to PID, which FD watches: `ESRCH` once it has
/// exited. The check and the kill are two calls: a process that exits, is
/// reaped by another parent and has its pid taken by a new process between
/// them would pass the signal to that one. A child of the caller's is
/// reaped by the caller alone, so for it the window is closed.
#[cfg(target_os = "macos")]
pub(crate) fn signal_process(fd: BorrowedFd<'_>, pid: i32, signal: rustix::process::Signal) -> io::Result<()> {
    let pid = Pid::from_raw(pid).ok_or_else(|| io::Error::from_raw_os_error(libc::ESRCH))?;
    if exited(fd) { return Err(io::Error::from_raw_os_error(libc::ESRCH)); }
    Ok(rustix::process::kill_process(pid, signal)?)
}

/// Send SIGNAL by number (0, or one rustix does not name) to the process
/// FD names.
#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "pidfd_send_signal by number: see the SAFETY comment")]
pub(crate) fn signal_process_by_number(fd: BorrowedFd<'_>, _pid: i32, signal: i32) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the call takes integers and a null siginfo, no memory of
    // this process.
    // UNSAFE(rustix makes a signal it does not name only by an unsafe constructor)
    let result = unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), signal, std::ptr::null::<libc::siginfo_t>(), 0) };
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Send SIGNAL by number to PID, which FD watches, as [`signal_process`].
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "kill by number: see the SAFETY comment")]
pub(crate) fn signal_process_by_number(fd: BorrowedFd<'_>, pid: i32, signal: i32) -> io::Result<()> {
    if pid <= 0 || exited(fd) { return Err(io::Error::from_raw_os_error(libc::ESRCH)); }
    // SAFETY: kill takes two integers, no memory of this process.
    // UNSAFE(rustix makes a signal it does not name only by an unsafe constructor)
    let result = unsafe { libc::kill(pid, signal) };
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// The pending change of state of the child FD names, without waiting.
#[cfg(target_os = "linux")]
pub(crate) fn wait_process(fd: BorrowedFd<'_>, _pid: i32) -> Option<crate::spawn::Status> {
    use rustix::process::{WaitId, WaitIdOptions};
    let options = WaitIdOptions::NOHANG | WaitIdOptions::EXITED | WaitIdOptions::STOPPED | WaitIdOptions::CONTINUED;
    rustix::process::waitid(WaitId::PidFd(fd), options).ok().flatten().map(|status| crate::spawn::Status::of_waitid(&status))
}

/// The pending change of state of the child PID, without waiting: the
/// caller's unreaped child, so its pid still names it.
#[cfg(target_os = "macos")]
pub(crate) fn wait_process(_fd: BorrowedFd<'_>, pid: i32) -> Option<crate::spawn::Status> {
    use rustix::process::WaitOptions;
    let pid = Pid::from_raw(pid)?;
    let options = WaitOptions::NOHANG | WaitOptions::UNTRACED | WaitOptions::CONTINUED;
    rustix::process::waitpid(Some(pid), options).ok().flatten().map(|(_, status)| crate::spawn::Status::of_wait(status))
}

fn os(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) }
}

/// Block SIGCHLD in this thread, and ignore SIGPIPE.
#[expect(unsafe_code, reason = "sigprocmask and signal: see the SAFETY comment")]
fn block_child_signals() {
    // SAFETY: the set is initialised by sigemptyset before use; the calls
    // take it by pointer for their duration.
    // UNSAFE(rustix changes the signal mask and a disposition only unsafely)
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&raw mut set);
        libc::sigaddset(&raw mut set, libc::SIGCHLD);
        libc::sigprocmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut());
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

/// A descriptor that reads when SIGCHLD arrives; the signal stays blocked.
/// rustix has no signalfd.
#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "signalfd: see the SAFETY comment")]
pub(crate) fn child_signals() -> io::Result<OwnedFd> {
    use std::os::fd::FromRawFd;
    block_child_signals();
    // SAFETY: the set is initialised by sigemptyset before use and taken
    // by pointer for the call. signalfd returns a new descriptor owned here.
    // UNSAFE(rustix has no signalfd)
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&raw mut set);
        libc::sigaddset(&raw mut set, libc::SIGCHLD);
        Ok(OwnedFd::from_raw_fd(os(libc::signalfd(-1, &raw const set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK))?))
    }
}

/// A kqueue that reads when SIGCHLD arrives (`EVFILT_SIGNAL` records a
/// signal while it stays blocked).
#[cfg(target_os = "macos")]
pub(crate) fn child_signals() -> io::Result<OwnedFd> {
    use rustix::event::kqueue::{Event, EventFilter, EventFlags};
    block_child_signals();
    let queue = rustix::event::kqueue::kqueue()?;
    let child = EventFilter::Signal { signal: rustix::process::Signal::CHILD, times: 0 };
    register(&queue, Event::new(child, EventFlags::ADD | EventFlags::CLEAR, std::ptr::null_mut()))?;
    Ok(queue)
}

/// Take what [`child_signals`] has read, so it waits again.
#[cfg(target_os = "linux")]
pub(crate) fn drain_child_signals(fd: &OwnedFd) {
    let mut buffer = [0u8; 512];
    while rustix::io::read(fd, &mut buffer).is_ok_and(|read| read > 0) {}
}

/// Take what [`child_signals`] has read, so it waits again.
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "kevent: see the SAFETY comment")]
pub(crate) fn drain_child_signals(fd: &OwnedFd) {
    let mut events: Vec<rustix::event::kqueue::Event> = Vec::with_capacity(4);
    // SAFETY: the queue's one event names a signal, no descriptor, and
    // carries a null user pointer.
    // UNSAFE(rustix's kevent is unsafe for the descriptors events may name)
    let _ = unsafe { rustix::event::kqueue::kevent_timespec(fd, &[], &mut events, Some(&rustix::event::Timespec { tv_sec: 0, tv_nsec: 0 })) };
}

/// The pid of the process at the other end of SOCKET, and the kernel's
/// pidfd for it when it made one at connect. Read directly: rustix has no
/// `SO_PEERPIDFD`, and its `SO_PEERCRED` holds the pid as non-zero, which
/// a peer outside this keeper's pid namespace, reported as 0, would break.
#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "getsockopt: see the SAFETY comment")]
pub(crate) fn peer_pid(socket: BorrowedFd<'_>) -> io::Result<(i32, Option<OwnedFd>)> {
    use std::os::fd::{AsRawFd, FromRawFd, RawFd};
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut pidfd: RawFd = -1;
    // SAFETY: each getsockopt writes at most the stated size into a local
    // of that size. SO_PEERPIDFD's, on success, is a new descriptor owned
    // here alone.
    // UNSAFE(rustix has no SO_PEERPIDFD, and its SO_PEERCRED refuses pid 0)
    let made = unsafe {
        let mut len: libc::socklen_t = 12;
        os(libc::getsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &raw mut len))?;
        let mut len: libc::socklen_t = 4;
        (libc::getsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERPIDFD, (&raw mut pidfd).cast(), &raw mut len) == 0)
            .then(|| OwnedFd::from_raw_fd(pidfd))
    };
    Ok((cred.pid, made))
}

// UNSAFE(no crate in Cargo.lock wraps libproc)
// SAFETY: libproc.h's prototype: it reads an audit token and writes at
// most SIZE bytes of the path of the process it names into BUFFER, failing
// with ESRCH once no live process has the token's pid and pid version.
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "a foreign prototype: see the SAFETY comment")]
unsafe extern "C" {
    fn proc_pidpath_audittoken(token: *mut u32, buffer: *mut libc::c_void, size: u32) -> libc::c_int;
}

/// The pid of the process at the other end of SOCKET, and a descriptor
/// that watches that very process ([`process_fd`]). The socket's audit
/// token (`LOCAL_PEERTOKEN`, which rustix does not read) holds the peer's
/// pid and the pid's version at connect. While the token names a live
/// process the pid names the peer, so a token still live once the queue
/// watches the pid proves the queue watches the peer, not a process that
/// took its number after it. A peer gone by then is [`exited_queue`].
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "getsockopt and proc_pidpath_audittoken: see the SAFETY comments")]
pub(crate) fn peer_pid(socket: BorrowedFd<'_>) -> io::Result<(i32, Option<OwnedFd>)> {
    use std::os::fd::AsRawFd;
    let mut token = [0u32; 8];
    let mut len = libc::socklen_t::try_from(size_of_val(&token)).unwrap_or(32);
    // SAFETY: getsockopt writes at most LEN bytes into the local TOKEN, of that size.
    // UNSAFE(rustix has no LOCAL_PEERTOKEN)
    os(unsafe { libc::getsockopt(socket.as_raw_fd(), libc::SOL_LOCAL, libc::LOCAL_PEERTOKEN, token.as_mut_ptr().cast(), &raw mut len) })?;
    // The token's sixth word is the pid; its eighth the pid's version.
    let pid = token[5].cast_signed();
    let watch = process_fd(Pid::from_raw(pid).ok_or_else(|| io::Error::from_raw_os_error(libc::ESRCH))?)?;
    let mut path = [0u8; 4096];
    // SAFETY: the call reads TOKEN and writes at most the buffer's length
    // into PATH, both locals of those sizes.
    // UNSAFE(no crate in Cargo.lock wraps libproc)
    let live = unsafe { proc_pidpath_audittoken(token.as_mut_ptr(), path.as_mut_ptr().cast(), 4096) } > 0;
    if !live && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
        return Ok((pid, Some(exited_queue()?)));
    }
    Ok((pid, Some(watch)))
}

/// The effective uid of the process at the other end of SOCKET
/// (`SO_PEERCRED`).
///
/// # Errors
/// The system's refusal: SOCKET is no connected unix socket.
#[cfg(target_os = "linux")]
pub fn peer_uid(socket: BorrowedFd<'_>) -> io::Result<u32> { Ok(rustix::net::sockopt::socket_peercred(socket)?.uid.as_raw()) }

/// The effective uid of the process at the other end of SOCKET
/// (`getpeereid`, which rustix does not make on macOS).
///
/// # Errors
/// The system's refusal: SOCKET is no connected unix socket.
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "getpeereid: see the SAFETY comment")]
pub fn peer_uid(socket: BorrowedFd<'_>) -> io::Result<u32> {
    use std::os::fd::AsRawFd;
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: getpeereid writes the locals UID and GID.
    // UNSAFE(rustix reads peer credentials only on Linux)
    os(unsafe { libc::getpeereid(socket.as_raw_fd(), &raw mut uid, &raw mut gid) })?;
    Ok(uid)
}

/// When process PID started, as a number that tells it from a later
/// process given the same pid: clock ticks since boot, field 22 of
/// `/proc/PID/stat`.
#[cfg(target_os = "linux")]
#[must_use]
pub fn process_start(pid: u32) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = text.rsplit_once(')')?.1;
    after.split_whitespace().nth(19)?.parse().ok()
}

/// When process PID started, as a number that tells it from a later
/// process given the same pid: microseconds since the epoch, as
/// `proc_pidinfo`'s `pbi_start_tvsec` and `pbi_start_tvusec` give it.
#[cfg(target_os = "macos")]
#[must_use]
#[expect(unsafe_code, reason = "proc_pidinfo: see the SAFETY comment")]
pub fn process_start(pid: u32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = libc::c_int::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
    let pid = libc::c_int::try_from(pid).ok()?;
    // SAFETY: proc_pidinfo is one system call, which fills INFO, a zeroed
    // record of SIZE bytes, when it returns SIZE.
    // UNSAFE(no crate reads another process's start time on macOS)
    let info = unsafe { (libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size) == size).then(|| info.assume_init())? };
    Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

/// Have orphaned descendants reparented to this process.
#[cfg(target_os = "linux")]
pub(crate) fn become_subreaper() { let _ = rustix::process::set_child_subreaper(Some(rustix::process::getpid())); }

/// macOS has no subreaper: orphaned descendants go to launchd.
#[cfg(target_os = "macos")]
pub(crate) fn become_subreaper() {}

/// The executable this process runs, as a path that opens it.
#[cfg(target_os = "linux")]
pub(crate) fn own_executable() -> PathBuf { PathBuf::from("/proc/self/exe") }

/// The executable this process runs, as a path that opens it.
#[cfg(target_os = "macos")]
pub(crate) fn own_executable() -> PathBuf { std::env::current_exe().unwrap_or_default() }

/// Eight bytes of entropy, or zeros.
#[cfg(target_os = "linux")]
pub(crate) fn entropy() -> [u8; 8] {
    let mut entropy = [0u8; 8];
    let _ = rustix::rand::getrandom(&mut entropy, rustix::rand::GetRandomFlags::empty());
    entropy
}

/// Eight bytes of entropy, or zeros.
#[cfg(target_os = "macos")]
pub(crate) fn entropy() -> [u8; 8] {
    let mut entropy = [0u8; 8];
    let _ = getrandom::fill(&mut entropy);
    entropy
}

/// A pipe, both ends close-on-exec.
#[cfg(target_os = "linux")]
pub(crate) fn pipe() -> io::Result<(OwnedFd, OwnedFd)> { Ok(rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?) }

/// A pipe, both ends close-on-exec. macOS makes a pipe without the flag,
/// so a child another thread forks in between may inherit it: the
/// keeper's own children close every descriptor their spec does not name.
#[cfg(target_os = "macos")]
pub(crate) fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let (read, write) = rustix::pipe::pipe()?;
    cloexec(&read)?;
    cloexec(&write)?;
    Ok((read, write))
}

/// A stream socketpair, both ends close-on-exec.
#[cfg(target_os = "linux")]
pub(crate) fn socketpair() -> io::Result<(OwnedFd, OwnedFd)> {
    use rustix::net::{AddressFamily, SocketFlags, SocketType};
    Ok(rustix::net::socketpair(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC, None)?)
}

/// A stream socketpair, both ends close-on-exec, as [`pipe`] makes them.
#[cfg(target_os = "macos")]
pub(crate) fn socketpair() -> io::Result<(OwnedFd, OwnedFd)> {
    use rustix::net::{AddressFamily, SocketFlags, SocketType};
    let (a, b) = rustix::net::socketpair(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::empty(), None)?;
    cloexec(&a)?;
    cloexec(&b)?;
    Ok((a, b))
}

#[cfg(target_os = "macos")]
pub(crate) fn cloexec(fd: impl std::os::fd::AsFd) -> io::Result<()> { Ok(rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC)?) }

/// The slave of the pty MASTER, close-on-exec and not the caller's
/// controlling terminal: by the master itself, so no path can be swapped.
#[cfg(target_os = "linux")]
pub(crate) fn pty_slave(master: &OwnedFd) -> io::Result<OwnedFd> {
    use rustix::pty::OpenptFlags;
    Ok(rustix::pty::ioctl_tiocgptpeer(master, OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?)
}

/// The slave of the pty MASTER, close-on-exec and not the caller's
/// controlling terminal: by its name, as macOS has no `TIOCGPTPEER`.
#[cfg(target_os = "macos")]
pub(crate) fn pty_slave(master: &OwnedFd) -> io::Result<OwnedFd> {
    use rustix::fs::{Mode, OFlags};
    let name = rustix::pty::ptsname(master, Vec::new())?;
    Ok(rustix::fs::open(name.as_c_str(), OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())?)
}

/// The calling thread's errno.
///
/// # Safety
/// None beyond the call's own; callable between fork and exec.
// UNSAFE(std reads errno only through io::Error, which a forked child should not build)
#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "reading errno in a forked child: see the SAFETY comment")]
pub(crate) unsafe fn errno() -> i32 {
    // SAFETY: the C library's errno location is valid for the thread.
    // UNSAFE(std reads errno only through io::Error, which a forked child should not build)
    unsafe { *libc::__errno_location() }
}

/// The calling thread's errno.
///
/// # Safety
/// None beyond the call's own; callable between fork and exec.
// UNSAFE(std reads errno only through io::Error, which a forked child should not build)
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "reading errno in a forked child: see the SAFETY comment")]
pub(crate) unsafe fn errno() -> i32 {
    // SAFETY: the C library's errno location is valid for the thread.
    // UNSAFE(std reads errno only through io::Error, which a forked child should not build)
    unsafe { *libc::__error() }
}

/// The descriptor table's size, read before a fork for [`close_between`]:
/// none on Linux, whose `close_range` takes any bound.
#[cfg(target_os = "linux")]
pub(crate) fn descriptor_table_size() -> i32 { i32::MAX }

/// The descriptor table's size (`getdtablesize`), read before a fork for
/// [`close_between`].
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "getdtablesize: see the SAFETY comment")]
pub(crate) fn descriptor_table_size() -> i32 {
    // SAFETY: getdtablesize takes nothing and reads no memory.
    // UNSAFE(rustix has no getdtablesize, and its getrlimit has no macOS table cap)
    unsafe { libc::getdtablesize() }
}

/// Close every descriptor from LOW to HIGH, both included.
///
/// # Safety
/// The caller owns every descriptor in the range, or none is open there:
/// no `OwnedFd` may be used after this closes its number.
// UNSAFE(no safe API closes descriptors by number)
#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "closing by number: see the SAFETY comment")]
pub(crate) unsafe fn close_between(low: i32, high: u32, _table: i32) {
    // SAFETY: the caller owns what the range holds.
    // UNSAFE(no safe API closes descriptors by number)
    unsafe { libc::close_range(low.cast_unsigned(), high, 0); }
}

/// Close every descriptor from LOW to HIGH, both included, one by one, as
/// macOS has no `close_range`: below TABLE, the descriptor table's size
/// ([`descriptor_table_size`]), and below the length the kernel has grown
/// this process's table to (`proc_pidinfo`'s `pbi_nfiles`), which every
/// open descriptor is under, so a table of a million costs no million
/// closes.
///
/// # Safety
/// As the Linux twin's. Only system calls into the stack, so a forked
/// child may call it.
// UNSAFE(no safe API closes descriptors by number)
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "closing by number: see the SAFETY comment")]
pub(crate) unsafe fn close_between(low: i32, high: u32, table: i32) {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = libc::c_int::try_from(size_of::<libc::proc_bsdinfo>()).unwrap_or(0);
    // SAFETY: the caller owns what the range holds. proc_pidinfo is one
    // system call, which fills INFO, a zeroed record of SIZE bytes, when
    // it returns SIZE.
    // UNSAFE(no safe API closes descriptors by number, and no crate reads a process's descriptor table length)
    unsafe {
        let grown = (libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size) == size)
            .then(|| i32::try_from(info.assume_init().pbi_nfiles).unwrap_or(table));
        let top = i32::try_from(high).unwrap_or(i32::MAX).min(grown.unwrap_or(table).min(table) - 1);
        for fd in low..=top { libc::close(fd); }
    }
}

/// The highest signal number the system has.
#[cfg(target_os = "linux")]
pub(crate) const LAST_SIGNAL: i32 = 64;

/// The highest signal number the system has.
#[cfg(target_os = "macos")]
pub(crate) const LAST_SIGNAL: i32 = 31;

/// The ioctl that makes a terminal the controlling one.
#[cfg(target_os = "linux")]
pub(crate) use libc::TIOCSCTTY;

/// The ioctl that makes a terminal the controlling one, as `ioctl` takes it.
#[cfg(target_os = "macos")]
pub(crate) const TIOCSCTTY: libc::c_ulong = libc::TIOCSCTTY as libc::c_ulong;

/// A spec's mode BITS (a umask), as the system's mode.
#[cfg(target_os = "linux")]
pub(crate) fn mode(bits: u32) -> rustix::fs::Mode { rustix::fs::Mode::from_raw_mode(bits) }

/// A spec's mode BITS (a umask), as the system's mode, whose `mode_t` is
/// 16 bits on macOS: only the permission bits are taken.
#[cfg(target_os = "macos")]
pub(crate) fn mode(bits: u32) -> rustix::fs::Mode { rustix::fs::Mode::from_raw_mode(u16::try_from(bits & 0o7777).unwrap_or(0)) }

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::os::fd::AsFd;

    /// A peer's audit token names it while it lives: the queue for this
    /// process, both ends of the socket, watches a live process.
    #[test]
    fn a_live_peer_is_watched_by_its_token() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().expect("socketpair");
        let (pid, watch) = super::peer_pid(a.as_fd()).expect("peer");
        assert_eq!(pid, std::process::id().cast_signed());
        assert!(!super::exited(watch.expect("queue").as_fd()));
        assert!(super::exited(super::exited_queue().expect("queue").as_fd()));
    }
}

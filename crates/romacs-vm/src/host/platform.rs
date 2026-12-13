//! The host's calls that differ between Linux and macOS and need no unsafe
//! code, each Linux's beside its macOS twin. host/sys.rs holds the ones
//! that call the C library.
//!
//! macOS makes descriptors without the flags Linux sets as it makes them
//! (`pipe2`, `SOCK_CLOEXEC`, `accept4`), so there they are set right
//! after, and a child another thread forks in between may inherit one. A
//! socket there also gets `SO_NOSIGPIPE`, as Linux's sends pass
//! `MSG_NOSIGNAL`. Its wakeup descriptor, in place of an eventfd, is an
//! unlinked FIFO opened for reading and writing. Its umask is read by
//! setting it and putting it back, and it has no CPU affinity and no
//! parent-death signal: a thread watching the parent's exit stands in for
//! it where a process may run one (`end_with_parent`).
use std::io;
use std::os::fd::{AsFd, OwnedFd};

use rustix::net::{AddressFamily, SocketAddrAny, SocketType};

/// A close-on-exec pipe (read end, write end), nonblocking if NONBLOCK.
#[cfg(target_os = "linux")]
pub(super) fn pipe(nonblock: bool) -> rustix::io::Result<(OwnedFd, OwnedFd)> {
    use rustix::pipe::PipeFlags;
    rustix::pipe::pipe_with(if nonblock { PipeFlags::CLOEXEC | PipeFlags::NONBLOCK } else { PipeFlags::CLOEXEC })
}

/// A close-on-exec pipe (read end, write end), nonblocking if NONBLOCK.
#[cfg(target_os = "macos")]
pub(super) fn pipe(nonblock: bool) -> rustix::io::Result<(OwnedFd, OwnedFd)> {
    let (read, write) = rustix::pipe::pipe()?;
    for end in [&read, &write] { flags(end, nonblock)?; }
    Ok((read, write))
}

/// Mark FD close-on-exec, and nonblocking if NONBLOCK.
#[cfg(target_os = "macos")]
fn flags(fd: impl AsFd, nonblock: bool) -> rustix::io::Result<()> {
    rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
    if nonblock { rustix::io::ioctl_fionbio(&fd, true)?; }
    Ok(())
}

/// A close-on-exec socket of FAMILY and KIND, nonblocking if NONBLOCK.
#[cfg(target_os = "linux")]
pub(super) fn socket(family: AddressFamily, kind: SocketType, nonblock: bool) -> rustix::io::Result<OwnedFd> {
    use rustix::net::SocketFlags;
    rustix::net::socket_with(family, kind, if nonblock { SocketFlags::CLOEXEC | SocketFlags::NONBLOCK } else { SocketFlags::CLOEXEC }, None)
}

/// A close-on-exec socket of FAMILY and KIND, nonblocking if NONBLOCK,
/// that raises no SIGPIPE.
#[cfg(target_os = "macos")]
pub(super) fn socket(family: AddressFamily, kind: SocketType, nonblock: bool) -> rustix::io::Result<OwnedFd> {
    let socket = rustix::net::socket(family, kind, None)?;
    flags(&socket, nonblock)?;
    rustix::net::sockopt::set_socket_nosigpipe(&socket, true)?;
    Ok(socket)
}

/// A close-on-exec pair of unix sockets of KIND, nonblocking if NONBLOCK.
#[cfg(target_os = "linux")]
pub(super) fn socketpair(kind: SocketType, nonblock: bool) -> rustix::io::Result<(OwnedFd, OwnedFd)> {
    use rustix::net::SocketFlags;
    rustix::net::socketpair(AddressFamily::UNIX, kind, if nonblock { SocketFlags::CLOEXEC | SocketFlags::NONBLOCK } else { SocketFlags::CLOEXEC }, None)
}

/// A close-on-exec pair of unix sockets of KIND, nonblocking if NONBLOCK,
/// that raise no SIGPIPE.
#[cfg(target_os = "macos")]
pub(super) fn socketpair(kind: SocketType, nonblock: bool) -> rustix::io::Result<(OwnedFd, OwnedFd)> {
    let (a, b) = rustix::net::socketpair(AddressFamily::UNIX, kind, rustix::net::SocketFlags::empty(), None)?;
    for end in [&a, &b] {
        flags(end, nonblock)?;
        rustix::net::sockopt::set_socket_nosigpipe(end, true)?;
    }
    Ok((a, b))
}

/// A connection from LISTENER, close-on-exec, and its peer's address.
#[cfg(target_os = "linux")]
pub(super) fn accept(listener: impl AsFd) -> rustix::io::Result<(OwnedFd, Option<SocketAddrAny>)> {
    rustix::net::acceptfrom_with(listener, rustix::net::SocketFlags::CLOEXEC)
}

/// A connection from LISTENER, close-on-exec and raising no SIGPIPE, and
/// its peer's address.
#[cfg(target_os = "macos")]
pub(super) fn accept(listener: impl AsFd) -> rustix::io::Result<(OwnedFd, Option<SocketAddrAny>)> {
    let (socket, address) = rustix::net::acceptfrom(listener)?;
    flags(&socket, false)?;
    rustix::net::sockopt::set_socket_nosigpipe(&socket, true)?;
    Ok((socket, address))
}

/// A pty master, read-write, close-on-exec, not the controlling terminal.
#[cfg(target_os = "linux")]
pub(super) fn openpt() -> rustix::io::Result<OwnedFd> {
    use rustix::pty::OpenptFlags;
    rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
}

/// A pty master, read-write, close-on-exec, not the controlling terminal.
#[cfg(target_os = "macos")]
pub(super) fn openpt() -> rustix::io::Result<OwnedFd> {
    use rustix::pty::OpenptFlags;
    let master = rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    flags(&master, false)?;
    Ok(master)
}

/// A close-on-exec, nonblocking wakeup descriptor no file names: readable
/// once written, until read. An eventfd.
#[cfg(target_os = "linux")]
pub(super) fn wake_fd() -> io::Result<OwnedFd> {
    use rustix::event::EventfdFlags;
    Ok(rustix::event::eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?)
}

/// A close-on-exec, nonblocking wakeup descriptor no file names: readable
/// once written, until read. macOS has no eventfd, so it is a FIFO, made in
/// the temporary directory, opened for reading and writing, and unlinked:
/// a write of 8 bytes wakes, and a read of 8 takes the wake. Unlike an
/// eventfd's, writes queue rather than add: a reader that takes 8 bytes may
/// be woken once more, and a full FIFO refuses a write while a wake is
/// already pending.
#[cfg(target_os = "macos")]
pub(super) fn wake_fd() -> io::Result<OwnedFd> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(|_| io::Error::from_raw_os_error(libc::EIO))?;
    let path = std::env::temp_dir().join(format!("romacs-wake-{}-{:016x}", std::process::id(), u64::from_ne_bytes(random)));
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    super::sys::mkfifo(&name, 0o600)?;
    let opened = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(&path);
    let _ = std::fs::remove_file(&path);
    Ok(opened?.into())
}

/// A umask of BITS as the system's mode, whose `mode_t` is 16 bits on macOS.
#[cfg(target_os = "macos")]
fn mode(bits: u32) -> rustix::fs::Mode { rustix::fs::Mode::from_raw_mode(u16::try_from(bits & 0o7777).unwrap_or(0)) }

/// MODE's bits, from macOS's 16-bit `mode_t`.
#[cfg(target_os = "macos")]
fn mode_bits(mode: rustix::fs::Mode) -> u32 { u32::from(mode.bits()) }

/// umask(2): the mask MASK, in place of the process's.
#[cfg(target_os = "linux")]
pub(super) fn set_umask(mask: u32) { rustix::process::umask(rustix::fs::Mode::from_raw_mode(mask)); }

/// The process's umask, as GNU's realmask: read once, the first time it is
/// asked, by setting a mask and putting the old one back, as there is no
/// /proc, and kept from then on (`set_umask`), so no later read changes
/// the mask under a file another thread creates. A file made during that
/// one read gets mask 077, private rather than exposed.
#[cfg(target_os = "macos")]
#[expect(clippy::unnecessary_wraps, reason = "Linux's twin reads a file, which can fail")]
pub(super) fn umask() -> io::Result<u32> { Ok(kept_umask().load(std::sync::atomic::Ordering::SeqCst)) }

/// umask(2): the mask MASK, in place of the process's, and kept.
#[cfg(target_os = "macos")]
pub(super) fn set_umask(mask: u32) {
    let kept = kept_umask();
    rustix::process::umask(mode(mask));
    kept.store(mask & 0o7777, std::sync::atomic::Ordering::SeqCst);
}

/// The umask kept since its one read.
#[cfg(target_os = "macos")]
fn kept_umask() -> &'static std::sync::atomic::AtomicU32 {
    static UMASK: std::sync::OnceLock<std::sync::atomic::AtomicU32> = std::sync::OnceLock::new();
    UMASK.get_or_init(|| {
        let mask = rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
        rustix::process::umask(mask);
        std::sync::atomic::AtomicU32::new(mode_bits(mask))
    })
}

/// Have the kernel send SIGTERM to this process when the thread that
/// started it ends.
#[cfg(target_os = "linux")]
pub(super) fn parent_death_signal(signal: rustix::process::Signal) -> rustix::io::Result<()> {
    rustix::process::set_parent_process_death_signal(Some(signal))
}

/// Refused: macOS has no parent-death signal, so a child outlives a parent
/// that ends without ending it.
#[cfg(target_os = "macos")]
pub(super) fn parent_death_signal(_signal: rustix::process::Signal) -> rustix::io::Result<()> { Err(rustix::io::Errno::NOSYS) }

/// SIGTERM to this process once the thread that started it ends: the
/// death signal.
#[cfg(target_os = "linux")]
pub(super) fn end_with_parent(_parent: u32) -> io::Result<()> {
    Ok(parent_death_signal(rustix::process::Signal::TERM)?)
}

/// SIGTERM to this process once PARENT exits, as Linux's death signal
/// would send it: a thread waits on a kqueue watching PARENT's exit
/// (`romacs_keeper::spawn::Pidfd`), which fires at once for a parent gone
/// already. A process, not a thread, is watched, so a parent's other
/// threads ending does not end this one.
#[cfg(target_os = "macos")]
pub(super) fn end_with_parent(parent: u32) -> io::Result<()> {
    let pid = i32::try_from(parent).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let exit = romacs_keeper::spawn::Pidfd::open(pid)?;
    std::thread::Builder::new().name("romacs-parent".into()).stack_size(64 * 1024).spawn(move || {
        use rustix::event::{PollFd, PollFlags};
        loop {
            match rustix::event::poll(&mut [PollFd::new(&exit, PollFlags::IN)], None) {
                Ok(0) | Err(rustix::io::Errno::INTR) => {}
                Ok(_) => break,
                Err(_) => return,
            }
        }
        let _ = rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::TERM);
    })?;
    Ok(())
}

/// The processors the calling thread may run on, if the system says.
#[cfg(target_os = "linux")]
pub(super) fn affinity_count() -> Option<u32> { rustix::thread::sched_getaffinity(None).ok().map(|cpus| cpus.count()) }

/// None: macOS binds no thread to processors.
#[cfg(target_os = "macos")]
pub(super) fn affinity_count() -> Option<u32> { None }

/// The kernel's nodename, as /proc/sys/kernel/hostname gives it: with a
/// trailing newline.
#[cfg(target_os = "linux")]
pub(super) fn hostname() -> io::Result<String> { std::fs::read_to_string("/proc/sys/kernel/hostname") }

/// The kernel's nodename (uname), with a trailing newline as Linux's
/// /proc/sys/kernel/hostname gives it.
#[cfg(target_os = "macos")]
#[expect(clippy::unnecessary_wraps, reason = "Linux's twin reads a file, which can fail")]
pub(super) fn hostname() -> io::Result<String> {
    Ok(format!("{}\n", rustix::system::uname().nodename().to_string_lossy()))
}

//! The calls whose system differs: a region's file that cannot be resized,
//! and a socket's send and receive flags.
//!
//! On Linux a region is a memfd sealed against shrinking and growing, a
//! send never raises SIGPIPE (`MSG_NOSIGNAL`), and received descriptors are
//! close-on-exec as they arrive (`MSG_CMSG_CLOEXEC`).
//!
//! Elsewhere (macOS) a region is a POSIX shared memory object, unlinked
//! once open: the kernel sizes it once, to whole pages, and refuses every
//! later resize, which is the seal the reader needs. (A system whose shared
//! memory reports a file type, or can be resized, fails `is_fixed`: its
//! regions are refused, never trusted.) The socket is set not
//! to raise SIGPIPE before each send (`SO_NOSIGPIPE`), and received
//! descriptors are made close-on-exec just after the receive: a fork and
//! exec on another thread between the two may pass one on.
use std::io::{self, IoSlice};
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;

use rustix::net::{RecvFlags, SendAncillaryBuffer, SendFlags};

/// A new file of LEN bytes, zeroed, that no process can resize.
#[cfg(target_os = "linux")]
pub(crate) fn fixed_file(len: u64) -> io::Result<OwnedFd> {
    use rustix::fs::MemfdFlags;
    let fd = rustix::fs::memfd_create(c"romacs-region", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?;
    std::fs::File::from(fd.try_clone()?).set_len(len)?;
    rustix::fs::fcntl_add_seals(&fd, SEALS)?;
    Ok(fd)
}

/// A region's seals: it can be neither resized nor sealed further.
#[cfg(target_os = "linux")]
const SEALS: rustix::fs::SealFlags = rustix::fs::SealFlags::SHRINK.union(rustix::fs::SealFlags::GROW).union(rustix::fs::SealFlags::SEAL);

#[cfg(not(target_os = "linux"))]
pub(crate) fn fixed_file(len: u64) -> io::Result<OwnedFd> {
    let fd = shared_memory()?;
    // The first size is the only one: the kernel refuses any later resize.
    std::fs::File::from(fd.try_clone()?).set_len(len)?;
    Ok(fd)
}

/// A new, unnamed POSIX shared memory object, closed on exec (`shm_open`
/// sets `FD_CLOEXEC` itself). Its name exists only between the open and the
/// unlink; one a crashed process left is skipped.
#[cfg(not(target_os = "linux"))]
fn shared_memory() -> io::Result<OwnedFd> {
    use rustix::fs::Mode;
    use rustix::shm::OFlags;
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        // macOS allows 31 bytes of name.
        let name = format!("/romacs-r{:x}-{:x}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        match rustix::shm::open(name.as_str(), OFlags::CREATE | OFlags::EXCL | OFlags::RDWR, Mode::RUSR | Mode::WUSR) {
            Ok(fd) => {
                rustix::shm::unlink(name.as_str())?;
                return Ok(fd);
            }
            Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// Whether no process can shrink or grow the file FD names.
#[cfg(target_os = "linux")]
pub(crate) fn is_fixed(fd: BorrowedFd<'_>) -> bool {
    use rustix::fs::SealFlags;
    rustix::fs::fcntl_get_seals(fd).is_ok_and(|seals| seals.contains(SealFlags::SHRINK | SealFlags::GROW))
}

/// A shared memory object is the one kind of file whose mode has no type,
/// and once it has a size it keeps it.
#[cfg(not(target_os = "linux"))]
pub(crate) fn is_fixed(fd: BorrowedFd<'_>) -> bool {
    rustix::fs::fstat(fd).is_ok_and(|stat| rustix::fs::FileType::from_raw_mode(stat.st_mode) == rustix::fs::FileType::Unknown && stat.st_size > 0)
}

/// Send BYTES and CONTROL on SOCKET, which never raises SIGPIPE.
#[cfg(target_os = "linux")]
pub(crate) fn send(socket: &UnixStream, bytes: &[IoSlice<'_>], control: &mut SendAncillaryBuffer<'_, '_, '_>) -> rustix::io::Result<usize> {
    rustix::net::sendmsg(socket, bytes, control, SendFlags::NOSIGNAL)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn send(socket: &UnixStream, bytes: &[IoSlice<'_>], control: &mut SendAncillaryBuffer<'_, '_, '_>) -> rustix::io::Result<usize> {
    rustix::net::sockopt::set_socket_nosigpipe(socket, true)?;
    rustix::net::sendmsg(socket, bytes, control, SendFlags::empty())
}

/// Bytes of room for one receive's control messages. Linux discards the
/// descriptors that do not fit (`MSG_CTRUNC`), so room for `MAX_FDS` is
/// enough.
#[cfg(target_os = "linux")]
pub(crate) const CONTROL_LEN: usize = 64;

/// XNU installs every descriptor a message carries and names only those that
/// fit, leaving the rest open and unnamed, so the room holds the most one
/// message carries. `sockargs` takes a sender's control data into one mbuf
/// cluster (`MCLBYTES`, 2048 bytes) after doubling all but its header for
/// 64-bit descriptors, so the data is at most 1030 bytes: 254 descriptors.
/// One receive on a stream socket takes one message's control data, never
/// two.
#[cfg(not(target_os = "linux"))]
pub(crate) const CONTROL_LEN: usize = 1032;

/// The most descriptors one message carries on macOS.
#[cfg(not(target_os = "linux"))]
pub(crate) const MOST_FDS: usize = 254;

/// Whether a receive brought descriptors no record may carry: TRUNCATED, as
/// the kernel says, with ARRIVED descriptors in hand. Linux's room holds no
/// more than the kernel truncates to.
#[cfg(target_os = "linux")]
pub(crate) fn overflowed(truncated: bool, _: usize) -> bool {
    truncated
}

/// macOS's room holds every descriptor a message carries, so too many is
/// counted, not truncated.
#[cfg(not(target_os = "linux"))]
pub(crate) fn overflowed(truncated: bool, arrived: usize) -> bool {
    truncated || arrived > crate::channel::MAX_FDS
}

/// The flags of a receive.
#[cfg(target_os = "linux")]
pub(crate) const RECEIVE_FLAGS: RecvFlags = RecvFlags::CMSG_CLOEXEC;
#[cfg(not(target_os = "linux"))]
pub(crate) const RECEIVE_FLAGS: RecvFlags = RecvFlags::empty();

/// Make the descriptors a receive brought close-on-exec, where the receive
/// did not.
#[cfg(target_os = "linux")]
pub(crate) fn close_on_exec(_: &[OwnedFd]) {}

/// Setting a flag on a descriptor this process owns cannot fail.
#[cfg(not(target_os = "linux"))]
pub(crate) fn close_on_exec(fds: &[OwnedFd]) {
    for fd in fds {
        let _ = rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC);
    }
}

//! File notification (`prim/leaf/inotify.rs`, `file_watch/`): GNU
//! inotify.c's one instance per Emacs, whose descriptor the keyboard waits
//! poll.
//!
//! On Linux these are inotify's system calls. On macOS there is no inotify,
//! and Romacs has no kqueue backend yet: each call fails with ENOSYS, and
//! lisp/vm/inotify.el does not provide the `inotify` feature there, so
//! filenotify.el finds no library and `file-notify-add-watch` signals
//! `file-notify-error`, as GNU built without file notification does.

use std::ffi::CStr;
use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};

#[cfg(target_os = "linux")]
use super::os;
use super::record::gate;

/// Whether this system has inotify, the Linux kernel's: elsewhere every
/// call here refuses with ENOSYS.
// HOST(pure): which system calls this build makes
#[must_use]
pub fn inotify_possible() -> bool { cfg!(target_os = "linux") }

/// `inotify_init1(2)`, close-on-exec and nonblocking.
// HOST(acquisition): a file-notify descriptor or watch
#[cfg(target_os = "linux")]
pub fn inotify_init() -> io::Result<OwnedFd> {
    use rustix::fs::inotify::CreateFlags;
    gate(|| "inotify".into())?;
    rustix::fs::inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).map_err(os)
}

/// No file notification instance here: ENOSYS.
// HOST(acquisition): a file-notify descriptor or watch
#[cfg(target_os = "macos")]
pub fn inotify_init() -> io::Result<OwnedFd> {
    gate(|| "inotify".into())?;
    Err(unavailable())
}

/// `inotify_add_watch(2)`: PATH's watch descriptor on FD with MASK.
// HOST(acquisition): a file-notify descriptor or watch
#[cfg(target_os = "linux")]
pub fn inotify_add_watch(fd: BorrowedFd<'_>, path: &CStr, mask: u32) -> io::Result<i32> {
    gate(|| format!("inotify watch {}", path.to_string_lossy()))?;
    rustix::fs::inotify::add_watch(fd, path, rustix::fs::inotify::WatchFlags::from_bits_retain(mask)).map_err(os)
}

/// No watch here: ENOSYS.
// HOST(acquisition): a file-notify descriptor or watch
#[cfg(target_os = "macos")]
pub fn inotify_add_watch(_: BorrowedFd<'_>, path: &CStr, _: u32) -> io::Result<i32> {
    gate(|| format!("inotify watch {}", path.to_string_lossy()))?;
    Err(unavailable())
}

/// `inotify_rm_watch(2)`.
// HOST(escape): drops a watch: no inverse
#[cfg(target_os = "linux")]
pub fn inotify_rm_watch(fd: BorrowedFd<'_>, wd: i32) -> io::Result<()> {
    rustix::fs::inotify::remove_watch(fd, wd).map_err(os)
}

/// No watch to drop here: ENOSYS.
// HOST(escape): drops a watch: no inverse
#[cfg(target_os = "macos")]
pub fn inotify_rm_watch(_: BorrowedFd<'_>, _: i32) -> io::Result<()> {
    Err(unavailable())
}

/// The `struct inotify_event` records queued on FD, as their bytes; none
/// when nothing is queued (FD is nonblocking).
// HOST(take): the queued file-notify events, nonblocking, consumed
#[cfg(target_os = "linux")]
pub fn inotify_read(fd: BorrowedFd<'_>) -> io::Result<Vec<u8>> {
    let queued = rustix::io::ioctl_fionread(fd).map_err(os)?;
    // One record at least, whatever FIONREAD said, so a read never fails
    // with EINVAL for a buffer too small for the next record.
    let mut buffer = vec![0u8; (queued as usize).max(std::mem::size_of::<libc::inotify_event>() + 256)];
    match rustix::io::read(fd, &mut buffer[..]) {
        Ok(n) => { buffer.truncate(n); Ok(buffer) }
        Err(rustix::io::Errno::AGAIN) => Ok(Vec::new()),
        Err(e) => Err(os(e)),
    }
}

/// No events here: ENOSYS.
// HOST(take): the queued file-notify events, nonblocking, consumed
#[cfg(target_os = "macos")]
pub fn inotify_read(_: BorrowedFd<'_>) -> io::Result<Vec<u8>> {
    Err(unavailable())
}

#[cfg(target_os = "macos")]
fn unavailable() -> io::Error {
    io::Error::from_raw_os_error(libc::ENOSYS)
}

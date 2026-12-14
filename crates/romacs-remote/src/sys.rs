//! The calls that differ between Linux and macOS, each Linux's beside its
//! macOS twin: a pipe made close-on-exec (and nonblocking) at once on
//! Linux, after it is made on macOS, and a mode's bits, 16 wide there.
use std::io;
use std::os::fd::OwnedFd;

/// A pipe whose ends are close-on-exec, and nonblocking if NONBLOCK.
#[cfg(target_os = "linux")]
pub(crate) fn pipe(nonblock: bool) -> io::Result<(OwnedFd, OwnedFd)> {
    use rustix::pipe::PipeFlags;
    let flags = if nonblock { PipeFlags::CLOEXEC | PipeFlags::NONBLOCK } else { PipeFlags::CLOEXEC };
    Ok(rustix::pipe::pipe_with(flags)?)
}

/// A pipe whose ends are close-on-exec, and nonblocking if NONBLOCK. macOS
/// has no `pipe2`, so a child forked by another thread in between may
/// inherit the ends.
#[cfg(target_os = "macos")]
pub(crate) fn pipe(nonblock: bool) -> io::Result<(OwnedFd, OwnedFd)> {
    let (read, write) = rustix::pipe::pipe()?;
    for end in [&read, &write] {
        rustix::io::fcntl_setfd(end, rustix::io::FdFlags::CLOEXEC)?;
        if nonblock { rustix::io::ioctl_fionbio(end, true)?; }
    }
    Ok((read, write))
}

/// MODE's bits.
#[cfg(target_os = "linux")]
pub(crate) fn mode_bits(mode: rustix::fs::Mode) -> u32 { mode.bits() }

/// MODE's bits, from macOS's 16-bit `mode_t`.
#[cfg(target_os = "macos")]
pub(crate) fn mode_bits(mode: rustix::fs::Mode) -> u32 { u32::from(mode.bits()) }

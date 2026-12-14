//! The keeper's socket address, whatever the depth of its path.
//!
//! A unix socket address holds a path of 107 bytes, and a runtime
//! directory can be deeper than that. So the keeper binds, and a session
//! connects, through a descriptor of the socket's directory:
//! `/proc/self/fd/N/NAME` names the same file in under 40 bytes, and the
//! directory's own permissions still decide who may reach it. Both sides
//! name the socket by its whole path, so one path is one keeper. No
//! `chdir`: the session has other threads.
//!
//! macOS has no such name (its `/dev/fd/N` is no directory, and its
//! `bindat` and `connectat` are private), so there the socket is named by
//! its path, which must fit the address's 104 bytes: a deeper one is
//! refused with `ENAMETOOLONG`, and says so.

use std::io;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

/// Run WITH on a short name for PATH, made through a descriptor of its
/// directory that lives as long as the call.
#[cfg(target_os = "linux")]
fn through_directory<T>(path: &Path, with: impl FnOnce(PathBuf) -> io::Result<T>) -> io::Result<T> {
    use rustix::fs::{Mode, OFlags};
    use std::os::fd::AsRawFd;
    let directory = path.parent().map(|d| if d.as_os_str().is_empty() { Path::new(".") } else { d });
    let (Some(directory), Some(name)) = (directory, path.file_name()) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a socket's path", path.display())));
    };
    let directory = rustix::fs::open(directory, OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
    with(Path::new("/proc/self/fd").join(directory.as_raw_fd().to_string()).join(name))
}

/// Run WITH on PATH itself, if an address can hold it.
#[cfg(target_os = "macos")]
fn through_directory<T>(path: &Path, with: impl FnOnce(PathBuf) -> io::Result<T>) -> io::Result<T> {
    // sun_path's size on macOS, its terminating NUL included.
    const ROOM: usize = 104;
    if path.as_os_str().len() >= ROOM {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is too long for a socket address here ({ROOM} bytes)", path.display())));
    }
    with(path.to_path_buf())
}

/// Listen at PATH.
///
/// # Errors
/// The system's refusal to open PATH's directory, to bind or to listen.
pub fn bind(path: &Path) -> io::Result<UnixListener> { through_directory(path, UnixListener::bind) }

/// Connect to the socket at PATH.
///
/// # Errors
/// The system's refusal to open PATH's directory or to connect.
pub fn connect(path: &Path) -> io::Result<UnixStream> { through_directory(path, UnixStream::connect) }

/// Connect to the socket at PATH without waiting: the stream is
/// nonblocking, and on Linux a listener whose backlog is full is
/// `WouldBlock`, for the caller to try again (a local connect never
/// completes later). macOS refuses that connect instead: a full backlog
/// is `ConnectionRefused` there, as no listener at all is.
///
/// # Errors
/// As [`connect`], or `WouldBlock`.
pub fn connect_nonblocking(path: &Path) -> io::Result<UnixStream> {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
    through_directory(path, |short| {
        #[cfg(target_os = "linux")]
        let socket = rustix::net::socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::NONBLOCK | SocketFlags::CLOEXEC, None)?;
        #[cfg(target_os = "macos")]
        let socket = {
            let socket = rustix::net::socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::empty(), None)?;
            crate::sys::cloexec(&socket)?;
            rustix::io::ioctl_fionbio(&socket, true)?;
            socket
        };
        rustix::net::connect(&socket, &SocketAddrUnix::new(short)?)?;
        Ok(UnixStream::from(socket))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_path_deeper_than_an_address_binds_and_connects() {
        let base = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
        let top = base.join(format!("rk-address-{}", std::process::id()));
        let directory = top.join("d".repeat(60)).join("e".repeat(60));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("keeper.sock");
        assert!(path.as_os_str().len() > 107);
        assert!(UnixListener::bind(&path).is_err(), "too long for an address by itself");
        let listener = bind(&path).unwrap();
        assert!(path.exists(), "bound at the path itself");
        let _client = connect(&path).unwrap();
        assert!(listener.accept().is_ok());
        std::fs::remove_dir_all(&top).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_path_deeper_than_an_address_is_refused_and_a_short_one_works() {
        let top = std::env::temp_dir().join(format!("rk-address-{}", std::process::id()));
        let deep = top.join("d".repeat(60)).join("e".repeat(60)).join("keeper.sock");
        let refused = bind(&deep).expect_err("too long for an address");
        assert!(refused.to_string().contains("too long"), "{refused}");
        std::fs::create_dir_all(&top).unwrap();
        let path = top.join("keeper.sock");
        let listener = bind(&path).unwrap();
        let _client = connect_nonblocking(&path).unwrap();
        assert!(listener.accept().is_ok());
        std::fs::remove_dir_all(&top).unwrap();
    }
}

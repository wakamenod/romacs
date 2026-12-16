//! What the agent rows ask of the system: file metadata without opening a
//! file, statx on Linux, asking only for the fields named, and fstatat on
//! macOS, which has no statx and answers every field at once; and whether a
//! host process still runs, read from /proc on Linux and from the process
//! table on macOS.
use std::os::fd::AsFd;

/// The fields a caller reads.
#[derive(Clone, Copy)]
pub(super) enum Want {
    Type,
    Mtime,
    SizeMtime,
    Meta,
}

/// What a stat answered: the modification time (seconds, nanoseconds),
/// the inode and the size. A field not wanted may be zero.
pub(super) struct Meta {
    pub mtime: (i64, i64),
    pub ino: u64,
    pub size: u64,
}

/// How a root directory is opened for relative stats and reads: `O_PATH` on
/// Linux, a readable descriptor on macOS, which has no `O_PATH`.
#[cfg(target_os = "linux")]
pub(super) const ROOT: rustix::fs::OFlags = rustix::fs::OFlags::PATH.union(rustix::fs::OFlags::DIRECTORY).union(rustix::fs::OFlags::CLOEXEC);
#[cfg(target_os = "macos")]
pub(super) const ROOT: rustix::fs::OFlags = rustix::fs::OFlags::RDONLY.union(rustix::fs::OFlags::DIRECTORY).union(rustix::fs::OFlags::CLOEXEC);

/// The WANT fields of PATH, relative to DIR, following a symlink; `None`
/// when it cannot be stat'ed.
#[cfg(target_os = "linux")]
pub(super) fn at<P: rustix::path::Arg>(dir: impl AsFd, path: P, want: Want) -> Option<Meta> {
    let mask = match want {
        Want::Type => rustix::fs::StatxFlags::TYPE,
        Want::Mtime => rustix::fs::StatxFlags::MTIME,
        Want::SizeMtime => rustix::fs::StatxFlags::SIZE | rustix::fs::StatxFlags::MTIME,
        Want::Meta => rustix::fs::StatxFlags::MTIME | rustix::fs::StatxFlags::INO | rustix::fs::StatxFlags::SIZE,
    };
    // HOST(rustix::file, pure): reads agent session metadata without opening the file
    let st = rustix::fs::statx(dir, path, rustix::fs::AtFlags::empty(), mask).ok()?;
    Some(Meta { mtime: (st.stx_mtime.tv_sec, i64::from(st.stx_mtime.tv_nsec)), ino: st.stx_ino, size: st.stx_size })
}

/// Every field of PATH, relative to DIR, following a symlink; `None` when
/// it cannot be stat'ed.
#[cfg(target_os = "macos")]
pub(super) fn at<P: rustix::path::Arg>(dir: impl AsFd, path: P, _: Want) -> Option<Meta> {
    // HOST(rustix::file, pure): reads agent session metadata without opening the file
    let st = rustix::fs::statat(dir, path, rustix::fs::AtFlags::empty()).ok()?;
    Some(Meta { mtime: (st.st_mtime, st.st_mtime_nsec), ino: st.st_ino, size: u64::try_from(st.st_size).unwrap_or(0) })
}

/// Whether PID runs, neither a zombie nor dead, and started at START
/// (/proc's starttime, in clock ticks since boot) when that is given.
#[cfg(target_os = "linux")]
pub(super) fn process_alive(pid: u32, start: Option<u64>) -> bool {
    // HOST(std::fs, pure): check supervisor liveness and start time in /proc
    let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some((state, start_ticks)) = parse_proc_stat(&text) else {
        return false;
    };
    !matches!(state, b'Z' | b'X') && start.is_none_or(|expected| start_ticks == expected)
}

/// Whether PID runs, neither a zombie nor dead, as macOS's process table
/// says. A start time is not compared: the agent host records one only
/// from Linux's /proc, in its clock ticks.
#[cfg(target_os = "macos")]
pub(super) fn process_alive(pid: u32, _start: Option<u64>) -> bool {
    i32::try_from(pid).ok().and_then(crate::host::process_state).is_some_and(|(state, _)| state != Some(b'Z'))
}

/// Parse Linux `/proc/<pid>/stat` into `(state_byte, starttime_ticks)`.
#[cfg(target_os = "linux")]
pub(super) fn parse_proc_stat(text: &str) -> Option<(u8, u64)> {
    let after = text.rsplit_once(')')?.1;
    let mut fields = after.split_whitespace();
    let state = fields.next()?.as_bytes().first().copied()?;
    let start_ticks = fields.nth(18)?.parse().ok()?;
    Some((state, start_ticks))
}

#[cfg(test)]
mod tests {
    use super::process_alive;

    #[test]
    fn this_process_runs_and_an_unused_pid_does_not() {
        assert!(process_alive(std::process::id(), None));
        assert!(!process_alive(999_999_999, None));
    }
}

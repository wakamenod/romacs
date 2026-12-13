//! Private endpoint directories for framed browser helpers.
//!
//! Each framed helper binds its private Wayland socket inside a dedicated
//! endpoint root owned by this UID (`<runtime>/romacs/browser/ep` when its
//! socket path fits `sun_path`'s 108 bytes, else `<tmp>/romacs-browser-ep-<uid>`).
//! Inside that root, each helper makes a fresh directory (`p<pid>-<seq>`)
//! without ever removing an existing path, and holds an exclusive advisory
//! `flock` on its `lock` file for its entire lifetime. Stale-endpoint cleanup
//! sweeps only inside our verified root and deletes a subdirectory only after
//! acquiring a non-blocking exclusive `flock` on its `lock` file, proving no
//! live helper in any PID namespace still owns it.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{FlockOperation, Mode, OFlags};

/// Lock file name held exclusively while a helper's endpoint is alive.
pub const LOCK: &str = "lock";

/// Root lock file serializing endpoint creation and stale-endpoint sweeps so a
/// newly created directory is never visible unlocked between `create_new` and
/// its `flock`.
const SWEEP_LOCK: &str = ".sweep.lock";

/// Maximum `sun_path` length on Linux (including trailing NUL).
const SUN_PATH_MAX: usize = 108;

/// Dedicated endpoint root under RUNTIME when an endpoint socket there fits
/// `sun_path`, else under TMP for UID.
#[must_use]
pub fn root(runtime: Option<&Path>, tmp: &Path, uid: u32) -> PathBuf {
    let fits = |dir: &Path| {
        dir.join("romacs/browser/ep/p4294967295-999999/wayland-0").as_os_str().len() < SUN_PATH_MAX
    };
    runtime.filter(|dir| fits(dir))
        .map_or_else(|| tmp.join(format!("romacs-browser-ep-{uid}")), |dir| dir.join("romacs/browser/ep"))
}

/// Both dedicated endpoint roots a helper for UID could have used (runtime and
/// fallback temp root), deduplicated.
#[must_use]
pub fn roots(runtime: Option<&Path>, tmp: &Path, uid: u32) -> Vec<PathBuf> {
    let fallback = tmp.join(format!("romacs-browser-ep-{uid}"));
    let mut out = Vec::with_capacity(2);
    if let Some(rt) = runtime {
        let rt_root = rt.join("romacs/browser/ep");
        if rt_root != fallback {
            out.push(rt_root);
        }
    }
    out.push(fallback);
    out
}

/// Whether PATH is a real directory (not a symlink) owned by UID.
#[must_use]
pub fn owned_dir(path: &Path, uid: u32) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir() && meta.uid() == uid)
}

/// Ensure ROOT exists as a mode-0700 real directory owned by UID.
///
/// # Errors
/// Creating ROOT fails, or an existing entry is a symlink or owned by another UID.
pub fn ensure_root(path: &Path, uid: u32) -> io::Result<()> {
    DirBuilder::new().mode(0o700).recursive(true).create(path)?;
    if !owned_dir(path, uid) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} is not a directory owned by uid {uid}", path.display())));
    }
    Ok(())
}

/// Open and exclusively lock ROOT's sweep lock file, refusing symlinks or
/// files owned by another UID.
fn lock_root(root: &Path, uid: u32) -> io::Result<File> {
    let lock_path = root.join(SWEEP_LOCK);
    let fd = rustix::fs::open(
        &lock_path,
        OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(io::Error::from)?;
    let file = File::from(fd);
    let meta = file.metadata()?;
    if !meta.file_type().is_file() || meta.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a regular file owned by uid {uid}", lock_path.display()),
        ));
    }
    loop {
        match rustix::fs::flock(&file, FlockOperation::LockExclusive) {
            Ok(()) => return Ok(file),
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(io::Error::from(error)),
        }
    }
}

/// Create a fresh endpoint directory under ROOT for PID and acquire an
/// exclusive advisory `flock` on its `lock` file. Serialized under ROOT's
/// `.sweep.lock` so `remove_stale` never observes an unlocked directory. Never
/// removes an existing path.
///
/// # Errors
/// ROOT cannot be created/verified, or the directory, lock file or lock fails.
pub fn create(root: &Path, uid: u32, pid: u32) -> io::Result<(PathBuf, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    ensure_root(root, uid)?;
    let _sweep = lock_root(root, uid)?;
    let dir = loop {
        let candidate = root.join(format!("p{pid}-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        match DirBuilder::new().mode(0o700).create(&candidate) {
            Ok(()) => break candidate,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    };
    let make_lock = || -> io::Result<File> {
        let lock = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(dir.join(LOCK))?;
        rustix::fs::flock(&lock, FlockOperation::NonBlockingLockExclusive).map_err(io::Error::from)?;
        Ok(lock)
    };
    match make_lock() {
        Ok(lock) => Ok((dir, lock)),
        Err(error) => {
            let _ = std::fs::remove_dir_all(&dir);
            Err(error)
        }
    }
}

/// Remove stale endpoint subdirectories inside ROOT owned by UID whose `lock`
/// file can be exclusively locked without blocking. Serialized under ROOT's
/// `.sweep.lock` against concurrent `create` calls. Never touches entries
/// outside ROOT, symlinks, `.sweep.lock`, directories lacking our `lock` file,
/// or live endpoints whose lock is still held.
pub fn remove_stale(root: &Path, uid: u32) {
    if !owned_dir(root, uid) {
        return;
    }
    let Ok(_sweep) = lock_root(root, uid) else { return };
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        if entry.file_name() == SWEEP_LOCK {
            continue;
        }
        let path = entry.path();
        if !owned_dir(&path, uid) {
            continue;
        }
        let lock_path = path.join(LOCK);
        let Ok(fd) = rustix::fs::open(&lock_path, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty()) else {
            continue;
        };
        let lock = File::from(fd);
        if !lock.metadata().is_ok_and(|meta| meta.file_type().is_file() && meta.uid() == uid) {
            continue;
        }
        if rustix::fs::flock(&lock, FlockOperation::NonBlockingLockExclusive).is_ok() {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    /// The uid this process makes files with: the owner of DIR, which it made.
    fn my_uid(dir: &Path) -> u32 { std::fs::metadata(dir).expect("scratch").uid() }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("romacs-ep-proto-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    #[test]
    fn root_prefers_runtime_when_socket_fits_else_tmp_per_uid() {
        let tmp = Path::new("/tmp");
        assert_eq!(root(Some(Path::new("/run/user/1000")), tmp, 1000), PathBuf::from("/run/user/1000/romacs/browser/ep"));
        assert_eq!(root(None, tmp, 1000), PathBuf::from("/tmp/romacs-browser-ep-1000"));
        let long = PathBuf::from(format!("/{}", "r".repeat(80)));
        assert_eq!(root(Some(&long), tmp, 1000), PathBuf::from("/tmp/romacs-browser-ep-1000"));
    }

    #[test]
    fn remove_stale_keeps_foreign_and_locked_dirs_and_removes_unlocked_ones() {
        let base = scratch("stale");
        let uid = my_uid(&base);
        let ep_root = base.join(format!("romacs-browser-ep-{uid}"));
        let foreign_outside = base.join("romacs-browser-999999");
        std::fs::create_dir_all(&foreign_outside).expect("foreign outside");
        let foreign_inside = ep_root.join("foreign-no-lock");
        std::fs::create_dir_all(&foreign_inside).expect("foreign inside");

        let (live_dir, _live_lock) = create(&ep_root, uid, std::process::id()).expect("live");
        let (stale_dir, stale_lock) = create(&ep_root, uid, std::process::id()).expect("stale");
        drop(stale_lock);

        remove_stale(&ep_root, uid);

        assert!(foreign_outside.exists(), "outside dir untouched");
        assert!(foreign_inside.exists(), "dir without lock untouched");
        assert!(live_dir.exists(), "locked endpoint survives");
        assert!(ep_root.join(SWEEP_LOCK).is_file(), "root sweep lock survives");
        assert!(!stale_dir.exists(), "unlocked stale endpoint removed");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn root_sweep_lock_serializes_create_and_remove_stale() {
        let base = scratch("serialize");
        let uid = my_uid(&base);
        let ep_root = base.join(format!("romacs-browser-ep-{uid}"));
        ensure_root(&ep_root, uid).expect("root");
        let held = lock_root(&ep_root, uid).expect("hold sweep lock");

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let root_for_thread = ep_root.clone();
        let worker = std::thread::spawn(move || {
            let (dir, _lock) = create(&root_for_thread, uid, std::process::id()).expect("create");
            let _ = done_tx.send(dir);
        });
        assert!(
            done_rx.recv_timeout(std::time::Duration::from_millis(80)).is_err(),
            "create must wait while root sweep lock is held"
        );
        drop(held);
        let created = done_rx.recv_timeout(std::time::Duration::from_secs(2)).expect("create proceeds after unlock");
        assert!(created.exists());
        worker.join().expect("worker");
        let _ = std::fs::remove_dir_all(base);
    }
}

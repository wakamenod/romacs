//! Index warm-up: after a restart the index's pages are cold, and the first
//! thread a user opens waits on disk for each page it touches (57–231 ms
//! measured, 13–18 ms warm).  A detached low-priority thread reads the
//! index and its WAL once, so their pages are in the page cache ahead of use.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Start warming `index_path` (and its `-wal`, if any) on a background
/// thread at the lowest CPU priority.  Never blocks the caller; any error
/// ends the thread quietly.
pub fn spawn(index_path: &Path) {
    let mut wal = index_path.as_os_str().to_owned();
    wal.push("-wal");
    let files = [index_path.to_path_buf(), PathBuf::from(wal)];
    let _ = std::thread::Builder::new().name("index-warm".into()).spawn(move || {
        lower_priority();
        for path in &files {
            let _ = warm(path);
        }
    });
}

/// Read `path` through once.  `fadvise(WILLNEED)` is not enough: on
/// btrfs over dm-crypt it reads one readahead window (4 MiB of 1.4 GB).
fn warm(path: &Path) -> std::io::Result<()> {
    let mut file = File::open(path)?;
    advise_sequential(&file);
    let mut buf = vec![0u8; 4 << 20];
    while file.read(&mut buf)? > 0 {}
    Ok(())
}

/// Give the calling thread the lowest CPU priority. Linux applies nice per
/// thread; with BFQ it also sets the IO class.
#[cfg(target_os = "linux")]
fn lower_priority() {
    let _ = rustix::process::setpriority_process(Some(rustix::thread::gettid()), 19);
}

/// Elsewhere the thread keeps its priority: macOS lowers one thread only
/// through a C call (background QoS, `PRIO_DARWIN_THREAD`), and this crate
/// forbids unsafe code.
#[cfg(not(target_os = "linux"))]
fn lower_priority() {}

/// Tell the kernel FILE will be read in order.
#[cfg(target_os = "linux")]
fn advise_sequential(file: &File) {
    let _ = rustix::fs::fadvise(file, 0, None, rustix::fs::Advice::Sequential);
}

/// macOS reads ahead on every file unless told not to (`F_RDAHEAD`).
#[cfg(not(target_os = "linux"))]
fn advise_sequential(_: &File) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warm_reads_present_files_and_skips_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let index = dir.path().join("index.sqlite");
        std::fs::write(&index, vec![7u8; 1 << 16]).expect("write");
        assert!(warm(&index).is_ok());
        assert!(warm(&dir.path().join("index.sqlite-wal")).is_err());
    }
}

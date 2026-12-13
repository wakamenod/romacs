//! Where a session finds libcef, and the directory it starts the helper in.
//!
//! Romacs ships no CEF. The session looks for a runtime in the directories
//! `romacs-browser-cef-path` lists, the first that holds one winning
//! ([`find`]). A runtime is either flat, `libcef.so` beside `icudtl.dat`
//! (Arch's `/usr/lib/cef`), or the CEF distribution's split layout,
//! `Release/` and `Resources/` (nixpkgs `cef-binary`, an unpacked CDN tree).
//!
//! libcef reads its data files (`icudtl.dat`, the V8 snapshot, the `.pak`
//! files, `locales/`) from the directory of the executable, which it learns
//! from `/proc/self/exe`. So the helper runs from a staged directory
//! ([`stage`]): a copy of the helper (a symlink would resolve back to where
//! it is installed), beside symlinks to every file of the runtime. The
//! helper links `libcef.so` by rpath `$ORIGIN`, so the staged symlink is the
//! library it loads.

use std::io;
use std::path::{Path, PathBuf};

/// A CEF runtime directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Runtime {
    /// `libcef.so` and `icudtl.dat` in one directory.
    Flat(PathBuf),
    /// The distribution's `Release/` (libraries, snapshots) and
    /// `Resources/` (`icudtl.dat`, `.pak` files, `locales/`).
    Split { release: PathBuf, resources: PathBuf },
}

impl Runtime {
    /// The runtime in DIR, if DIR holds one.
    #[must_use]
    pub fn at(dir: &Path) -> Option<Self> {
        if dir.join("libcef.so").is_file() && dir.join("icudtl.dat").is_file() {
            return Some(Runtime::Flat(dir.to_path_buf()));
        }
        let (release, resources) = (dir.join("Release"), dir.join("Resources"));
        (release.join("libcef.so").is_file() && resources.join("icudtl.dat").is_file()).then_some(Runtime::Split { release, resources })
    }

    /// The directories whose entries make up the staged runtime, in order:
    /// a name in a later one does not replace an earlier one's.
    fn parts(&self) -> Vec<&Path> {
        match self {
            Runtime::Flat(dir) => vec![dir],
            Runtime::Split { release, resources } => vec![release, resources],
        }
    }

    /// The directory that holds `libcef.so`.
    #[must_use]
    pub fn library_dir(&self) -> &Path {
        match self {
            Runtime::Flat(dir) => dir,
            Runtime::Split { release, .. } => release,
        }
    }
}

/// The runtimes in DIRS, in order. A directory that holds none is skipped;
/// the session tries each until a helper starts in one.
#[must_use]
pub fn find(dirs: &[PathBuf]) -> Vec<Runtime> { dirs.iter().filter_map(|dir| Runtime::at(dir)).collect() }

/// The staged directory for RUNTIME and the helper at HELPER, under ROOT,
/// made if it is not there yet; the helper to execute is `romacs-browser`
/// in it. One per runtime and helper build: the name changes when either
/// does.
///
/// # Errors
/// ROOT cannot be written, or HELPER or the runtime cannot be read.
pub fn stage(runtime: &Runtime, helper: &Path, root: &Path) -> io::Result<PathBuf> {
    // The partial directory is one per call: two services in a process
    // (tests) may stage the same runtime at once.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = root.join(key(runtime, helper)?);
    if dir.join(HELPER).is_file() {
        return Ok(dir);
    }
    std::fs::create_dir_all(root)?;
    let call = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let partial = root.join(format!(".partial-{}-{call}", std::process::id()));
    if partial.exists() {
        std::fs::remove_dir_all(&partial)?;
    }
    std::fs::create_dir(&partial)?;
    for part in runtime.parts() {
        for entry in std::fs::read_dir(part)? {
            let entry = entry?;
            let link = partial.join(entry.file_name());
            if entry.file_name() != HELPER && link.symlink_metadata().is_err() {
                std::os::unix::fs::symlink(entry.path(), link)?;
            }
        }
    }
    copy_helper(helper, &partial.join(HELPER))?;
    match std::fs::rename(&partial, &dir) {
        Ok(()) => Ok(dir),
        // Another session staged the same directory first: use theirs.
        Err(_) if dir.join(HELPER).is_file() => {
            std::fs::remove_dir_all(&partial)?;
            Ok(dir)
        }
        Err(error) => Err(error),
    }
}

/// The helper's file name, installed and staged.
pub const HELPER: &str = "romacs-browser";

/// A name for RUNTIME with HELPER, hashed: the runtime's directories, the
/// modification time and entry names of each (an upgrade that adds or
/// removes a file changes them), and the helper's size and modification
/// time.
fn key(runtime: &Runtime, helper: &Path) -> io::Result<String> {
    use std::hash::{Hash, Hasher};
    let meta = std::fs::metadata(helper)?;
    let mut hasher = std::hash::DefaultHasher::new();
    for part in runtime.parts() {
        part.hash(&mut hasher);
        std::fs::metadata(part)?.modified()?.hash(&mut hasher);
        let mut names = std::fs::read_dir(part)?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
        names.sort();
        names.hash(&mut hasher);
    }
    meta.len().hash(&mut hasher);
    meta.modified()?.hash(&mut hasher);
    Ok(format!("{:016x}", hasher.finish()))
}

/// Copy the helper: a reflink where the file system has them, else bytes.
#[cfg(target_os = "linux")]
fn copy_helper(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let source = std::fs::File::open(from)?;
    let target = std::fs::OpenOptions::new().write(true).create_new(true).open(to)?;
    if rustix::fs::ioctl_ficlone(&target, &source).is_err() {
        std::io::copy(&mut &source, &mut &target)?;
    }
    target.set_permissions(std::fs::Permissions::from_mode(0o755))
}

/// Copy the helper: the standard library's copy clones on APFS
/// (`fclonefileat`) and copies bytes elsewhere. TO is in a partial
/// directory made for this call, so nothing is there to overwrite.
#[cfg(not(target_os = "linux"))]
fn copy_helper(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::copy(from, to)?;
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755))
}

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
//!
//! On macOS a runtime is `Chromium Embedded Framework.framework`, in the
//! directory named or in a distribution's `Release/`. The stage is an app
//! bundle as CEF's loader expects one ([`program`]): the helper copied in
//! as the browser process and again as its subprocesses' helper app, and
//! the framework copied whole into `Contents/Frameworks`: the sandbox lets
//! a subprocess read only inside the bundle, by real path, so a link out
//! of it would not do. On APFS each file's copy is a clone, which shares
//! the runtime's blocks. The helper opens the framework itself as it
//! starts, after a subprocess's sandbox.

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
    #[cfg(not(target_os = "macos"))]
    #[must_use]
    pub fn at(dir: &Path) -> Option<Self> {
        if dir.join("libcef.so").is_file() && dir.join("icudtl.dat").is_file() {
            return Some(Runtime::Flat(dir.to_path_buf()));
        }
        let (release, resources) = (dir.join("Release"), dir.join("Resources"));
        (release.join("libcef.so").is_file() && resources.join("icudtl.dat").is_file()).then_some(Runtime::Split { release, resources })
    }

    /// The runtime in DIR: the framework in DIR, or in a distribution's
    /// `Release/`.
    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn at(dir: &Path) -> Option<Self> {
        let framework = |dir: &Path| dir.join(FRAMEWORK).join("Resources/icudtl.dat").is_file();
        if framework(dir) {
            return Some(Runtime::Flat(dir.to_path_buf()));
        }
        let release = dir.join("Release");
        framework(&release).then_some(Runtime::Flat(release))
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

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{lock_path, stage};

/// The staged directory for RUNTIME and the helper at HELPER, under ROOT,
/// made if it is not there yet; the helper to execute is its [`program`].
/// One per runtime and helper build: the name changes when either does.
///
/// # Errors
/// ROOT cannot be written, or HELPER or the runtime cannot be read.
#[cfg(not(target_os = "macos"))]
pub fn stage(runtime: &Runtime, helper: &Path, root: &Path) -> io::Result<PathBuf> {
    // The partial directory is one per call: two services in a process
    // (tests) may stage the same runtime at once.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = root.join(key(runtime, helper)?);
    if complete(&dir) {
        return Ok(dir);
    }
    std::fs::create_dir_all(root)?;
    let call = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let partial = root.join(format!(".partial-{}-{call}", std::process::id()));
    if partial.exists() {
        std::fs::remove_dir_all(&partial)?;
    }
    std::fs::create_dir(&partial)?;
    fill(&partial, runtime, helper)?;
    match std::fs::rename(&partial, &dir) {
        Ok(()) => Ok(dir),
        // Another session staged the same directory first: use theirs.
        Err(_) if complete(&dir) => {
            std::fs::remove_dir_all(&partial)?;
            Ok(dir)
        }
        Err(error) => Err(error),
    }
}

/// The helper's file name, installed and staged.
pub const HELPER: &str = "romacs-browser";

/// Lay out the stage in DIR: RUNTIME's entries linked beside a copy of
/// HELPER.
#[cfg(not(target_os = "macos"))]
fn fill(dir: &Path, runtime: &Runtime, helper: &Path) -> io::Result<()> {
    for part in runtime.parts() {
        for entry in std::fs::read_dir(part)? {
            let entry = entry?;
            let link = dir.join(entry.file_name());
            if entry.file_name() != HELPER && link.symlink_metadata().is_err() {
                std::os::unix::fs::symlink(entry.path(), link)?;
            }
        }
    }
    copy_helper(helper, &dir.join(HELPER))
}

/// Whether the stage DIR is whole.
#[cfg(not(target_os = "macos"))]
fn complete(dir: &Path) -> bool { dir.join(HELPER).is_file() }

/// The program to start in the stage DIR.
#[cfg(not(target_os = "macos"))]
#[must_use]
pub fn program(dir: &Path) -> PathBuf { dir.join(HELPER) }

/// The framework's directory name.
pub const FRAMEWORK: &str = "Chromium Embedded Framework.framework";
/// The sandbox's library, in the framework.
pub const SANDBOX_LIBRARY: &str = "Chromium Embedded Framework.framework/Libraries/libcef_sandbox.dylib";
/// The staged browser bundle, and the subprocesses' helper app in it.
pub const BUNDLE: &str = "romacs-browser.app";
pub const HELPER_APP: &str = "romacs-browser Helper";
/// Their bundle identifiers: macOS keys a bundle's preferences and its
/// keychain items by them, so they never change.
pub const BUNDLE_ID: &str = "org.romacs.browser";
pub const HELPER_APP_ID: &str = "org.romacs.browser.helper";

/// The program to start in the stage DIR: the browser bundle's.
#[cfg(target_os = "macos")]
#[must_use]
pub fn program(dir: &Path) -> PathBuf { dir.join(BUNDLE).join("Contents/MacOS").join(HELPER) }

/// The subprocesses' program in the stage whose browser program is
/// PROGRAM, wherever the stage is.
#[must_use]
pub fn subprocess_program(program: &Path) -> PathBuf {
    let contents = program.parent().and_then(Path::parent).unwrap_or(Path::new("/"));
    contents.join("Frameworks").join(format!("{HELPER_APP}.app/Contents/MacOS/{HELPER_APP}"))
}

/// The directory that holds the framework, for the program EXE: beside
/// the helper app a SUBPROCESS runs in, else the browser bundle's
/// `Frameworks`, as CEF's own loader looks.
#[must_use]
pub fn frameworks(exe: &Path, subprocess: bool) -> PathBuf {
    let dir = exe.parent().unwrap_or(Path::new("/"));
    if subprocess { dir.join("../../..") } else { dir.join("../Frameworks") }
}

/// A bundle's `Info.plist`: EXECUTABLE named IDENTIFIER, with no Dock
/// icon or menu bar of its own.
#[must_use]
pub fn info_plist(executable: &str, identifier: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n\
         \t<key>CFBundleExecutable</key><string>{executable}</string>\n\
         \t<key>CFBundleIdentifier</key><string>{identifier}</string>\n\
         \t<key>CFBundleName</key><string>{executable}</string>\n\
         \t<key>CFBundlePackageType</key><string>APPL</string>\n\
         \t<key>LSUIElement</key><true/>\n\
         \t<key>NSSupportsAutomaticGraphicsSwitching</key><true/>\n\
         </dict>\n</plist>\n"
    )
}

/// A name for RUNTIME with HELPER, hashed: the runtime's directories, the
/// modification time and entry names of each (an upgrade that adds or
/// removes a file changes them), and the helper's size and modification
/// time. On macOS, where the stage copies the framework, the framework's
/// too ([`macos::identity`]): an upgrade in place changes none of the
/// rest.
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
    #[cfg(target_os = "macos")]
    macos::identity(runtime, &mut hasher);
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

//! macOS's stage: the browser bundle, its subprocesses' helper app and a
//! copy of the framework (the module's doc says why), under a root shared
//! by every session of the user.
//!
//! - A stage is built in a partial directory and renamed into place whole,
//!   its manifest (every file and its size) written last; a stage is used
//!   only while every file its manifest names is there. macOS's cleaner of
//!   `$TMPDIR` removes files one by one, so a stage can thin.
//! - A stage is never removed or replaced while it may be in use: a
//!   thinned stage is left where it is and the next free name taken
//!   (`KEY.1`, `KEY.2`, ...). The helper's browser process holds a shared
//!   lock on its stage's lock file for its life ([`lock_path`]), and a
//!   session touches that file as it picks the stage.
//! - Staging holds the root's lock. Under it, a stage other than the one
//!   picked is removed once no helper holds its lock and it was last
//!   picked [`IDLE`] ago; so are partial directories, which only a
//!   staging under the same lock could be filling.

use std::fs::{self, File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::{self, BufRead, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::{BUNDLE_ID, FRAMEWORK, HELPER, HELPER_APP, HELPER_APP_ID, Runtime, copy_helper, info_plist, key, program, subprocess_program};

/// The manifest's file name in a stage.
const MANIFEST: &str = ".manifest";
/// The lock file's name, in the root and in each stage.
const LOCK: &str = ".lock";
/// The prefix of a partial stage's name.
const PARTIAL: &str = ".partial-";
/// How long after it was last picked an unlocked stage is kept.
const IDLE: Duration = Duration::from_hours(1);
/// The most names a key's stages take.
const NAMES: u32 = 16;

/// The staged directory for RUNTIME and the helper at HELPER, under ROOT,
/// made if no whole one is there; the helper to execute is its
/// [`program`]. One per runtime and helper build: the name changes when
/// either does. Stages no helper uses are removed.
///
/// # Errors
/// ROOT cannot be written or locked, or HELPER or the runtime cannot be
/// read.
pub fn stage(runtime: &Runtime, helper: &Path, root: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(root)?;
    let root_lock = lock_file(&root.join(LOCK))?;
    root_lock.lock()?;
    let key = key(runtime, helper)?;
    let dir = pick(root, &key, runtime, helper)?;
    lock_file(&dir.join(LOCK))?.set_modified(SystemTime::now())?;
    prune(root, &dir);
    Ok(dir)
}

/// The lock file of the stage the browser program PROGRAM runs from: the
/// helper holds it shared while it runs.
#[must_use]
pub fn lock_path(program: &Path) -> PathBuf { program.ancestors().nth(4).unwrap_or(Path::new("/")).join(LOCK) }

/// The first of KEY's names under ROOT with a whole stage, else the first
/// free one, staged there. A thinned stage is passed over.
fn pick(root: &Path, key: &str, runtime: &Runtime, helper: &Path) -> io::Result<PathBuf> {
    for n in 0..NAMES {
        let dir = root.join(if n == 0 { key.to_owned() } else { format!("{key}.{n}") });
        if complete(&dir) {
            return Ok(dir);
        }
        if dir.symlink_metadata().is_err() {
            build(root, &dir, runtime, helper)?;
            return Ok(dir);
        }
    }
    Err(io::Error::other(format!("the {NAMES} stages named for {key} are all incomplete")))
}

/// Build the stage DIR in a partial directory under ROOT and rename it
/// into place; a failed build leaves nothing.
fn build(root: &Path, dir: &Path, runtime: &Runtime, helper: &Path) -> io::Result<()> {
    let partial = root.join(format!("{PARTIAL}{}", std::process::id()));
    if partial.symlink_metadata().is_ok() {
        fs::remove_dir_all(&partial)?;
    }
    fs::create_dir(&partial)?;
    let built = fill(&partial, runtime, helper).and_then(|()| write_manifest(&partial)).and_then(|()| fs::rename(&partial, dir));
    if built.is_err() {
        let _ = fs::remove_dir_all(&partial);
    }
    built
}

/// Lay out the stage in DIR: the browser bundle with a copy of HELPER,
/// the subprocesses' helper app with another, and a copy of RUNTIME's
/// framework beside it.
fn fill(dir: &Path, runtime: &Runtime, helper: &Path) -> io::Result<()> {
    let program = program(dir);
    let contents = program.parent().and_then(Path::parent).unwrap_or(dir);
    let subprocesses = subprocess_program(&program);
    for (exe, name, identifier) in [(&program, HELPER, BUNDLE_ID), (&subprocesses, HELPER_APP, HELPER_APP_ID)] {
        let macos = exe.parent().unwrap_or(dir);
        fs::create_dir_all(macos)?;
        copy_helper(helper, exe)?;
        fs::write(macos.with_file_name("Info.plist"), info_plist(name, identifier))?;
    }
    copy_tree(&runtime.library_dir().join(FRAMEWORK), &contents.join("Frameworks").join(FRAMEWORK))
}

/// Copy the tree FROM to TO, which is not there: directories made, links
/// made again, files copied (cloned, on APFS).
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (kind, target) = (entry.file_type()?, to.join(entry.file_name()));
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(entry.path())?, target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Write DIR's manifest: each file under it with its size, each link with
/// a size of -1, a line each, relative to DIR.
fn write_manifest(dir: &Path) -> io::Result<()> {
    let mut lines = Vec::new();
    entries(dir, Path::new(""), &mut lines)?;
    let mut manifest = File::create_new(dir.join(MANIFEST))?;
    for (size, path) in lines {
        writeln!(manifest, "{size} {}", path.display())?;
    }
    manifest.sync_all()
}

/// The files and links under DIR/RELATIVE, with their sizes, into LINES.
fn entries(dir: &Path, relative: &Path, lines: &mut Vec<(i64, PathBuf)>) -> io::Result<()> {
    for entry in fs::read_dir(dir.join(relative))? {
        let entry = entry?;
        let (kind, path) = (entry.file_type()?, relative.join(entry.file_name()));
        if kind.is_dir() {
            entries(dir, &path, lines)?;
        } else if kind.is_symlink() {
            lines.push((-1, path));
        } else {
            lines.push((i64::try_from(entry.metadata()?.len()).unwrap_or(i64::MAX), path));
        }
    }
    Ok(())
}

/// Whether the stage DIR is whole: its manifest is there, and every file
/// it names is, at its size.
fn complete(dir: &Path) -> bool {
    let Ok(manifest) = File::open(dir.join(MANIFEST)) else { return false };
    io::BufReader::new(manifest).lines().all(|line| {
        line.ok().and_then(|line| {
            let (size, path) = line.split_once(' ')?;
            let meta = dir.join(path).symlink_metadata().ok()?;
            let size: i64 = size.parse().ok()?;
            Some(if size < 0 { meta.file_type().is_symlink() } else { meta.is_file() && i64::try_from(meta.len()).ok() == Some(size) })
        }) == Some(true)
    })
}

/// Remove the stages under ROOT other than KEEP that no helper uses, and
/// every partial directory; under the root's lock, so no staging is
/// filling one. Only names a stage takes are looked at.
fn prune(root: &Path, keep: &Path) {
    let Ok(entries) = fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy();
        if path == keep || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        if name.starts_with(PARTIAL) || (stage_name(&name) && unused(&path)) {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// Whether NAME is a stage's: a key, sixteen hex digits, with a number
/// after a dot or none.
fn stage_name(name: &str) -> bool {
    let (key, number) = name.split_once('.').unwrap_or((name, "0"));
    key.len() == 16 && key.bytes().all(|byte| byte.is_ascii_hexdigit()) && !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether no helper runs from the stage DIR and none was started from it
/// in [`IDLE`]: its lock was last touched (or the stage made) that long
/// ago, and is free.
fn unused(dir: &Path) -> bool {
    let lock = dir.join(LOCK);
    let touched = lock.metadata().or_else(|_| dir.metadata()).and_then(|meta| meta.modified());
    let idle = touched.is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= IDLE));
    // The lock taken here goes with the stage's removal.
    idle && lock_file(&lock).is_ok_and(|file| file.try_lock().is_ok())
}

/// The lock file at PATH, made if it is not there.
fn lock_file(path: &Path) -> io::Result<File> { OpenOptions::new().create(true).truncate(false).write(true).open(path) }

/// Hash into HASHER what tells RUNTIME's framework apart from another
/// build in its place: its library's and `Info.plist`'s identity (size,
/// times, inode) and the `Info.plist`'s text, which names its version. A
/// file missing counts as such: the helper says what it lacks when it
/// starts.
pub(super) fn identity(runtime: &Runtime, hasher: &mut impl Hasher) {
    let framework = runtime.library_dir().join(FRAMEWORK);
    for file in [framework.join("Chromium Embedded Framework"), framework.join("Resources/Info.plist")] {
        let meta = fs::metadata(&file).ok();
        meta.map(|meta| (meta.len(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec(), meta.dev(), meta.ino())).hash(hasher);
    }
    fs::read(framework.join("Resources/Info.plist")).ok().hash(hasher);
}

#[cfg(test)]
mod tests {
    use super::stage_name;

    #[test]
    fn only_a_stages_name_is_pruned() {
        assert!(stage_name("0123456789abcdef"));
        assert!(stage_name("0123456789abcdef.3"));
        assert!(!stage_name("0123456789abcdef."));
        assert!(!stage_name("0123456789abcdeg"));
        assert!(!stage_name(".lock"));
        assert!(!stage_name("profile"));
    }
}

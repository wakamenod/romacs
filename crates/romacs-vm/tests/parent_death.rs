//! A process that dies with its parent (`host::die_with_parent`, as a
//! compile process does) ends once that parent has exited, on Linux by the
//! kernel's death signal and on macOS by a thread watching the parent's
//! exit: no compile chain outlives the session that started it.
#[path = "support/own_test.rs"]
mod own_test;

use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const ROLE: &str = "ROMACS_PARENT_DEATH_ROLE";
const DIR: &str = "ROMACS_PARENT_DEATH_DIR";
const LIMIT: Duration = Duration::from_secs(10);

fn own(dir: &Path, role: &str) -> Command {
    let test = own_test::name(module_path!(), "a_child_ends_once_its_parent_has_exited");
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", &test, "--nocapture"]).env(ROLE, role).env(DIR, dir);
    command
}

/// Wait up to LIMIT for CHECK.
fn settles(mut check: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < LIMIT {
        if check() { return true; }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// Whether PID has ended: gone, or on Linux a zombie nothing has reaped
/// yet, as under a container's first process that reaps no orphan.
fn has_ended(pid: Pid) -> bool {
    if test_kill_process(pid).is_err() { return true; }
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{}/stat", pid.as_raw_nonzero())) {
        // The state follows the command's closing parenthesis.
        return stat.rsplit_once(')').is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'));
    }
    false
}

/// The child: die with the middle process, say so with its pid, and wait
/// for the SIGTERM that ends it.
fn child(dir: &Path) {
    romacs_vm::host::die_with_parent(std::os::unix::process::parent_id());
    std::fs::write(dir.join("child.tmp"), std::process::id().to_string()).unwrap();
    std::fs::rename(dir.join("child.tmp"), dir.join("child")).unwrap();
    std::thread::sleep(Duration::from_mins(1));
}

/// The middle: start the child, wait until it watches, and exit.
fn middle(dir: &Path) {
    let child = own(dir, "child").spawn().unwrap();
    assert!(settles(|| dir.join("child").exists()), "the child never said it watches");
    // The child is left running: it is the test's.
    std::mem::forget(child);
}

#[test]
fn a_child_ends_once_its_parent_has_exited() {
    let dir = std::env::var_os(DIR).map(PathBuf::from);
    match (std::env::var(ROLE).as_deref(), dir) {
        (Ok("child"), Some(dir)) => return child(&dir),
        (Ok("middle"), Some(dir)) => return middle(&dir),
        _ => {}
    }
    let dir = std::env::temp_dir().join(format!("romacs-parent-death-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let status = own(&dir, "middle").status().unwrap();
    assert!(status.success(), "the middle process: {status}");
    let pid: i32 = std::fs::read_to_string(dir.join("child")).unwrap().parse().unwrap();
    let pid = Pid::from_raw(pid).unwrap();
    let ended = settles(|| has_ended(pid));
    if !ended { let _ = kill_process(pid, Signal::KILL); }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(ended, "the child outlived its parent");
}

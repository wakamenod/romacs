//! A process that can have no compile world compiles no Lisp
//! (crates/romacs-vm/src/compiled_lisp/mod.rs `Configured::may_compile`): a
//! load with no artifact reads source and starts no compile process, where
//! each such process once booted from source and started another for each
//! file it loaded, until the chain held every file of the boot. A compiled-
//! Lisp store named through a symlink is one: the compile world's store
//! opens no symlink (src/world/store.rs `World::new`). The session says why
//! once. Where the process's heap is no world arena (macOS; Linux under an
//! address-space limit below 4 GiB), compiled Lisp is off from the start
//! (src/batch.rs `worlds_unavailable`).
use std::path::{Path, PathBuf};
use std::process::Command;

/// Three libraries, each requiring the next: every one a load, and each
/// one GNU would load compiled (an `.elc` beside it), so a load asks the
/// store.
const LIBRARIES: [(&str, &str); 3] = [
    ("t-noworld-a", "(require 't-noworld-b)\n(defun t-noworld-a () (+ 1 (t-noworld-b)))\n"),
    ("t-noworld-b", "(require 't-noworld-c)\n(defun t-noworld-b () (+ 2 (t-noworld-c)))\n"),
    ("t-noworld-c", "(defun t-noworld-c () 3)\n"),
];

/// What the session writes to the file `result` in its HOME: the first
/// library's value, its loads' compiled count, identity and store, and why
/// its loads read source.
const FORM: &str = "(progn (require 't-noworld-a)
  (let ((s (romacs-compiled-lisp-stats)))
    (with-temp-file (expand-file-name \"result\" (getenv \"HOME\"))
      (prin1 (list (t-noworld-a) (plist-get s :compiled) (plist-get s :identity) (and (plist-get s :store) t)
                   (delete-dups (mapcar #'cdr (plist-get s :misses))))
             (current-buffer)))))";

/// A fresh ROOT, by its true name, with the libraries in ROOT/lib and the
/// directory ROOT/real, which ROOT/link names.
fn fresh(name: &str) -> PathBuf {
    let root = std::env::temp_dir().canonicalize().unwrap().join(format!("romacs-compiled-no-world-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("lib")).unwrap();
    std::fs::create_dir_all(root.join("real")).unwrap();
    std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
    for (name, body) in LIBRARIES {
        let source = format!(";;; -*- lexical-binding: t -*-\n{body}(provide '{name})\n");
        std::fs::write(root.join("lib").join(format!("{name}.el")), source).unwrap();
        std::fs::write(root.join("lib").join(format!("{name}.elc")), "").unwrap();
    }
    root
}

/// A batch session in ROOT/home with compiled Lisp on over STORE, its
/// compiles traced, under an address-space limit of LIMIT KiB if any: what
/// it wrote, and its standard error.
fn session(root: &Path, store: &Path, limit: Option<u64>) -> (String, String) {
    let home = root.join("home");
    for dir in ["config", "cache", "tmp"] {
        std::fs::create_dir_all(home.join(dir)).unwrap();
    }
    let binary = env!("CARGO_BIN_EXE_romacs-vm-gui");
    let mut command = Command::new(binary);
    if let Some(kib) = limit {
        command = Command::new("/bin/sh");
        command.args(["-c", "ulimit -v \"$1\" && shift && exec \"$@\"", "sh", &kib.to_string(), binary]);
    }
    let output = command.args(["-Q", "--batch", "-L"]).arg(root.join("lib")).args(["--eval", FORM])
        .env_clear().env("PATH", "/usr/bin:/bin").env("HOME", &home).env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_CACHE_HOME", home.join("cache")).env("TMPDIR", home.join("tmp")).env("LANG", "C.UTF-8")
        .env("ROMACS_COMPILED_LISP", "on").env("ROMACS_COMPILED_LISP_STORE", store).env("ROMACS_COMPILED_LISP_TRACE", "1")
        .envs(["ROMACS_RUNTIME_ROOT", "ROMACS_LISP_DIR", "LD_LIBRARY_PATH"].iter()
              .filter_map(|name| Some((name, std::env::var_os(name)?))))
        .output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{stderr}");
    let written = std::fs::read_to_string(home.join("result")).unwrap_or_else(|e| panic!("no result ({e}): {stderr}"));
    (written.trim().to_owned(), stderr)
}

/// The compile logs under DIR: each compile process appends to one.
fn compile_logs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()).flat_map(|path| {
        if path.is_dir() { compile_logs(&path) } else if path.ends_with("compile.log") { vec![path] } else { vec![] }
    }).collect()
}

#[test]
fn a_store_through_a_symlink_starts_no_compile() {
    let root = fresh("symlink");
    let (written, stderr) = session(&root, &root.join("link/store"), None);
    let compiles: Vec<&str> = stderr.lines().filter(|line| line.starts_with("romacs-compiled-lisp: {\"compile\"")).collect();
    assert!(compiles.is_empty(), "the session started compile processes: {compiles:?}");
    assert_eq!(compile_logs(&root.join("real")), Vec::<PathBuf>::new(), "a compile process ran: {stderr}");
    let notices: Vec<&str> = stderr.lines().filter(|line| line.starts_with("romacs-compiled-lisp: {\"off\"")).collect();
    if cfg!(target_os = "linux") {
        // Compiled Lisp on, every load read source for want of an identity,
        // and the session said why once.
        assert_eq!(written, "(6 0 nil t (no-identity))", "{stderr}");
        assert_eq!(notices.len(), 1, "{stderr}");
        assert!(notices[0].contains("symlink"), "{}", notices[0]);
    } else {
        // No world arena: compiled Lisp is off from the start, as with
        // worlds off, and says nothing.
        assert_eq!(written, "(6 0 nil nil nil)", "{stderr}");
        assert_eq!(notices, Vec::<&str>::new());
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Without a world arena (the system allocator serves the heap) compiled
/// Lisp is off from the start, whatever the store, as no compile world can
/// key it: silently, as with worlds off, and no compile process starts.
/// macOS has no arena; Linux has none under an address-space limit below
/// 4 GiB, as a quarter of the limit must hold the arena's 1 GiB alignment
/// (crates/romacs-vm/src/world/arena.rs `reserve`).
#[test]
fn without_a_world_arena_compiled_lisp_is_off() {
    let root = fresh("no-arena");
    let limit = cfg!(target_os = "linux").then_some(3584 << 10);
    let (written, stderr) = session(&root, &root.join("real/store"), limit);
    assert_eq!(written, "(6 0 nil nil nil)", "{stderr}");
    assert_eq!(compile_logs(&root.join("real")), Vec::<PathBuf>::new(), "a compile process ran: {stderr}");
    assert!(!stderr.lines().any(|line| line.starts_with("romacs-compiled-lisp: ")), "{stderr}");
    let _ = std::fs::remove_dir_all(&root);
}

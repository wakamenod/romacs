//! `--compile-lisp FILE` says by its exit status whether FILE compiled
//! (romacs#406): 0 when its artifact is compiled, or source by the file's
//! own word (`no-byte-compile'); `COMPILE_FAILED_EXIT' (2) when its compile
//! failed (the file loads as source), with the failure on standard error,
//! for a fresh compile and for the artifact the store holds already alike.
// Linux's: world images are written from the world arena, which macOS does not have (src/world/arena.rs).
#![cfg(target_os = "linux")]
use std::path::Path;
use std::process::Command;

/// A `--compile-lisp FILE` run over STORE's compile world, as a session's
/// compile process runs (its HOME and TMPDIR the store's, its record asked
/// for), with the runtime tree TREE: its exit code, standard error, and
/// whether its record says the artifact was held.
fn compile(store: &Path, tree: &Path, file: &Path) -> (Option<i32>, String, Option<bool>) {
    let record = store.join("tmp/record.json");
    let _ = std::fs::remove_file(&record);
    let output = Command::new(env!("CARGO_BIN_EXE_romacs-vm-gui"))
        .arg("--world-store").arg(store.join("worlds")).arg("--compile-lisp").arg(file)
        .env_clear().env("PATH", "/usr/bin:/bin").env("HOME", store.join("home")).env("TMPDIR", store.join("tmp"))
        .env("LANG", "C.UTF-8").env("ROMACS_RUNTIME_ROOT", tree).env("ROMACS_COMPILED_LISP", "on")
        .env("ROMACS_COMPILED_LISP_STORE", store).env("ROMACS_COMPILE_RECORD", &record)
        .envs(std::env::var_os("LD_LIBRARY_PATH").map(|v| ("LD_LIBRARY_PATH", v)))
        .output().unwrap();
    let held = std::fs::read_to_string(&record).ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|record| record["held"].as_bool());
    (output.status.code(), String::from_utf8_lossy(&output.stderr).into_owned(), held)
}

#[test]
fn a_compile_that_fails_exits_two_fresh_or_held_and_others_exit_zero() {
    use std::os::unix::fs::DirBuilderExt;
    let root = std::env::temp_dir().join(format!("romacs-compile-exit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let store = root.join("store");
    for dir in ["home", "tmp", "worlds"] {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(store.join(dir)).unwrap();
    }
    std::fs::create_dir_all(root.join("lib")).unwrap();
    let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let lib = |name: &str, text: &str| {
        let file = root.join("lib").join(format!("{name}.el"));
        std::fs::write(&file, format!(";;; -*- lexical-binding: t -*-\n{text}\n")).unwrap();
        file
    };
    let good = lib("t-exit-good", "(defun t-exit-good () 1)\n(provide 't-exit-good)");
    let (code, said, held) = compile(&store, &tree, &good);
    assert_eq!((code, held), (Some(0), Some(false)), "a file that compiles: {said}");
    assert!(!said.contains("t-exit-good.el: "), "a good compile says nothing of it: {said}");
    // An unclosed form: the compile fails, the artifact says so, the record is written.
    let broken = lib("t-exit-broken", "(defun t-exit-broken () 1)\n(defun t-exit-unclosed ()");
    let (code, said, held) = compile(&store, &tree, &broken);
    assert_eq!((code, held), (Some(2), Some(false)), "a file that fails to compile: {said}");
    assert!(said.contains("t-exit-broken.el: ") && said.contains("end-of-file"), "the failure is said: {said}");
    // The store holds that artifact now: the second run compiles nothing,
    // and says the failure again.
    let (code, said, held) = compile(&store, &tree, &broken);
    assert_eq!((code, held), (Some(2), Some(true)), "a held failed artifact: {said}");
    assert!(said.contains("t-exit-broken.el: ") && said.contains("end-of-file"), "the held failure is said: {said}");
    let skipped = lib("t-exit-skipped", "(defun t-exit-skipped () 1)\n;; Local Variables:\n;; no-byte-compile: t\n;; End:");
    let (code, said, held) = compile(&store, &tree, &skipped);
    assert_eq!((code, held), (Some(0), Some(false)), "a file that asks to load as source: {said}");
    assert!(said.contains("t-exit-skipped.el: no-byte-compile"), "it loads as source by its own word: {said}");
    let dynamic = root.join("lib/t-exit-dynamic.el");
    std::fs::write(&dynamic, ";;; -*- lexical-binding: nil; -*-\n(defun read-dynamic (x) (symbol-value 'x))").unwrap();
    for cached in [false, true] {
        let (code, said, held) = compile(&store, &tree, &dynamic);
        assert_eq!((code, held), (Some(0), Some(cached)), "{said}");
        assert!(said.contains("t-exit-dynamic.el: lexical-binding: nil"), "{said}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

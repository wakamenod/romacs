//! A compile process keys what it compiles by the compile world it
//! restored (src/batch.rs `compile_lisp_digest`): asked for diagnostics, its
//! identity lookup says it took the restored manifest, and that manifest's
//! digest, the one published in the compile store it restored from. A
//! zygote makes the identity before it forks (lisp/vm/isolate-worker.el
//! `romacs--isolate-become-zygote`), so its children inherit it.
// Linux's: world images are written from the world arena, which macOS does not have (src/world/arena.rs).
#![cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::process::Command;

/// A `--compile-lisp FILE` run over STORE's compile world, as a session's
/// compile process runs (its HOME and TMPDIR the store's), with the runtime
/// tree TREE and diagnostics on: what it said on standard error.
fn compile(store: &Path, tree: &Path, file: &Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_romacs-vm-gui"))
        .arg("--world-store").arg(store.join("worlds")).arg("--compile-lisp").arg(file)
        .env_clear().env("PATH", "/usr/bin:/bin").env("HOME", store.join("home")).env("TMPDIR", store.join("tmp"))
        .env("LANG", "C.UTF-8").env("ROMACS_RUNTIME_ROOT", tree).env("ROMACS_COMPILED_LISP", "on")
        .env("ROMACS_COMPILED_LISP_STORE", store).env("ROMACS_DIAGNOSTICS", "1")
        .envs(std::env::var_os("LD_LIBRARY_PATH").map(|v| ("LD_LIBRARY_PATH", v)))
        .output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{said}");
    said
}

/// A fresh ROOT named for NAME, with a compiled-Lisp store ROOT/store as a
/// session makes it, and the checkout's tree by its true name: what the
/// store names its files relative to.
fn fresh(name: &str) -> (PathBuf, PathBuf, PathBuf) {
    use std::os::unix::fs::DirBuilderExt;
    let root = std::env::temp_dir().join(format!("romacs-compile-identity-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let store = root.join("store");
    for dir in ["home", "tmp", "worlds"] {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(store.join(dir)).unwrap();
    }
    std::fs::create_dir_all(root.join("lib")).unwrap();
    let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    (root, store, tree)
}

/// The library NAME in ROOT/lib, defining a function and providing NAME.
fn lib(root: &Path, name: &str) -> PathBuf {
    let file = root.join("lib").join(format!("{name}.el"));
    std::fs::write(&file, format!(";;; -*- lexical-binding: t -*-\n(defun {name} () 1)\n(provide '{name})\n")).unwrap();
    file
}

/// A romacs-vm-gui run of ARGS in the HOME ROOT/home over TREE, as a
/// session's isolate workers run (whatever compile identity they ask is
/// asked of this environment): (exit success, stdout, stderr).
fn run(root: &Path, tree: &Path, args: &[&str]) -> (bool, String, String) {
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_romacs-vm-gui"))
        .args(args).current_dir(&home)
        .env_clear().env("PATH", "/usr/bin:/bin").env("LANG", "C.UTF-8").env("HOME", &home).env("TMPDIR", &home)
        .env("ROMACS_RUNTIME_ROOT", tree).env("ROMACS_DIAGNOSTICS", "1")
        .envs(["XDG_CACHE_HOME", "XDG_STATE_HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_RUNTIME_DIR"]
              .map(|var| (var, home.join(var.to_lowercase()))))
        .envs(std::env::var_os("LD_LIBRARY_PATH").map(|v| ("LD_LIBRARY_PATH", v)))
        .stdin(std::process::Stdio::null())
        .output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (output.status.success(), text(&output.stdout), text(&output.stderr))
}

#[test]
fn a_compile_process_says_it_keys_by_the_world_it_restored() {
    let (root, store, tree) = fresh("restored");
    let lib = |name: &str| lib(&root, name);
    // The first compile builds the compile world and restores it; the second
    // finds it made, as a compile of a tree's or a session's does.
    compile(&store, &tree, &lib("t-ident-a"));
    let said = compile(&store, &tree, &lib("t-ident-b"));
    let event = said.lines().filter_map(|line| line.strip_prefix("romacs-world: "))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| event.get("compile_identity").is_some())
        .unwrap_or_else(|| panic!("the compile process said nothing of its identity: {said}"));
    assert_eq!(event["compile_identity"], "restored", "{said}");
    let manifests: Vec<_> = std::fs::read_dir(store.join("worlds")).unwrap().filter_map(Result::ok).map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json") && p.file_stem().is_some_and(|s| s.len() == 64))
        .collect();
    assert_eq!(manifests.len(), 1, "one compile world: {manifests:?}");
    let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&manifests[0]).unwrap()).unwrap();
    assert_eq!(event["lisp"], serde_json::json!(romacs_vm::world::store::lisp_digest(&manifest, &[tree])), "{event}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A child of a zygote whose preparation loaded nothing compiled holds the
/// compile identity before its first compiled load: the zygote made it
/// before it forked, where each child once made it again (+104M
/// instructions a child). The spawner restored a GUI world, so its workers
/// adopt it and load compiled Lisp from the store it names.
#[test]
fn a_zygotes_child_inherits_the_compile_identity() {
    let (root, store, tree) = fresh("zygote");
    // The compile world, which keys the store's artifacts.
    compile(&store, &tree, &lib(&root, "t-ident-z"));
    let worlds = root.join("gui-worlds");
    let worlds = worlds.to_str().unwrap();
    let (ok, _, stderr) = run(&root, &tree, &["--loadup", "--world-store", worlds, "--world-build"]);
    assert!(ok, "{stderr}");
    let key = stderr.lines().filter_map(|line| line.strip_prefix("romacs-world: "))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| event["mode"] == "prepared" && event["recipe"][0] == "consumer romacs-vm-gui")
        .and_then(|event| event["key"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("no prepared GUI world:\n{stderr}"));
    // The job's first form: the identity known, and no load having asked it.
    let script = format!("(progn (setq isolate-boot 'world isolate-world (cons {worlds:?} {key:?})
                                      isolate-compiled-store {store:?} isolate-zygotes t isolate-pool-size 1)
                            (prin1 (isolate-await
                                    (isolate-spawn '(lambda ()
                                                      (let ((s (romacs-compiled-lisp-stats)))
                                                        (list (stringp (plist-get s :identity)) (and (plist-get s :store) t)
                                                              (plist-get s :taken) (plist-get s :compiled)
                                                              (plist-get s :source-on-miss) (plist-get s :source-off)))))
                                    120))
                            (isolate-kill-all))", store = store.display().to_string());
    let (ok, stdout, stderr) = run(&root, &tree, &["-Q", "--batch", "--eval", &script]);
    assert!(ok, "{stderr}");
    assert_eq!(stdout.trim(), "(t t 0 0 0 0)", "the child's identity, store and loads:\n{stderr}");
    let _ = std::fs::remove_dir_all(&root);
}

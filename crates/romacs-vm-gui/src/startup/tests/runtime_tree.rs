//! Runtime selection, load-path precedence and bootstrap diagnostics.
use super::*;
use super::super::runtime::{is_gnu_lisp, lisp_dir_from};
use super::super::definitions::{define_gnu_editing, gnu_source};

#[test]
fn installed_runtime_root_selects_its_gnu_lisp() {
    // An installed runtime tree (the Nix wrapper's ROMACS_RUNTIME_ROOT, or a
    // release tarball's share/romacs) supplies lisp/.
    let root = || std::path::PathBuf::from("/opt/romacs/share/romacs");
    let own = std::path::PathBuf::from("/opt/romacs/share/romacs/lisp");
    assert_eq!(lisp_dir_from(None, root, |_| true), (own.clone(), None));
    // The more specific override still wins.
    assert_eq!(lisp_dir_from(Some("/elsewhere/lisp".into()), root, |_| true), ("/elsewhere/lisp".into(), None));
    // One that does not (a tree an older layout had, gone) gives way to
    // the runtime's own, and is named.
    assert_eq!(lisp_dir_from(Some("/opt/romacs/share/romacs/no-such-lisp".into()), root, |_| false),
               (own, Some("/opt/romacs/share/romacs/no-such-lisp".into())));
}

#[test]
fn runtime_load_path_finds_dependencies_without_exporting_vm_helpers() {
    let dir = lisp_dir().canonicalize().unwrap();
    let path = runtime_load_path(&dir).unwrap();
    let mut vm = Vm::new();
    vm.set_load_path(&path).unwrap();
    // goto-chg: bundled package of its own.
    let directory = dir.join("packages/goto-chg");
    assert!(path.contains(&directory), "BUNDLED_DEPENDENCY_NOT_LOADABLE: goto-chg");
    assert_eq!(printed(&mut vm, "(locate-file-internal \"goto-chg\" load-path '(\".el\"))"),
        lisp_string(&directory.join("goto-chg.el").to_string_lossy()));
    // markdown-mode is Romacs's compatibility library (ledger/divergences/MD1.md).
    assert_eq!(printed(&mut vm, "(locate-file-internal \"markdown-mode\" load-path '(\".el\"))"),
        lisp_string(&dir.join("textmodes/markdown-mode.el").to_string_lossy()));
    assert!(!path.contains(&dir.join("vm")), "VM helpers are compile-time inputs, not public libraries");
}

#[test]
fn runtime_root_resolves_gnu_lisp_before_bundled_lisp() {
    let root = romacs_vm::host::runtime_root().canonicalize().unwrap();
    let dir = lisp_dir_from(None, || root.clone(), is_gnu_lisp).0.canonicalize().unwrap();
    let mut vm = Vm::new();
    vm.set_load_path(&runtime_load_path(&dir).unwrap()).unwrap();
    let locate = |vm: &mut Vm, name: &str| printed(vm, &format!("(locate-file-internal {} load-path '(\".elc\" \".el\"))", lisp_string(name)));
    let gnu = root.join("lisp/obsolete/package-x.el");
    assert!(gnu.is_file());
    assert_eq!(locate(&mut vm, "package-x"), lisp_string(&gnu.to_string_lossy()));
    for (name, file) in [("gnosis", "gnosis/gnosis.el"), ("goto-chg", "goto-chg/goto-chg.el"),
                         ("keymap-popup", "keymap-popup/keymap-popup.el")] {
        assert_eq!(locate(&mut vm, name), lisp_string(&root.join("lisp/packages").join(file).to_string_lossy()), "{name}");
    }
    assert_eq!(locate(&mut vm, "romacs-mcp-companion"), lisp_string(&root.join("lisp/agents/romacs-mcp-companion.el").to_string_lossy()));
    assert_eq!(locate(&mut vm, "romacs-agent-service-peer"),
               lisp_string(&root.join("lisp/agents/service/romacs-agent-service-peer.el").to_string_lossy()));
    assert_eq!(locate(&mut vm, "romacs-win"), "nil");
}

#[test]
fn runtime_load_path_finds_bundled_lisp_beside_gnu_lisp() {
    let dir = lisp_dir().canonicalize().unwrap();
    let path = runtime_load_path(&dir).unwrap();
    let bundled = bundled_load_path(&dir).unwrap();
    let first = path.iter().position(|p| bundled.contains(p)).expect("Romacs's directories on load-path");
    assert_eq!(path[first..], bundled[..], "Romacs's directories follow GNU's, in order: {path:?}");
    assert!(path[..first].iter().all(|p| p == &dir || p.parent() == Some(dir.as_path())), "{path:?}");
    let packages = bundled.iter().position(|p| p.parent() == Some(dir.join("packages").as_path())).expect("packages");
    let layout = crate::lisp_layout::layout(&dir).unwrap();
    let subsystems: Vec<_> = layout.directories.iter().map(|name| dir.join(name)).collect();
    assert_eq!(bundled[..packages], subsystems, "all subsystems before packages");
    assert!(dir.join("agents/romacs-mcp-companion.el").is_file());
    for (directory, file) in [("agents", "romacs-agent.el"), ("packages/gnosis", "gnosis.el"), ("packages/goto-chg", "goto-chg.el")] {
        let entry = dir.join(directory);
        assert!(path.contains(&entry) && entry.join(file).is_file(), "{} not loadable from {path:?}", entry.join(file).display());
    }
    let root = std::env::temp_dir().join(format!("romacs-loadpath-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("lisp/emacs-lisp")).unwrap();
    std::os::unix::fs::symlink(dir.join("bundled.json"), root.join("lisp/bundled.json")).unwrap();
    assert_eq!(runtime_load_path(&root.join("lisp")).unwrap(), vec![root.join("lisp"), root.join("lisp/emacs-lisp")]);
    for directory in ["lisp/agents/service", "lisp/ui", "lisp/packages/websocket", "lisp/vm"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    let installed = runtime_load_path(&root.join("lisp")).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(installed, vec![root.join("lisp"), root.join("lisp/emacs-lisp"),
        root.join("lisp/agents"), root.join("lisp/agents/service"),
        root.join("lisp/ui"), root.join("lisp/packages/websocket")]);
}

#[test]
fn synthetic_name_collision_keeps_gnu_first_before_and_after_loadup() {
    let root = std::env::temp_dir().join(format!("romacs-loadpath-collision-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    // `load-path` holds the lisp directory's canonical name, which a
    // symlinked temporary directory changes (macOS's /tmp).
    let root = root.canonicalize().unwrap();
    let gnu = root.join("lisp");
    let owned = root.join("lisp/packages/example");
    std::fs::create_dir_all(&gnu).unwrap();
    std::fs::create_dir_all(&owned).unwrap();
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lisp");
    std::os::unix::fs::symlink(source.join("bundled.json"), gnu.join("bundled.json")).unwrap();
    std::fs::write(gnu.join("loadup.el"), "").unwrap();
    std::fs::write(gnu.join("collision.el"), "(provide 'collision)").unwrap();
    std::fs::write(owned.join("collision.el"), "(error \"wrong owner\")").unwrap();
    let in_vm = gnu.clone();
    on_evaluator(move || {
        let mut vm = Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        vm.set_load_path(&runtime_load_path(&in_vm).unwrap()).unwrap();
        let query = "(locate-file-internal \"collision\" load-path '(\".el\"))";
        let expected = lisp_string(&in_vm.join("collision.el").to_string_lossy());
        assert_eq!(printed(&mut vm, query), expected, "GNU_WINS_NAME_COLLISION");
        initialize_loadup_from(&mut vm, Launch::GnuOnly, None, &in_vm).unwrap();
        assert_eq!(printed(&mut vm, query), expected, "GNU_WINS_NAME_COLLISION_AFTER_LOADUP");
    });
    std::fs::remove_dir_all(root).unwrap();
}

/// A lisp directory given through a symlink (or as `.`) still finds
/// the bundled Lisp beside GNU's real lisp/, as master's load path did.
#[test]
fn loadup_finds_bundled_lisp_through_a_symlinked_lisp_dir() {
    let real = lisp_dir().canonicalize().unwrap();
    let root = std::env::temp_dir().join(format!("romacs-loadup-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(&real, root.join("lisp")).unwrap();
    let link = root.join("lisp");
    let gnosis = real.join("packages/gnosis");
    let found = on_evaluator(move || {
        let mut vm = Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        initialize_loadup_from(&mut vm, Launch::GnuOnly, None, &link).unwrap();
        let v = vm.eval_source(&format!("(and (member {} load-path) t)", lisp_string(&gnosis.to_string_lossy()))).unwrap();
        v.display().unwrap()
    });
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(found, "t", "bundled Lisp beside the symlink target is not on load-path");
}

/// `--loadup` installs the bundled packages as GNU installs a package:
/// after loadup their commands are interactive autoloads whose library
/// is the bundled file, and nothing has loaded it. `--gnu-lisp`, like
/// `emacs -Q`, activates none. (`tests/bundled_autoloads.rs` in romacs-vm
/// shows a call loading each package.)
#[test]
fn loadup_autoloads_bundled_package_commands_without_loading_them() {
    let dir = lisp_dir().canonicalize().unwrap();
    let owned = runtime_of(&dir).unwrap().to_path_buf();
    let (gnu_only, loadup) = on_evaluator(move || {
        let query = |vm: &mut Vm, form: &str| vm.eval_source(form).and_then(romacs_vm::Local::display).unwrap_or_else(|e| format!("ERR {e}"));
        let (mut vm, loadup) = crate::test_world::chain(crate::test_world::Boot::GNU_ONLY);
        resume_loadup(&mut vm, Launch::GnuOnly, loadup).unwrap();
        let gnu_only = query(&mut vm, "(list (fboundp 'gnosis-dashboard) (featurep 'romacs-bundled-autoloads))");
        let (mut vm, loadup) = crate::test_world::chain(crate::test_world::Boot::LOADUP);
        private_home(&mut vm, "autoloads");
        let started = resume_loadup(&mut vm, Launch::Loadup, loadup).unwrap();
        finish_loadup(&mut vm, &started).unwrap();
        let loadup = [("gnosis-dashboard", "gnosis-dashboard", "gnosis/gnosis-dashboard.el"),
                      ("goto-last-change", "goto-chg", "goto-chg/goto-chg.el")].map(|(name, library, file)| {
            let file = lisp_string(&owned.join("lisp/packages").join(file).to_string_lossy());
            query(&mut vm, &format!("(list (nth 1 (symbol-function '{name})) (commandp '{name}) (featurep '{library})
                                               (equal (locate-file-internal \"{library}\" load-path '(\".el\")) {file})
                                               (and (assoc {file} load-history) t))"))
        });
        (gnu_only, loadup)
    });
    assert_eq!(gnu_only, "(nil nil)", "--gnu-lisp activates no bundled package");
    assert_eq!(loadup, [r#"("gnosis-dashboard" t nil t nil)"#, r#"("goto-chg" t nil t nil)"#],
        "interactive autoloads of the bundled files, not yet loaded");
}

/// `--loadup` loads Romacs's own Lisp from its runtime tree as `load'
/// does, none of it signalling: each file has its `load-history' entry,
/// so a world keys what it read and `find-function' reaches its
/// definitions. The chain left no
/// GNU editing function to fill in, and the kill ring's are the tree's
/// simple.el's, not the VM's native `kill-new'.
#[test]
fn loadup_loads_romacs_lisp_from_its_tree() {
    let dir = lisp_root(&lisp_dir()).unwrap();
    let (failed, unloaded, kill_ring) = on_evaluator(move || {
        let (mut vm, loadup) = crate::test_world::chain(crate::test_world::Boot::LOADUP);
        private_home(&mut vm, "tree-lisp");
        resume_loadup(&mut vm, Launch::Loadup, loadup).unwrap();
        let failed = printed(&mut vm, &format!("(and (boundp '{LISP_ERRORS}) {LISP_ERRORS})"));
        let unloaded = launch_lisp().filter(|path| {
            let file = lisp_string(&dir.join(path).to_string_lossy());
            printed(&mut vm, &format!("(and (assoc {file} load-history) t)")) != "t"
        }).collect::<Vec<_>>();
        // Nothing of GNU's editing is missing after the chain: no GNU file
        // is read, so a tree with none of them serves.
        define_gnu_editing(&mut vm, std::path::Path::new("/nonexistent-romacs-tree")).unwrap();
        let simple = lisp_string(&dir.join("simple.el").to_string_lossy());
        let kill_ring = printed(&mut vm, &format!("(mapcar (lambda (f) (and (not (subrp (symbol-function f)))
                                                                               (equal (symbol-file f) {simple})))
                                                               '(kill-new current-kill))"));
        (failed, unloaded, kill_ring)
    });
    assert_eq!(failed, "nil", "the tree's Romacs Lisp signalled");
    assert!(unloaded.is_empty(), "not loaded from the runtime tree: {unloaded:?}");
    assert_eq!(kill_ring, "(t t)", "kill-new and current-kill are not the tree's simple.el's");
}

/// An edited file of Romacs's Lisp in the runtime tree is what a
/// `--loadup` launch runs: none runs a copy compiled into the executable.
#[test]
fn loadup_runs_the_romacs_lisp_its_tree_holds_now() {
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lisp");
    let edited = |path: &str| format!("{}\n(defvar romacs-test-edited-in-tree {path:?})\n",
                                      std::fs::read_to_string(source.join(path)).unwrap());
    let paths = ["session/romacs-startup.el", "ui/romacs-key-hint.el", "romacs-editing.el"];
    let files: Vec<(&str, String)> = paths.iter().map(|path| (*path, edited(path))).collect();
    for (path, text) in files {
        let dir = scratch_runtime("tree-edit", "", &[(path, &text)]);
        let ran = on_evaluator(move || {
            let mut vm = Vm::new();
            vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
            initialize_loadup_from(&mut vm, Launch::Loadup, None, &dir).unwrap();
            printed(&mut vm, "(and (boundp 'romacs-test-edited-in-tree) romacs-test-edited-in-tree)")
        });
        assert_eq!(ran, format!("{path:?}"), "the launch ran another {path} than its tree's");
    }
}

/// GNU's source is read as the file holds it now, though an edit kept
/// its length and its modification time; the same text is not scanned
/// again.
#[test]
fn gnu_source_reads_a_file_as_it_is_now() {
    let dir = scratch_lisp("gnu-source", &[("x.el", "(defun a () 1)\n")]);
    let (first, _) = gnu_source(&dir, "x.el").unwrap();
    let modified = std::fs::metadata(dir.join("x.el")).unwrap().modified().unwrap();
    std::fs::write(dir.join("x.el"), "(defun b () 2)\n").unwrap();
    std::fs::File::options().write(true).open(dir.join("x.el")).unwrap().set_modified(modified).unwrap();
    let (second, scanned) = gnu_source(&dir, "x.el").unwrap();
    let (_, again) = gnu_source(&dir, "x.el").unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!((first.as_str(), second.as_str()), ("(defun a () 1)\n", "(defun b () 2)\n"));
    assert!(std::rc::Rc::ptr_eq(&scanned, &again), "the same text keeps its scan");
}

/// `ROMACS_LISP_DIR` may name GNU's Lisp apart from the runtime tree's
/// lisp/: a --loadup launch then takes Romacs's files, its layout and
/// its bootstrap from that lisp/, never from GNU's directory, whose own
/// bundled.json (here not even JSON) it does not read.
#[test]
fn loadup_takes_romacs_lisp_from_the_runtime_tree_beside_gnu_lisp() {
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lisp");
    let edited = std::fs::read_to_string(source.join("romacs-editing.el")).unwrap() + "\n(defvar romacs-test-runtime-tree t)\n";
    let lisp = scratch_runtime("gnu-apart", "", &[("romacs-editing.el", &edited)]);
    let root = lisp.parent().unwrap().to_path_buf();
    let gnu = root.join("gnu");
    std::fs::create_dir_all(&gnu).unwrap();
    for (file, _) in GNU_EDITING { std::os::unix::fs::symlink(source.join(file), gnu.join(file)).unwrap(); }
    std::fs::write(gnu.join("bundled.json"), "not json").unwrap();
    let ran = on_evaluator(move || {
        let mut vm = Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        initialize_loadup_from(&mut vm, Launch::Loadup, None, &gnu).unwrap();
        printed(&mut vm, &format!("(list (boundp 'romacs-test-runtime-tree) (and (boundp '{LISP_ERRORS}) {LISP_ERRORS}))"))
    });
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(ran, "(t nil)");
}

/// A workspace set up from a Lisp tree runs that tree's own files,
/// whatever its directory is named (`--batch DIR`): a lisp/ beside it is
/// no part of it.
#[test]
fn a_workspace_runs_the_lisp_of_the_tree_it_was_given() {
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lisp");
    let root = std::env::temp_dir().join(format!("romacs-startup-given-tree-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (name, mark) in [("sources", "given"), ("lisp", "beside")] {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for entry in std::fs::read_dir(&source).unwrap() {
            let entry = entry.unwrap();
            std::os::unix::fs::symlink(entry.path(), dir.join(entry.file_name())).unwrap();
        }
        let dired = std::fs::read_to_string(source.join("romacs-dired.el")).unwrap() + &format!("\n(defvar romacs-test-tree {mark:?})\n");
        std::fs::remove_file(dir.join("romacs-dired.el")).unwrap();
        std::fs::write(dir.join("romacs-dired.el"), dired).unwrap();
    }
    std::os::unix::fs::symlink(source.join("../etc"), root.join("etc")).unwrap();
    let dir = root.join("sources");
    let ran = on_evaluator(move || {
        let mut vm = Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        initialize_files_from_sources(&mut vm, &[], &dir).unwrap();
        printed(&mut vm, &format!("(list romacs-test-tree (and (boundp '{LISP_ERRORS}) {LISP_ERRORS}))"))
    });
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(ran, "(\"given\" nil)");
}

/// A chain that stopped before `simple.el`: the launch takes the GNU
/// editing functions romacs-editing.el calls from the GNU files of its
/// tree, here a simple.el of the tree's own, so C-SPC sets the mark and
/// `mark-whole-buffer` selects the buffer.
#[test]
fn loadup_after_a_short_chain_takes_gnu_editing_from_its_tree() {
    let simple = "(defun mark (&optional _force) 'from-the-tree)
(defun set-mark (position) (set-marker (mark-marker) position))
(defun push-mark (&optional location _nomsg _activate) (set-marker (mark-marker) (or location (point))) nil)
(defun pop-mark () nil)
(defun push-mark-command (_arg &optional _nomsg) nil)
(defun pop-to-mark-command () nil)
(defun set-mark-command (_arg) (interactive \"P\") (push-mark))
(defun beginning-of-buffer (&optional _arg) (interactive) (goto-char (point-min)))
(defun kill-new (string &optional _replace) string)
(defun current-kill (_n &optional _do-not-move) nil)
(defun backward-word (&optional _arg) (interactive) nil)
(defun kill-word (_arg) (interactive \"p\") nil)
(defun backward-kill-word (_arg) (interactive \"p\") nil)
";
    let dir = scratch_runtime("short-chain", "", &[("simple.el", simple)]);
    let marked = on_evaluator(move || {
        let mut vm = Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        initialize_loadup_from(&mut vm, Launch::Loadup, None, &dir).unwrap();
        printed(&mut vm, "(progn (set-buffer (get-buffer-create \"marked\")) (insert \"abc\") (goto-char 2)
                                (mark-whole-buffer)
                                (list (key-binding [0]) (point) (marker-position (mark-marker))
                                      (subrp (symbol-function 'kill-new)) (mark)))")
    });
    assert_eq!(marked, "(set-mark-command 1 4 nil from-the-tree)");
}

/// A noted error's file and line, from the loader's message; a message
/// naming no line has neither.
#[test]
fn a_noted_lisp_error_names_its_file_and_line() {
    assert_eq!(lisp_error_fields("/t/lisp/ui/x.el: line 12 form 3: (error \"boom\")"),
               serde_json::json!({"file": "/t/lisp/ui/x.el", "line": 12, "error": "/t/lisp/ui/x.el: line 12 form 3: (error \"boom\")"}));
    assert_eq!(lisp_error_fields("file missing: /t/lisp/x.el: No such file or directory"),
               serde_json::json!({"error": "file missing: /t/lisp/x.el: No such file or directory"}));
    let named = "/tmp/build: line 7/tree/x.el: line 12 form 3: (error \"boom\")";
    assert_eq!(lisp_error_fields(named), serde_json::json!({"file": "/tmp/build: line 7/tree/x.el", "line": 12, "error": named}));
}

/// Files of Romacs's Lisp that signal end no launch: the launch goes on
/// with what each defined before its error, notes each error with its
/// file and line, and reports each once, in launch order, before the
/// session's last steps: in *Messages*, and in a warning and the usage
/// log where those are defined, a way of showing one that signals
/// keeping none of the others from being shown.
#[test]
fn a_romacs_file_that_signals_is_reported_not_fatal() {
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lisp");
    let broken = |path: &str| format!("(error \"broken on purpose\")\n{}", std::fs::read_to_string(source.join(path)).unwrap());
    let files = [("completion/romacs-buffer-switch.el", broken("completion/romacs-buffer-switch.el")),
                 ("vm/process.el", broken("vm/process.el"))];
    let files: Vec<(&str, &str)> = files.iter().map(|(path, text)| (*path, text.as_str())).collect();
    // Shown with nothing but `message': no usage log, no warnings.
    let bare = scratch_runtime("broken-bare", "", &files);
    // Shown where a warning signals and the usage log records.
    let warned = scratch_runtime("broken-warned", "", &files);
    let report = |dir: std::path::PathBuf, setup: &'static str| on_evaluator(move || {
        let mut vm = Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        let started = initialize_loadup_from(&mut vm, Launch::Loadup, None, &dir).unwrap();
        let noted = printed(&mut vm, &format!("(length {LISP_ERRORS})"));
        vm.eval_source(setup).unwrap();
        report_lisp_errors(&mut vm).unwrap();
        finish_loadup(&mut vm, &started).unwrap();
        let messages = "(save-current-buffer (set-buffer \"*Messages*\") (buffer-string))";
        let reported = printed(&mut vm, messages);
        report_lisp_errors(&mut vm).unwrap();
        (noted, reported, printed(&mut vm, messages), printed(&mut vm, "(and (boundp 'romacs-test-shown) romacs-test-shown)"))
    });
    let (noted, reported, again, _) = report(bare, "(fmakunbound 'romacs-usage-log-note)");
    assert_eq!(noted, "2");
    let at = |file: &str| reported.find(&format!("{file}: line 1 "));
    assert!(at("completion/romacs-buffer-switch.el").is_some() && at("vm/process.el").is_some(), "{reported}");
    assert!(at("completion/romacs-buffer-switch.el") < at("vm/process.el"), "in launch order: {reported}");
    assert_eq!(reported, again, "an error is reported once");
    let (_, reported, _, shown) = report(warned, "(progn
            (defvar romacs-test-shown nil)
            (defun display-warning (&rest _) (error \"a warning that signals\"))
            (defun romacs-usage-log-note (kind &rest plist) (setq romacs-test-shown (cons (list kind (plist-get plist :error)) romacs-test-shown))))");
    assert!(reported.contains("romacs-buffer-switch.el: line 1 ") && reported.contains("process.el: line 1 "), "{reported}");
    assert_eq!(shown.matches("\"lisp-error\"").count(), 2, "{shown}");
}

/// `--gnu-lisp`/`--loadup`: GNU's directories come before every bundled
/// one, so a bundled file is never found in place of a GNU file of the
/// same name on GNU's own `load-path`. The synthetic collision test
/// covers name precedence without retaining an obsolete bundled copy.
#[test]
fn loadup_load_path_finds_every_gnu_file_before_bundled_lisp() {
    let dir = lisp_dir().canonicalize().unwrap();
    let bundled = bundled_load_path(&dir).unwrap();
    let in_vm = dir.clone();
    let romacs = bundled.clone();
    let (obsolete, path, collisions) = on_evaluator(move || {
        let (mut vm, loadup) = crate::test_world::chain(crate::test_world::Boot::GNU_ONLY);
        resume_loadup(&mut vm, Launch::GnuOnly, loadup).unwrap();
        let found = vm.eval_source("(locate-file-internal \"package-x\" load-path '(\".elc\" \".el\"))")
            .and_then(romacs_vm::Local::display);
        assert_eq!(found,
            Ok(lisp_string(&in_vm.join("obsolete/package-x.el").to_string_lossy())),
            "locate-file-internal: load-path must resolve GNU before bundled Lisp after loadup");
        let n: usize = printed(&mut vm, "(length load-path)").parse().unwrap();
        let path: Vec<std::path::PathBuf> = (0..n).map(|i| {
            let v = vm.eval_source(&format!("(nth {i} load-path)")).unwrap();
            std::path::PathBuf::from(serde_json::from_str::<String>(&v.display().unwrap()).unwrap())
        }).collect();
        // Every bundled .el whose name a GNU load-path directory also has.
        let gnu: Vec<_> = path.iter().filter(|p| !romacs.contains(p)).cloned().collect();
        let mut collisions = vec![];
        for entry in path.iter().filter(|p| romacs.contains(p)) {
            let mut names: Vec<_> = std::fs::read_dir(entry).unwrap().map(|e| e.unwrap().path())
                .filter(|p| p.extension().is_some_and(|x| x == "el")).collect();
            names.sort();
            for file in names {
                let stem = file.file_stem().unwrap().to_string_lossy().into_owned();
                if let Some(owner) = gnu.iter().map(|g| g.join(format!("{stem}.el"))).find(|f| f.is_file()) {
                    let found = printed(&mut vm, &format!("(locate-file-internal {} load-path '(\".elc\" \".el\"))", lisp_string(&stem)));
                    collisions.push((stem, lisp_string(&owner.to_string_lossy()), found));
                }
            }
        }
        (printed(&mut vm, "(locate-file-internal \"package-x\" load-path '(\".elc\" \".el\"))"), path, collisions)
    });
    assert_eq!(obsolete, lisp_string(&dir.join("obsolete/package-x.el").to_string_lossy()), "package-x is not GNU's file: {path:?}");

    let wrong: Vec<_> = collisions.iter().filter(|(_, gnu, found)| gnu != found).collect();
    assert!(wrong.is_empty(), "bundled files found in place of GNU's: {wrong:?}");
    let first = path.iter().position(|p| bundled.contains(p)).expect("Romacs's directories on load-path");
    assert!(path[..first].iter().all(|p| !bundled.contains(p))
        && path[first..].iter().all(|p| bundled.contains(p)), "{path:?}");
}

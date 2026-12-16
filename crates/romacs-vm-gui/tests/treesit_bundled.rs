//! The grammars the executable ships (crates/romacs-grammars, ledger/divergences
//! VM2-TREESIT-BUNDLED): each matches its pinned commit in
//! `treesit-language-source-alist', and the loader finds it after the
//! user's grammar directories and before the system's, never for a
//! language `treesit-load-name-override-list' names.
#[path = "support/installed.rs"]
mod installed;
use romacs_vm_gui::grammars;
use romacs_vm::Vm;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A VM on Romacs's loadup chain (tests/advised_commands.rs's), with the
/// bundled grammars and a `user-emacs-directory' of its own.
fn bootstrapped(user: &Path) -> Vm {
    grammars::register();
    let root = root();
    let mut vm = Vm::new();
    vm.eval_source("(setq noninteractive t)").unwrap();
    vm.set_frame_geometry(80, 25, 1, 1).unwrap();
    let lisp = root.join("lisp");
    let mut names: Vec<String> = std::fs::read_dir(&lisp).unwrap()
        .filter_map(|entry| entry.ok().filter(|e| e.path().is_dir()).and_then(|e| e.file_name().into_string().ok()))
        .filter(|name| !["term", "RCS", "CVS", "Old", "vm", "packages"].contains(&name.as_str()) && !name.starts_with('='))
        .collect();
    names.sort();
    let mut paths = vec![lisp.clone()];
    paths.extend(names.iter().rev().filter(|n| *n != "obsolete").map(|n| lisp.join(n)));
    vm.set_load_path(&paths).unwrap();
    vm.install_lisp_prelude().unwrap();
    vm.load_file(&root.join("lisp/session/romacs-loadup-bootstrap.el")).unwrap();
    vm.eval_source(&format!("(setq user-emacs-directory {:?} treesit-extra-load-path nil)", format!("{}/", user.display()))).unwrap();
    vm
}

fn printed(vm: &mut Vm, source: &str) -> String {
    vm.eval_source(source).and_then(|v| v.display()).unwrap_or_else(|e| format!("VM-ERROR {e}"))
}

fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new().stack_size(64 << 20).spawn(f).unwrap().join().unwrap()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("romacs-treesit-bundled-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// GNU's override list substitutes the library and symbol for a language,
/// so an override never falls back to the bundled grammar; the bundled
/// grammar shadows the system's (python, which distributions ship);
/// every bundled grammar loads, parses, and reports the executable as its
/// location. In this order: a loaded grammar is cached for the process, as
/// GNU keeps its libraries open.
#[test]
fn bundled_grammars_load_unless_overridden_and_before_the_systems() {
    let user = scratch("load");
    let report = on_big_stack(move || {
        let mut vm = bootstrapped(&user);
        let exe = std::env::current_exe().unwrap().display().to_string();
        vec![
            printed(&mut vm, &format!("(equal (treesit-grammar-location 'python) {exe:?})")),
            printed(&mut vm, "(mapcar (lambda (g) (plist-get g :name)) (romacs-treesit-bundled-grammars))"),
            printed(&mut vm, &format!("(delq nil (mapcar (lambda (g)
                (let ((name (plist-get g :name)))
                  (unless (and (treesit-language-available-p name) (equal (treesit-grammar-location name) {exe:?})
                               (memq (plist-get g :abi) '(14 15))
                               (with-temp-buffer (insert \"x\") (treesit-node-p (treesit-parser-root-node (treesit-parser-create name)))))
                    name)))
                (romacs-treesit-bundled-grammars)))")),
            printed(&mut vm, "(with-temp-buffer (insert \"fn f() {}\")
                (string= (treesit-node-type (treesit-node-child (treesit-parser-root-node (treesit-parser-create 'rust)) 0))
                         \"function_item\"))"),
            printed(&mut vm, "(with-temp-buffer (insert \"class Sample {}\")
                (let ((root (treesit-parser-root-node (treesit-parser-create 'java))))
                  (list (treesit-node-type root) (treesit-node-type (treesit-node-child root 0 t)))))"),
            printed(&mut vm, "(with-temp-buffer (insert \"/* one /* two */ three */\\nobject Sample {}\")
                (let ((root (treesit-parser-root-node (treesit-parser-create 'kotlin))))
                  (list (treesit-node-type (treesit-node-child root 0 t))
                        (treesit-node-type (treesit-node-child root 1 t))
                        (treesit-node-check root 'has-error))))"),
        ]
    });
    assert_eq!(report, [
        "t",
        "(bash c cpp css go html java javascript jsdoc json kotlin python rust toml tsx typescript yaml)",
        "nil",
        "t",
        r#"("program" "class_declaration")"#,
        r#"("block_comment" "object_declaration" nil)"#,
    ]);
}

/// An override naming a missing library hides the bundled grammar. In its
/// own process: a grammar loaded once stays loaded for the session, and
/// the other tests here load rust's.
#[test]
fn an_override_hides_the_bundled_grammar() {
    let user = scratch("override");
    let form = "(princ (let ((treesit-load-name-override-list '((rust \"libtree-sitter-nosuch\" \"tree_sitter_rust\"))))
        (list (treesit-language-available-p 'rust) (car (cdr (treesit-language-available-p 'rust t))))))";
    let output = std::process::Command::new(installed::romacs())
        .args(["-Q", "--batch", "--eval", form]).env("HOME", &user).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "(nil not-found)");
}

/// A library in the user's grammar directory is tried before the bundled
/// grammar: here a library under json's name (`library_without_json`), which
/// opens but has no `tree_sitter_json', so loading json reports GNU's
/// symbol-error instead of finding the bundled json. In a batch session of
/// the executable, whose grammar cache is its own.
#[test]
fn a_library_in_the_users_grammar_directory_comes_first() {
    let user = scratch("shadow");
    std::fs::create_dir_all(user.join("tree-sitter")).unwrap();
    std::os::unix::fs::symlink(library_without_json(&user), user.join("tree-sitter/libtree-sitter-json.so")).unwrap();
    let form = format!("(progn (setq user-emacs-directory {:?})
        (princ (list (car (cdr (treesit-language-available-p 'json t))) (treesit-language-available-p 'python))))",
        format!("{}/", user.display()));
    let output = std::process::Command::new(installed::romacs())
        .args(["-Q", "--batch", "--eval", &form]).env("HOME", &user).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "(symbol-error t)");
}

/// A library that opens but has no `tree_sitter_json`: this process's own
/// C library, from its maps.
#[cfg(target_os = "linux")]
fn library_without_json(_: &Path) -> PathBuf {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    maps.lines().filter_map(|line| line.split_whitespace().nth(5))
        .find(|path| path.ends_with("/libc.so.6")).expect("this process maps libc.so.6").into()
}

/// A library that opens but has no `tree_sitter_json`: an empty one, linked
/// in DIR by the C compiler Rust links with, as macOS keeps its C library
/// only in the shared cache, which no symlink reaches.
#[cfg(target_os = "macos")]
fn library_without_json(dir: &Path) -> PathBuf {
    let library = dir.join("libempty.dylib");
    let linked = std::process::Command::new("cc").args(["-dynamiclib", "-x", "c", "/dev/null", "-o"]).arg(&library).status().unwrap();
    assert!(linked.success(), "cc -dynamiclib");
    library
}

/// Each bundled grammar matches its `treesit-language-source-alist' recipe.
/// Read the recipes from Lisp and evaluate them as the libraries would.
#[test]
fn bundled_grammars_match_the_install_recipes() {
    let user = scratch("pins");
    let report = on_big_stack(move || {
        let mut vm = bootstrapped(&user);
        let mut files: Vec<String> = ["progmodes", "textmodes"].iter().flat_map(|dir| {
            std::fs::read_dir(root().join("lisp").join(dir)).unwrap().filter_map(|e| e.ok()).map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "el")
                    && std::fs::read_to_string(p).is_ok_and(|t| t.contains("'treesit-language-source-alist")))
                .map(|p| format!("{:?}", p.display().to_string()))
                .collect::<Vec<_>>()
        }).collect();
        files.push(format!("{:?}", root().join("lisp/treesit.el").display().to_string()));
        printed(&mut vm, &format!("(let (recipes)
            (dolist (file (list {}))
              (with-temp-buffer
                (insert-file-contents file)
                (condition-case nil
                    (while t
                      (let ((form (read (current-buffer))))
                        (when (and (eq (car-safe form) 'add-to-list)
                                   (equal (nth 1 form) ''treesit-language-source-alist))
                          (push (eval (nth 2 form) t) recipes))))
                  (end-of-file nil))))
            (delq nil (mapcar (lambda (g)
                (let ((recipe (assq (plist-get g :name) recipes)))
                  (unless (and recipe (equal (nth 1 recipe) (plist-get g :url))
                               (equal (plist-get (nthcdr 2 recipe) :commit) (plist-get g :commit)))
                    (list (plist-get g :name) recipe))))
              (romacs-treesit-bundled-grammars))))", files.join(" ")))
    });
    assert_eq!(report, "nil");
}

/// lisp/romacs-treesit.el around `after-find-file': a visit's parse reaches
/// the mode's parser; a visit that cannot use one (unibyte, NOMODES, a file
/// whose local mode overrules the guess) neither fails nor leaves one behind.
#[test]
fn a_visit_parses_early_and_leaves_no_parse_unused() {
    let directory = scratch("visit");
    on_big_stack(move || {
        let mut vm = bootstrapped(&directory);
        let body = "int a;\n".repeat(1000);
        let write = |name: &str, text: String| {
            let path = directory.join(name);
            std::fs::write(&path, text).unwrap();
            path.display().to_string()
        };
        let (plain, literal, nomodes, local) = (write("plain.c", body.clone()), write("literal.c", body.clone()),
                                                write("nomodes.c", body.clone()), write("local.c", format!("/* -*- fundamental -*- */\n{body}")));
        let source = format!(
            "(progn (require 'treesit) (require 'c-ts-mode) (load \"romacs-treesit\") \
               (add-to-list 'major-mode-remap-alist '(c-mode . c-ts-mode)) \
               (let ((idle (lambda () (prog1 (romacs--treesit-parse-early 'c) (romacs--treesit-parse-early nil))))) \
                 (list (with-current-buffer (find-file-noselect {plain:?}) \
                         (list major-mode (treesit-node-child-count (treesit-buffer-root-node)))) \
                       (with-temp-buffer (set-buffer-multibyte nil) (insert-file-contents-literally {literal:?} t) (after-find-file nil nil nil nil t) \
                         (list enable-multibyte-characters major-mode)) \
                       (with-temp-buffer (insert-file-contents {nomodes:?} t) (after-find-file nil nil nil nil t) \
                         (list major-mode (funcall idle))) \
                       (with-current-buffer (find-file-noselect {local:?}) \
                         (list major-mode (funcall idle))))))");
        assert_eq!(printed(&mut vm, &source), "((c-ts-mode 1000) (nil fundamental-mode) (fundamental-mode t) (fundamental-mode t))");
    });
}

/// A tree-sitter buffer in MODE showing TEXT with point after the first
/// "retur", fontified by jit-lock as a session's is, the frame drawn once.
fn typing_buffer(vm: &mut Vm, feature: &str, mode: &str, text: &str) {
    typing_buffer_after(vm, feature, mode, text, "retur");
}

/// `typing_buffer' with point after the first AFTER.
fn typing_buffer_after(vm: &mut Vm, feature: &str, mode: &str, text: &str, after: &str) {
    let source = format!(
        "(progn (require 'treesit) (require '{feature}) (load \"romacs-treesit\") \
           (set-window-buffer nil (get-buffer-create \"typed\")) (set-buffer \"typed\") \
           (insert {text:?}) ({mode}) (setq-local treesit-font-lock-level 4) (treesit-font-lock-recompute-features) \
           (font-lock-mode 1) (jit-lock-register #'font-lock-fontify-region) \
           (setq-local fontification-functions '(jit-lock-function)) \
           (goto-char (point-min)) (search-forward {after:?}))");
    vm.eval_source(&source).unwrap();
    vm.frame_snapshot(800, 600).unwrap();
}

/// The face of the character before point after a frame of the key typing
/// `n' with `self-insert-command', which inherits the face before it; and
/// whether that frame left the edit to the next.
fn type_n(vm: &mut Vm) -> (String, bool) {
    vm.eval_source("(let ((last-command-event ?n)) (self-insert-command 1))").unwrap();
    vm.defer_parse().unwrap();
    vm.frame_snapshot(800, 600).unwrap();
    let face = printed(vm, "(get-text-property (1- (point)) 'face)");
    (face, vm.deferred_parse_done())
}

/// A key whose reparse fits `romacs-treesit-parse-budget' is parsed before
/// its frame, which shows the character with its final face: `retur' typed
/// to `return' is a keyword in that frame, in C, Rust and Python alike.
#[test]
fn a_key_within_the_parse_budget_shows_its_final_face() {
    let user = scratch("final-face");
    let faces = on_big_stack(move || {
        let mut vm = bootstrapped(&user);
        [("c-ts-mode", "c-ts-mode", "int f (void)\n{\n  retur 0;\n}\n"),
         ("rust-ts-mode", "rust-ts-mode", "fn f() -> i32 {\n    retur 0;\n}\n"),
         ("python", "python-ts-mode", "def f():\n    retur 0\n")]
            .map(|(feature, mode, text)| {
                typing_buffer(&mut vm, feature, mode, text);
                let typed = type_n(&mut vm);
                vm.eval_source("(kill-buffer \"typed\")").unwrap();
                (mode, typed)
            })
    });
    for (mode, (face, left)) in faces {
        assert_eq!((face.as_str(), left), ("font-lock-keyword-face", false), "{mode}");
    }
}

/// Past the budget the key's frame shows the character with the face it
/// inherited, the parse stopped where the budget ran out; the next frame
/// parses and shows its final face. That reparse took more than the
/// budget too, so the next key goes to the frame without trying to parse
/// first. A budget of zero never parses first.
#[test]
fn a_key_past_the_parse_budget_shows_before_its_parse() {
    let user = scratch("past-budget");
    let seen = on_big_stack(move || {
        let mut vm = bootstrapped(&user);
        let mut seen = Vec::new();
        for budget in [1, 0] {
            typing_buffer(&mut vm, "c-ts-mode", "c-ts-mode", &format!("{}int f (void)\n{{\n  retur 0;\n}}\n", "int a;\n".repeat(200)));
            vm.eval_source(&format!("(setq romacs-treesit-parse-budget {budget})")).unwrap();
            let (inherited, left) = type_n(&mut vm);
            vm.defer_parse().unwrap();
            vm.frame_snapshot(800, 600).unwrap();
            let last = printed(&mut vm, "(get-text-property (1- (point)) 'face)");
            vm.eval_source("(let ((last-command-event ?x)) (self-insert-command 1))").unwrap();
            let parses = romacs_vm::treesit_parses_on_this_thread();
            vm.defer_parse().unwrap();
            let tried = romacs_vm::treesit_parses_on_this_thread() != parses;
            vm.frame_snapshot(800, 600).unwrap();
            seen.push((inherited != "font-lock-keyword-face", left, last, tried, vm.deferred_parse_done()));
            vm.eval_source("(kill-buffer \"typed\")").unwrap();
        }
        seen
    });
    for (budget, (inherited, left, last, tried, next_left)) in [1, 0].into_iter().zip(seen) {
        assert!(inherited && left, "budget {budget}: the key's frame shows the inherited face");
        assert_eq!(last, "font-lock-keyword-face", "budget {budget}: the next frame parses");
        assert!(!tried && next_left, "budget {budget}: a key after a reparse past the budget does not try");
    }
}

/// A frame after every parse thread has landed: what the faces settle to.
fn settled(vm: &mut Vm) {
    for _ in 0..20_000 {
        vm.land_treesit();
        vm.defer_parse().unwrap();
        vm.frame_snapshot(800, 600).unwrap();
        let left = vm.deferred_parse_done();
        if !left && printed(vm, "(romacs--treesit-parsing-p)") == "nil" { return; }
        std::thread::sleep(std::time::Duration::from_micros(500));
    }
    panic!("the parse never settled");
}

/// ROUNDS times, KEY typed at point and taken back, each settled: the
/// face its frame showed the character in, whether that frame left the
/// edit to the next, and the face it settled to.
fn typed_rounds(vm: &mut Vm, key: char, rounds: usize) -> Vec<(String, bool, String)> {
    (0..rounds).map(|_| {
        vm.eval_source(&format!("(let ((last-command-event ?{key})) (self-insert-command 1))")).unwrap();
        vm.defer_parse().unwrap();
        vm.frame_snapshot(800, 600).unwrap();
        let shown = printed(vm, "(get-text-property (1- (point)) 'face)");
        let left = vm.deferred_parse_done();
        settled(vm);
        let last = printed(vm, "(get-text-property (1- (point)) 'face)");
        vm.eval_source("(delete-char -1)").unwrap();
        settled(vm);
        (shown, left, last)
    }).collect()
}

/// A C buffer whose comment `/* ... *' runs over the lines after it, point
/// after its last `*', the window showing it: a `/' closes it.
const OPEN_COMMENT: &str = "int a;\n/* start\nint b;\nint c; *\nint d;\n";

/// The face of OPEN_COMMENT's `int b' once a `/' closed the comment, its
/// frame built as `frame' builds it, then settled.
fn closed_comment_face(vm: &mut Vm, frame: impl FnOnce(&mut Vm)) -> String {
    vm.eval_source("(let ((last-command-event ?/)) (self-insert-command 1))").unwrap();
    frame(vm);
    vm.deferred_parse_done();
    settled(vm);
    printed(vm, "(save-excursion (goto-char (point-min)) (search-forward \"int b\") (get-text-property (1- (point)) 'face))")
}

/// A frame that skips `pre-redisplay-functions' fontifies no buffer whose
/// reparse is due, so the ranges the reparse changed are not lost: lines
/// a `/' turns into a comment take the comment's face, whether the
/// reparse landed from its thread before the frame laid the window out,
/// or ran before the frame while another window deferred it.
#[test]
fn a_frame_without_pre_redisplay_loses_no_changed_ranges() {
    let user = scratch("changed-ranges");
    let faces = on_big_stack(move || {
        let mut vm = bootstrapped(&user);
        vm.set_background_wake(std::sync::Arc::new(|| {}));
        // A: the reparse on its thread lands before the frame's layout.
        typing_buffer_after(&mut vm, "c-ts-mode", "c-ts-mode", OPEN_COMMENT, "int c; *");
        settled(&mut vm);
        vm.eval_source("(setq romacs-treesit-parse-budget 0)").unwrap();
        let landed = closed_comment_face(&mut vm, |vm| {
            vm.defer_parse().unwrap();
            for _ in 0..20_000 {
                if printed(vm, "(romacs--treesit-parsing-p)") == "nil" { break; }
                std::thread::sleep(std::time::Duration::from_micros(500));
            }
            vm.frame_snapshot(800, 600).unwrap();
        });
        vm.eval_source("(progn (setq romacs-treesit-parse-budget 50) (kill-buffer \"typed\"))").unwrap();
        // B: another window's edit, whose parser tracks lines and columns
        // and so parses on no thread, defers the frame.
        vm.eval_source("(progn (set-window-buffer nil (get-buffer-create \"other\")) (set-buffer \"other\") (insert \"int z;\\n\") \
            (let ((treesit-languages-require-line-column-tracking '(c))) (c-ts-mode)) \
            (font-lock-mode 1) (jit-lock-register #'font-lock-fontify-region) \
            (setq-local fontification-functions '(jit-lock-function)) \
            (select-window (split-window)))").unwrap();
        typing_buffer_after(&mut vm, "c-ts-mode", "c-ts-mode", OPEN_COMMENT, "int c; *");
        settled(&mut vm);
        vm.eval_source("(with-current-buffer \"other\" (goto-char (point-max)) (insert \"x\"))").unwrap();
        let beside = closed_comment_face(&mut vm, |vm| {
            vm.defer_parse().unwrap();
            vm.frame_snapshot(800, 600).unwrap();
        });
        (landed, beside)
    });
    assert_eq!(faces, ("font-lock-comment-face".into(), "font-lock-comment-face".into()));
}

/// An embedded parser nothing asks once its text is out of view (JSDoc in
/// `js-ts-mode'), and the parser of a killed indirect buffer, hold no key
/// of the buffer back from its parse before its frame.
#[test]
fn parsers_nothing_asks_hold_no_key_back() {
    let user = scratch("unasked");
    let runs = on_big_stack(move || {
        let mut vm = bootstrapped(&user);
        vm.set_background_wake(std::sync::Arc::new(|| {}));
        let text = format!("/** Add.\n * @param {{number}} x the thing\n */\nfunction f(x) {{\n  return x;\n}}\n{}function g(y) {{\n  retur y;\n}}\n",
                           "const k = 1;\n".repeat(300));
        typing_buffer_after(&mut vm, "js", "js-ts-mode", &text, "@param");
        settled(&mut vm);
        vm.eval_source("(progn (goto-char (point-max)) (search-backward \"retur\") (forward-char 5))").unwrap();
        settled(&mut vm);
        let embedded = printed(&mut vm, "(length (treesit-parser-list nil 'jsdoc t))");
        let alone = typed_rounds(&mut vm, 'n', 6);
        vm.eval_source("(let ((indirect (clone-indirect-buffer \"indirect\" nil))) \
            (with-current-buffer indirect (treesit-parser-root-node (treesit-parser-create 'javascript nil t))) \
            (kill-buffer indirect))").unwrap();
        settled(&mut vm);
        let killed = typed_rounds(&mut vm, 'n', 6);
        (embedded, alone, killed)
    });
    let (embedded, alone, killed) = runs;
    assert_ne!(embedded, "0", "the JSDoc comment made an embedded parser");
    for (round, (shown, left, last)) in alone.into_iter().chain(killed).enumerate() {
        assert!(!left && shown == "font-lock-keyword-face" && shown == last, "round {round}: shown {shown}, settled {last}, left {left}");
    }
}

/// In a session that can be woken, as a live one is, each key of a run
/// typed and taken back shows in its own frame the face its text settles
/// to: a character completing `return' as a keyword, one typed right after
/// `return' as no keyword, in C and Python alike.
#[test]
fn keys_in_a_woken_session_show_their_settled_faces() {
    let user = scratch("woken");
    let runs = on_big_stack(move || {
        let mut vm = bootstrapped(&user);
        vm.set_background_wake(std::sync::Arc::new(|| {}));
        [("c-ts-mode", "c-ts-mode", "int f (void)\n{\n  retur 0;\n}\n", "retur", 'n'),
         ("c-ts-mode", "c-ts-mode", "int f (void)\n{\n  return 0;\n}\n", "return", 'x'),
         ("python", "python-ts-mode", "def f():\n    retur 0\n", "retur", 'n')]
            .map(|(feature, mode, text, after, key)| {
                typing_buffer_after(&mut vm, feature, mode, text, after);
                settled(&mut vm);
                let rounds = typed_rounds(&mut vm, key, 16);
                vm.eval_source("(kill-buffer \"typed\")").unwrap();
                (mode, key, rounds)
            })
    });
    for (mode, key, rounds) in runs {
        for (round, (shown, left, last)) in rounds.into_iter().enumerate() {
            assert!(!left && shown == last, "{mode} {key} round {round}: shown {shown}, settled {last}, left {left}");
            assert_eq!(shown == "font-lock-keyword-face", key == 'n', "{mode} {key} round {round}: {shown}");
        }
    }
}


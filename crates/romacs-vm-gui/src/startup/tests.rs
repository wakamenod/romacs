use super::*;
use super::definitions::{GNU_EDITING, launch_lisp};
use crate::evaluator::on_evaluator;

mod visits;
mod runtime_tree;
mod session;
use crate::test_home::private_home;
use romacs_vm::CommandEvent;

fn printed(vm: &mut Vm, source: &str) -> String {
    let value = vm
        .eval_source(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    value.display().unwrap()
}
/// Return the buffer's mode line or `GLOBAL` if changing the default
/// also changes the value in this buffer.
fn own_mode_line(name: &str) -> String {
    format!("(with-current-buffer {} (let ((old (default-value 'mode-line-format))) \
                 (set-default 'mode-line-format 'romacs-test-probe) \
                 (prog1 (if (eq mode-line-format 'romacs-test-probe) 'GLOBAL mode-line-format) \
                   (set-default 'mode-line-format old))))", lisp_string(name))
}
/// The default face's size (lisp/session/romacs-startup.el), in pixels.
const FOURTEEN_POINTS: f32 = 14.0 * 96.0 / 72.0;
fn workspace(floor: usize) -> Vm {
    let mut vm = Vm::new();
    vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
    vm.set_collection_floor(floor);
    initialize(&mut vm).unwrap();
    vm
}
#[test]
fn workspace_defaults_to_iosevka_without_a_launcher_override() {
    let vm = workspace(1);
    let face = vm.display_default_face().unwrap();
    assert_eq!(face.family, "Iosevka", "WORKSPACE_DEFAULT_MUST_BE_IOSEVKA");
    // Romacs's own size, 14 points, not the frame's 20-pixel cell.
    assert!((face.pixel_size - FOURTEEN_POINTS).abs() < 0.01, "{face:?}");
    assert_eq!(face.foreground, [212, 197, 160]);
    assert_eq!(face.background, [0, 0, 0]);
}

fn key(vm: &mut Vm, code: i64) {
    let outcome = vm.command_event(CommandEvent::Character(code)).unwrap();
    assert!(outcome.signal.is_none(), "{outcome:?}");
}
/// C-x CODE as one key sequence, through the command loop.
fn chord(vm: &mut Vm, code: i64) {
    let outcome = vm.command_keys(&[CommandEvent::Character(24), CommandEvent::Character(code)]).unwrap();
    assert!(outcome.signal.is_none(), "{outcome:?}");
}

#[test]
fn real_results_and_rum_survive_collection() {
    let mut vm = workspace(1);
    assert!(vm.heap_stats().collections > 0);
    assert_eq!(
        printed(
            &mut vm,
            "(eq (current-buffer) (get-buffer \"*scratch*\"))"
        ),
        "t"
    );
    assert_eq!(vm.frame_snapshot(1200, 800).unwrap().windows.len(), 3);
    let text = printed(
        &mut vm,
        "(with-current-buffer \"*VM evaluations*\" (buffer-string))",
    );
    for result in [
        "=> 42",
        "=> (49 8 6)",
        "Hello, κόσμε!",
        "=> 29",
        "live objects /",
        "allocations /",
    ] {
        assert!(text.contains(result), "missing {result}: {text}");
    }
    assert_eq!(printed(&mut vm, "(romacs-demo-sum '(10 20))"), "30");
    vm.collect_garbage();
    let after = printed(
        &mut vm,
        "(with-current-buffer \"*VM evaluations*\" (buffer-string))",
    );
    assert_eq!(text, after);
    let face = vm.display_default_face().unwrap();
    assert_eq!(face.foreground, [0xd4, 0xc5, 0xa0]);
    assert_eq!(face.background, [0, 0, 0]);
}

#[test]
fn startup_publishes_mode_lines_and_the_stock_theme_s_faces() {
    let mut vm = workspace(1);
    let snapshot = vm.frame_snapshot(1200, 800).unwrap();
    for (window, name) in snapshot
        .windows
        .iter()
        .take(2)
        .zip(["*scratch*", "*VM evaluations*"])
    {
        let band = window
            .snapshot
            .mode_line
            .as_ref()
            .expect("visible mode line");
        assert!(band.utf8.contains(name), "{}", band.utf8);
    }
    assert_eq!(
        printed(
            &mut vm,
            "(with-current-buffer \"*VM evaluations*\" mode-line-format)"
        ),
        "(\"-\" \"%z%*%+%@\" \"  \" \"%12b\" \"   \" \"%p L%l\" \"   \" \"[stand-in: no bindings.el]\" \"   evaluated at startup\")"
    );
    // Each workspace buffer has its own format, as before the stand-in.
    for name in ["*scratch*", "*VM evaluations*"] {
        assert_ne!(printed(&mut vm, &own_mode_line(name)), "GLOBAL", "{name}");
    }
    // The format is the labelled stand-in for bindings.el, expanded by
    // GNU's engine: both windows show their own buffer and position.
    for window in &snapshot.windows[..2] {
        let band = &window.snapshot.mode_line.as_ref().unwrap().utf8;
        assert!(band.starts_with("--"), "{band}");
        assert!(band.contains("[stand-in: no bindings.el]"), "{band}");
        assert!(band.contains(" L"), "{band}");
    }
    assert_eq!(
        printed(&mut vm, "(get-text-property 1 'face)"),
        "font-lock-function-name-face"
    );
    let cases = [
        ("default", "d4c5a0", "000000"),
        ("cursor", "", "9099d9"),
        ("mode-line", "d4c5a0", "1b1814"),
        ("mode-line-inactive", "756b59", "141414"),
        ("region", "d4c5a0", "3e4451"),
        ("fringe", "000000", "000000"),
        ("highlight", "d4c5a0", "7030af"),
        ("minibuffer-prompt", "d2b580", ""),
        ("font-lock-keyword-face", "c9a2f2", ""),
        ("font-lock-string-face", "aacb75", ""),
        ("font-lock-comment-face", "a99c84", ""),
        ("font-lock-function-name-face", "e3b56a", ""),
        ("font-lock-variable-name-face", "a8c6bf", ""),
        ("font-lock-constant-face", "e8a070", ""),
        ("font-lock-type-face", "5fb0a8", ""),
        ("font-lock-builtin-face", "d0a3e8", ""),
        ("font-lock-warning-face", "e89e30", ""),
        ("link", "4cc9f0", ""),
        ("error", "c97054", ""),
        ("warning", "e89e30", ""),
        ("success", "00b8ad", ""),
    ];
    for (name, foreground, background) in cases {
        printed(&mut vm, &format!("(put-text-property 1 2 'face '{name})"));
        let snapshot = vm.frame_snapshot(1200, 800).unwrap();
        let window = &snapshot.windows[0].snapshot;
        let face = &window.faces[window.text.face_runs[0].face.0 as usize];
        for (expected, actual) in [(foreground, face.foreground), (background, face.background)]
        {
            if !expected.is_empty() {
                let rgb: Vec<u8> = (0..6)
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&expected[i..i + 2], 16).unwrap())
                    .collect();
                assert_eq!(actual.as_slice(), rgb.as_slice(), "{name}");
            }
        }
    }
}

#[test]
fn a_file_argument_shows_only_that_file_in_one_window() {
    let dir = std::env::temp_dir().join(format!("romacs-startup-file-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // A file argument is visited by its canonical name, which a
    // symlinked temporary directory changes (macOS's /tmp).
    let dir = dir.canonicalize().unwrap();
    let file = dir.join("notes.org");
    std::fs::write(&file, "* Heading\nλ body\n").unwrap();
    let mut vm = Vm::new();
    vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
    vm.set_collection_floor(1);
    initialize_files(&mut vm, std::slice::from_ref(&file)).unwrap();
    // GNU's `emacs FILE` shows the file in the whole frame: no demo split.
    let snapshot = vm.frame_snapshot(1200, 800).unwrap();
    assert_eq!(snapshot.windows.len(), 2, "one window plus the minibuffer");
    let band = snapshot.windows[0].snapshot.mode_line.as_ref().expect("visible mode line");
    assert!(band.utf8.contains("notes.org"), "{}", band.utf8);
    assert_eq!(printed(&mut vm, "(get-buffer \"*VM evaluations*\")"), "nil");
    let path = lisp_string(file.to_str().unwrap());
    assert_eq!(
        printed(&mut vm, &format!(
            "(with-current-buffer (window-buffer (selected-window)) (list (equal buffer-file-name {path}) (buffer-string) (window-point (selected-window))))")),
        "(t \"* Heading\\nλ body\\n\" 1)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn startup_point_is_in_blank_editable_area_after_help() {
    let mut vm = workspace(1);
    assert_eq!(
        printed(
            &mut vm,
            "(and (= (point) (point-max)) (= (point) romacs-gui-scratch-start) (= (window-point romacs-gui-welcome-window) (point)))"
        ),
        "t"
    );
    let help = printed(&mut vm, "(buffer-string)");
    assert!(help.ends_with("survives.\\n\\n\""), "{help}");
    key(&mut vm, 120);
    assert_eq!(
        printed(
            &mut vm,
            "(buffer-substring (point-min) romacs-gui-scratch-start)"
        ),
        help
    );
    assert_eq!(
        printed(
            &mut vm,
            "(buffer-substring romacs-gui-scratch-start (point-max))"
        ),
        "\"x\""
    );
    let snapshot = vm.frame_snapshot(1200, 800).unwrap();
    assert_eq!(
        snapshot.windows[0].snapshot.point_byte,
        snapshot.windows[0].snapshot.text.utf8.len()
    );
}

#[test]
fn keymap_commands_manage_nested_windows_and_quit() {
    let mut vm = workspace(1);
    chord(&mut vm, 50); // C-x 2
    chord(&mut vm, 51); // C-x 3
    assert_eq!(
        printed(&mut vm, "(length (romacs-gui-leaves (romacs-gui-root)))"),
        "4"
    );
    chord(&mut vm, 111); // C-x o
    chord(&mut vm, 48); // C-x 0
    assert_eq!(
        printed(&mut vm, "(length (romacs-gui-leaves (romacs-gui-root)))"),
        "3"
    );
    chord(&mut vm, 49); // C-x 1
    assert_eq!(
        printed(&mut vm, "(length (romacs-gui-leaves (romacs-gui-root)))"),
        "1"
    );
    key(&mut vm, 120);
    assert_eq!(
        printed(&mut vm, "(buffer-substring (- (point) 1) (point))"),
        "\"x\""
    );
    assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "nil");
    chord(&mut vm, 3); // C-x C-c
    assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "t");
}

/// The WARM census and the GUI start with the same libraries in `loadup.el`.
#[test]
fn preload_chain_is_the_warm_census_chain() {
    let script = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/lisp-census")).unwrap();
    let start = script.find("BOOTSTRAP_CHAIN = [").expect("census chain") + "BOOTSTRAP_CHAIN = [".len();
    let list = &script[start..start + script[start..].find(']').unwrap()];
    let census: Vec<&str> = list.split(',').map(|s| s.trim().trim_matches('\'')).filter(|s| !s.is_empty()).collect();
    let loadup = std::fs::read_to_string(source_lisp().join(tree_file("loadup"))).unwrap();
    let (_, sites) = crate::loadup::load_sites(&loadup).unwrap();
    let first: Vec<&str> = sites.iter().take(census.len()).map(|s| s.name.as_str()).collect();
    assert_eq!((census.len(), first), (17, census));
}

/// A world's noted errors are newest first: a session restored from it
/// takes the oldest as its first, and its own later notes do not
/// replace it.
#[test]
fn a_restored_world_s_oldest_lisp_error_comes_first() {
    let first = on_evaluator(|| {
        let mut vm = Vm::new();
        vm.eval_source(&format!("(setq {LISP_ERRORS} '(\"newest\" \"oldest\"))")).unwrap();
        first_noted_from_world(&mut vm).unwrap();
        note_lisp_error(&mut vm, "this process's own").unwrap();
        first_noted_lisp_error()
    });
    assert_eq!(first.as_deref(), Some("oldest"));
}

fn scratch_lisp(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("romacs-startup-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in files { std::fs::write(dir.join(file), text).unwrap(); }
    dir
}

/// The checkout's lisp/, the source tree scratch trees link into.
fn source_lisp() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lisp")
}

/// The file of the checkout's library NAME, relative to its lisp/: where
/// `load` finds it on the runtime tree's load path.
pub(super) fn tree_file(name: &str) -> String {
    let lisp = source_lisp();
    let file = crate::lisp_layout::locate(&crate::lisp_layout::own_load_path(&lisp).unwrap(), name)
        .unwrap_or_else(|| panic!("no library {name} in {}", lisp.display()));
    file.strip_prefix(&lisp).unwrap().to_string_lossy().into_owned()
}

/// A runtime root for `--loadup`: `lisp/` holding FILES (relative to it),
/// BOOTSTRAP as the shared chain, and an interactive session file that
/// clears `noninteractive` and stands in for the startup sequence, each
/// where the checkout has its library. Returns `lisp/`.
fn scratch_runtime(name: &str, bootstrap: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
    let root = scratch_lisp(name, &[]);
    let gnu = root.join("lisp");
    std::fs::create_dir_all(&gnu).unwrap();
    let place = |path: &str| {
        let file = gnu.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // A file of the tree's own replaces its link, never the source.
        let _ = std::fs::remove_file(&file);
        file
    };
    // Romacs's own Lisp, which the launch loads from its tree, its
    // layout, and the GNU files it takes editing functions a short
    // chain lacks from.
    let source = source_lisp();
    let libraries = launch_lisp().chain(GNU_EDITING.iter().map(|(library, _)| *library)).map(tree_file);
    for path in libraries.chain(["bundled.json".to_owned()]) {
        std::os::unix::fs::symlink(source.join(&path), place(&path)).unwrap();
    }
    for (file, text) in files { std::fs::write(place(file), text).unwrap(); }
    std::fs::write(place(&tree_file(LOADUP_BOOTSTRAP)), bootstrap).unwrap();
    // A scratch chain has no startup.el: its session file clears
    // `noninteractive', stands in for the screen's directory and
    // keymap, and always shows the full startup screen.
    std::fs::write(place(&tree_file("romacs-gui-loadup")), "(setq noninteractive nil)
(setq command-line-default-directory default-directory romacs-startup-screen-map (make-sparse-keymap))
(defun romacs-gui-loadup-after-init () nil)
(defun romacs-gui-loadup-command-line-1 () 'full)
(defun romacs-gui-loadup-startup-buffer (name)
  (or (get-buffer name)
      (with-current-buffer (get-buffer-create name)
        (setq default-directory command-line-default-directory)
        (use-local-map romacs-startup-screen-map)
        (insert \"Romacs\\n\")
        (setq buffer-read-only t)
        (set-buffer-modified-p nil)
        (goto-char (point-min))
        (current-buffer))))
(defun romacs-gui-loadup-startup-screen (buffer concise) (set-window-buffer nil buffer) (set-buffer buffer))
(defun romacs-gui-loadup-normal-top-level () nil)\n").unwrap();
    // A scratch chain has no minibuffer.el or icomplete.el to configure.
    std::fs::write(place(&tree_file("romacs-completion-defaults")), "(provide 'romacs-completion-defaults)\n").unwrap();
    gnu
}

/// A GNU command takes over a key only if loadup defined it.
/// Pre-existing native definitions leave the stand-in bound.
#[test]
fn gnu_commands_take_over_only_where_loadup_defined_them() {
    let dir = scratch_runtime("takeover", "(load \"defs\")\n(load \"broken\")\n", &[
        ("defs.el", ";;; -*- lexical-binding: t -*-\n(defun next-line () (interactive) (forward-line 1))\n"),
        // Signals at form 1, so its split-window-below never exists.
        ("broken.el", "(car 1)\n(defun split-window-below () (interactive) nil)\n"),
    ]);
    let started = on_evaluator(move || {
        let mut vm = Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        vm.set_collection_floor(1);
        // Stand in for a native command whose definition loadup leaves alone.
        vm.eval_source("(defun other-window () (interactive) 'vm2-native)").unwrap();
        let started = initialize_loadup_from(&mut vm, Launch::Loadup, None, &dir).unwrap();
        finish_loadup(&mut vm, &started).unwrap();
        let bound = |vm: &mut Vm, key: &str| { let v = vm.eval_source(&format!("(key-binding {key})")).unwrap(); v.display().unwrap() };
        let keys: Vec<String> = ["[14]", "[down]", "[16]", "[24 50]", "[24 111]", "[24 5]"].iter().map(|k| bound(&mut vm, k)).collect();
        vm.collect_garbage();
        assert_eq!(bound(&mut vm, "[14]"), "next-line", "binding survives a collection");
        let status = started.status();
        (started.bindings, keys, status)
    });
    let (bindings, keys, status) = started;
    assert_eq!(keys, ["next-line", "next-line", "romacs-gui-previous-line", "romacs-gui-split-below",
                      "romacs-gui-other-window", "romacs-gui-eval-last-sexp"]);
    let gnu: Vec<_> = bindings.iter().filter(|b| b.gnu_defined).map(|b| b.key).collect();
    assert_eq!(gnu, ["[14]", "[down]"]);
    assert!(status.contains("journey keys: 2 GNU, 11 romacs stand-in"), "{status}");
}

/// Mode lines after `--loadup`, from a chain whose files are known:
/// (the startup screen's painted band, the screen's and *scratch*'s own
/// `mode-line-format` or `GLOBAL` when it has none, the default value,
/// `gnu_mode_line`).
fn loadup_mode_lines(name: &str, loadup: &'static str) -> (Vec<String>, Vec<String>, String, bool) {
    let dir = scratch_runtime(name, loadup, &[]);
    on_evaluator(move || {
        let mut vm = Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        let started = initialize_loadup_from(&mut vm, Launch::Loadup, None, &dir).unwrap();
        finish_loadup(&mut vm, &started).unwrap();
        let snapshot = vm.frame_snapshot(1200, 800).unwrap();
        assert_eq!(snapshot.windows.len(), 2, "the screen's window and the minibuffer");
        let bands = snapshot.windows.iter().take(1)
            .map(|w| w.snapshot.mode_line.as_ref().map_or(String::new(), |b| b.utf8.clone())).collect();
        let locals = [STARTUP_SCREEN, "*scratch*"].iter().map(|b| printed(&mut vm, &own_mode_line(b))).collect();
        let global = printed(&mut vm, "(default-value 'mode-line-format)");
        (bands, locals, global, started.gnu_mode_line)
    })
}

/// Loadup did not reach bindings.el's `mode-line-format`: the default
/// is the labelled stand-in, so the screen says bindings.el did not load.
#[test]
fn workspace_mode_lines_are_labelled_stand_ins_when_bindings_el_did_not_load() {
    let (bands, locals, global, gnu) = loadup_mode_lines("ml-stand-in", "(setq romacs-test-loadup-ran t)\n");
    assert!(!gnu);
    let stand_in = r#""-" "%z%*%+%@" "  " "%12b" "   " "%p L%l" "   " "[stand-in: no bindings.el]""#;
    assert_eq!(locals, ["GLOBAL", "GLOBAL"]);
    assert_eq!(global, format!("({stand_in} \"   Rum / VM\")"));
    for (band, name) in bands.iter().zip([STARTUP_SCREEN]) {
        assert!(band.starts_with("--") && band.contains(name) && band.contains(" L"), "{band}");
        assert!(band.contains("[stand-in: no bindings.el]"), "{band}");
    }
}

/// Loadup set `mode-line-format` (as GNU's bindings.el does): GNU's
/// value wins untouched, globally and in the startup buffers.
#[test]
fn workspace_leaves_gnus_mode_line_format_alone_when_loadup_set_it() {
    let (bands, locals, global, gnu) = loadup_mode_lines("ml-gnu", "(set-default 'mode-line-format '(\"GNU-SET %b\"))\n");
    assert!(gnu);
    assert_eq!(locals, ["GLOBAL", "GLOBAL"]);
    assert_eq!(global, "(\"GNU-SET %b\")");
    for (band, name) in bands.iter().zip([STARTUP_SCREEN]) {
        assert!(band.starts_with(&format!("GNU-SET {name}")), "{band}");
        assert!(!band.contains("stand-in"), "{band}");
    }
}

#[test]
fn workspace_preserves_unchanged_bound_mode_line_defaults() {
    for initial in ["nil", "'(\"PREBOUND %b\")"] {
        let dir = scratch_runtime("ml-prebound", "(set-default 'mode-line-format (default-value 'mode-line-format))\n", &[]);
        let setup = format!("(setq romacs-test-mode-line {initial}) (set-default 'mode-line-format romacs-test-mode-line)");
        on_evaluator(move || {
            let mut vm = Vm::new();
            vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
            let started = initialize_loadup_from(&mut vm, Launch::Loadup, Some(&setup), &dir).unwrap();
            finish_loadup(&mut vm, &started).unwrap();
            assert!(started.gnu_mode_line, "an unchanged bound default must not be mistaken for an unset default: {initial}");
            assert_eq!(printed(&mut vm, "(eq (default-value 'mode-line-format) romacs-test-mode-line)"), "t");
            for buffer in [STARTUP_SCREEN, "*scratch*"] {
                assert_eq!(printed(&mut vm, &own_mode_line(buffer)), "GLOBAL", "{buffer}: {initial}");
            }
            let snapshot = vm.frame_snapshot(1200, 800).unwrap();
            println!("startup reproduction: initial={initial} gnu_mode_line={} bands={:?}", started.gnu_mode_line,
                snapshot.windows.iter().take(1).map(|w| w.snapshot.mode_line.as_ref().map(|b| b.utf8.clone())).collect::<Vec<_>>());
            for (window, name) in snapshot.windows.iter().take(1).zip([STARTUP_SCREEN]) {
                if initial == "nil" {
                    assert!(window.snapshot.mode_line.is_none(), "GNU nil must suppress the mode line: {name}");
                } else {
                    let band = &window.snapshot.mode_line.as_ref().expect("prebound format paints a mode line").utf8;
                    assert!(band.starts_with(&format!("PREBOUND {name}")), "{band}");
                    assert!(!band.contains("stand-in"), "{band}");
                }
            }
        });
    }
}

#[test]
fn workspace_leaves_a_gnu_set_nil_mode_line_format_alone() {
    let (bands, locals, global, gnu) = loadup_mode_lines("ml-gnu-nil", "(set-default 'mode-line-format nil)\n");
    assert_eq!((gnu, global.as_str()), (true, "nil"));
    assert_eq!(locals, ["GLOBAL", "GLOBAL"]);
    assert!(bands.iter().all(|b| !b.contains("stand-in")), "{bands:?}");
}

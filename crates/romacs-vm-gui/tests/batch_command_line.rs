//! `romacs-vm-gui [-Q] --batch ARGS...` against pinned GNU's `emacs [-Q]
//! --batch ARGS...`: the command line packages spawn through
//! `invocation-name` (startup.el `command-line-1`'s `-L`, `-l`, `-f` and
//! `--eval`, `command-line-args-left`, `kill-emacs` and its hook, and the
//! batch report of an uncaught error). Each case runs both in the same
//! private HOME and directory and compares the exit status and stdout; an
//! error case compares the status and the message, stderr's last line,
//! since GNU's batch backtrace (on stdout) is VM2-ERRTEXT1; a case of both
//! compares the status, stdout and stderr.
//! The HOME holds an init file, which a batch session never loads. A
//! Romacs session boots from its batch world in that HOME's cache
//! (src/batch.rs), which a first session prepares in the store
//! `--world-build` made.
#[path = "support/installed.rs"]
mod installed;
use std::path::Path;
use std::process::Command;

const LIBRARY: &str = r#"(defun t-batch ()
  (princ (format "args=%S\n" command-line-args-left))
  (setq command-line-args-left nil)
  (kill-emacs 7))
(provide 't-batch)
"#;

const ORDER: &str = "(princ \"b\")\n";

const BAD: &str = "(error \"in load %d\" 2)\n";

const INIT: &str = "(provide 't-init)\n(princ \"init loaded\\n\")\n";

#[derive(Clone, Copy, PartialEq)]
enum Compare { Stdout, LastStderr, Both }

struct Case { args: Vec<String>, compare: Compare }

fn cases(lib: &Path) -> Vec<Case> {
    use Compare::*;
    let (order, bad) = (lib.join("t-order.el").display().to_string(), lib.join("t-bad.el").display().to_string());
    let lib = lib.display().to_string();
    let case = |args: &[&str], stderr| Case { args: args.iter().map(|a| a.to_string()).collect(), compare: if stderr { LastStderr } else { Stdout } };
    let both = |args: &[&str]| Case { args: args.iter().map(|a| a.to_string()).collect(), compare: Both };
    vec![
        case(&["-Q", "--batch", "--eval",
               "(progn (add-hook 'kill-emacs-hook (lambda () (princ \"hook\\n\"))) (princ (format \"%S %S\\n\" noninteractive command-line-args-left)))",
               "-f", "ignore", "--eval", "(kill-emacs 3)"], false),
        case(&["-Q", "--batch", "-L", &lib, "-l", "t-batch", "-f", "t-batch", "one", "two"], false),
        case(&["-Q", "--batch", "-L", "lib", "--eval", "(progn (require 't-batch) (princ (featurep 't-batch)))"], false),
        case(&["--batch", "-Q", "--eval", "(error \"boom %d\" 1)"], true),
        case(&["-Q", "--batch"], false),
        // fileio.c's stream DEFUNs on the process's own streams: stdin
        // closed, stdout flushed and still written.
        case(&["-Q", "--batch", "--eval", "(progn (princ \"a\") (princ (list (set-binary-mode 'stdout t) (file--close-stream 'stdin) (unix-sync))))"], false),
        // files.el's save-buffer on a visit: the first save backs the
        // file up to bk~ and sets `buffer-backed-up'; the second keeps that
        // backup. The directory is under `temporary-file-directory', which
        // the default predicate exempts.
        case(&["-Q", "--batch", "--eval",
               "(let ((backup-enable-predicate #'always)) (with-temp-file \"bk\" (insert \"one\\n\")) (with-current-buffer (find-file-noselect \"bk\") (insert \"two\\n\") (save-buffer) (insert \"three\\n\") (save-buffer) (princ (list buffer-backed-up (local-variable-p 'buffer-backed-up) (with-temp-buffer (insert-file-contents \"bk~\") (buffer-string))))))"], false),
        // command-line's timestamps, which kill-emacs-hook functions read.
        case(&["-Q", "--batch", "--eval", "(princ (list (consp before-init-time) (time-less-p before-init-time after-init-time)))"], false),
        // `message' to stderr in order, stdout empty.
        both(&["-Q", "--batch", "--eval", "(progn (message \"m1\") (message \"m%d\" 2))"]),
        // -l and --eval in command-line order.
        case(&["-Q", "--batch", "--eval", "(princ \"a\")", "-l", &order, "--eval", "(princ \"c\n\")"], false),
        // A batch session has no window system, and one initial frame.
        case(&["-Q", "--batch", "--eval", "(princ (list noninteractive window-system initial-window-system (length (frame-list)) (display-graphic-p)))"], false),
        // Without -Q: still batch, still no init file.
        case(&["--batch", "--eval", "(princ (list noninteractive init-file-user user-init-file (featurep 't-init)))"], false),
        case(&["-q", "--batch", "--eval", "(princ (list noninteractive init-file-user (featurep 't-init)))"], false),
        // kill-emacs's status, taken modulo 256 by the host, and no argument.
        case(&["-Q", "--batch", "--eval", "(kill-emacs 300)"], false),
        case(&["-Q", "--batch", "--eval", "(kill-emacs)"], false),
        // Raw bytes to stdout as GNU writes them: a unibyte string's byte
        // as its raw-byte character, in that character's internal form.
        case(&["-Q", "--batch", "--eval", "(progn (prin1 \"caf\\303\\251\") (princ \"caf\\303\\251\") (print (list \"\\377\")) (princ (list \"\\303\")))"], false),
        case(&["-Q", "--batch", "--eval", "(let ((print-escape-nonascii t)) (prin1 \"\\303\") (princ \"\\303\"))"], false),
        // An error in a loaded file reports and exits 255.
        case(&["-Q", "--batch", "-l", &bad], true),
    ]
}

/// BINARY with ARGS in DIR, its HOME; a Romacs session from a world (DIR's
/// cache's, else its installation's), or from source without WORLD.
fn run(binary: &str, dir: &Path, args: &[String], world: bool) -> (Option<i32>, String, String) {
    let mut command = Command::new(binary);
    command.args(args).current_dir(dir)
        .env("HOME", dir).env("XDG_CONFIG_HOME", dir.join("config")).env("XDG_CACHE_HOME", dir.join("cache"))
        .env("XDG_DATA_HOME", dir.join("data")).env("XDG_STATE_HOME", dir.join("state"));
    if !world { command.env("ROMACS_WORLD", "off"); }
    let output = command.output().unwrap();
    // Output that is not UTF-8 (raw bytes) compares byte for byte.
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap_or_else(|e| format!("{:?}", e.into_bytes()));
    (output.status.code(), text(output.stdout), text(output.stderr))
}

/// An init file named with `--init-file` that does not exist is an error
/// naming it, never a session that silently runs without it.
#[test]
fn a_missing_explicit_init_file_is_an_error() {
    use std::io::Write;
    let romacs = env!("CARGO_BIN_EXE_romacs-vm-gui");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::temp_dir().join(format!("romacs-batch-missing-init-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let missing = dir.join("missing-init.el");
    let mut child = Command::new(romacs)
        .arg("--batch").arg(root.join("lisp")).arg("--init-file").arg(&missing)
        .env("HOME", &dir).env("XDG_CONFIG_HOME", &dir).env("ROMACS_LISP_DIR", root.join("lisp"))
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"(boundp 'user-init-file)").unwrap();
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{}{stderr}", String::from_utf8_lossy(&output.stdout));
    assert!(stderr.contains(&missing.display().to_string()), "{stderr}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A file of Romacs's Lisp that signals while a `--batch DIR` workspace is
/// set up fails the run, naming the file and its line, though a session
/// goes on past it: DIR's own file, whatever DIR is named.
#[test]
fn a_batch_workspace_fails_on_a_lisp_file_that_signals() {
    use std::io::Write;
    let romacs = env!("CARGO_BIN_EXE_romacs-vm-gui");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::temp_dir().join(format!("romacs-batch-broken-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let lisp = dir.join("sources");
    std::fs::create_dir_all(&lisp).unwrap();
    for entry in std::fs::read_dir(root.join("lisp")).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), lisp.join(entry.file_name())).unwrap();
    }
    std::os::unix::fs::symlink(root.join("etc"), dir.join("etc")).unwrap();
    let dired = std::fs::read_to_string(root.join("lisp/romacs-dired.el")).unwrap() + "\n(error \"broken on purpose\")\n";
    std::fs::remove_file(lisp.join("romacs-dired.el")).unwrap();
    std::fs::write(lisp.join("romacs-dired.el"), dired).unwrap();
    let mut child = Command::new(romacs)
        .arg("--batch").arg(&lisp)
        .env("HOME", &dir).env("XDG_CONFIG_HOME", &dir).env("ROMACS_LISP_DIR", &lisp)
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"42").unwrap();
    let output = child.wait_with_output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(!output.status.success() && !stdout.contains("42"), "{stdout}{stderr}");
    // The run's own error, its last line: the noted error, not only the
    // loader's line as it noted it.
    let last = stderr.lines().last().unwrap_or_default();
    assert!(last.contains("sources/romacs-dired.el: line ") && last.contains("broken on purpose"), "{stderr}");
}

/// A batch program writes no settings, as a session writes none (lisp/cus-edit.el,
/// lisp/novice.el): `disable-command' creates no ~/.emacs, and with an init named,
/// neither GNU writer touches it or makes a custom.el.
#[test]
fn batch_writers_leave_the_init_alone() {
    let romacs = installed::romacs();
    let dir = std::env::temp_dir().join(format!("romacs-batch-init-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let init = dir.join("init.el");
    std::fs::write(&init, INIT).unwrap();
    let program = format!("(progn (disable-command 'forward-word)
        (setq user-init-file {:?} user-emacs-directory {:?})
        (customize-save-variable 'kill-ring-max 123)
        (disable-command 'backward-word))", init.display().to_string(), format!("{}/", dir.display()));
    let args = ["-Q", "--batch", "--eval", &program].map(str::to_owned);
    let (status, stdout, stderr) = run(romacs, &dir, &args, true);
    assert_eq!(status, Some(0), "{stdout}{stderr}");
    assert!(!dir.join(".emacs").exists(), "a batch program made ~/.emacs");
    assert_eq!(std::fs::read_to_string(&init).unwrap(), INIT);
    assert!(!dir.join("custom.el").exists(), "a batch program wrote custom.el");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A live edit to the macro alone refreshes both source callers, including
/// the one whose definition came before the macro (VM2-RESIDUAL-MACRO).
#[test]
fn a_batch_file_sees_a_late_macro_and_its_redefinition() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let file = home.join("late.el");
    std::fs::write(&file, r#";;; -*- lexical-binding: t -*-
(defun before-macro () (late-mac undefined-var))
(defmacro late-mac (x) `(quote ,x))
(defun after-macro () (late-mac undefined-var))
(prin1 (list (before-macro) (after-macro)))
(eval '(defmacro late-mac (x) (list 'quote (list 'updated x))) t)
(prin1 (list (before-macro) (after-macro)))
"#).unwrap();
    let output = Command::new(installed::romacs()).args(["--batch", "-l"]).arg(file)
        .current_dir(home).env("HOME", home).env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_CONFIG_HOME", home.join("config")).env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state")).env_remove("WAYLAND_DISPLAY").env_remove("DISPLAY")
        .env("ROMACS_DIAGNOSTICS", "1").env_remove("ROMACS_WORLD").output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains(r#""installed":true"#), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&output.stdout),
        "(undefined-var undefined-var)((updated undefined-var) (updated undefined-var))");
}

#[test]
fn batch_command_line_matches_pinned_gnu() {
    let gnu = std::env::var("ROMACS_GNU_ORACLE").expect("pinned GNU oracle");
    let romacs = env!("CARGO_BIN_EXE_romacs-vm-gui");
    let dir = std::env::temp_dir().join(format!("romacs-batch-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    std::fs::write(dir.join("lib/t-batch.el"), LIBRARY).unwrap();
    std::fs::write(dir.join("lib/t-order.el"), ORDER).unwrap();
    std::fs::write(dir.join("lib/t-bad.el"), BAD).unwrap();
    std::fs::create_dir_all(dir.join(".emacs.d")).unwrap();
    std::fs::write(dir.join(".emacs.d/init.el"), INIT).unwrap();
    world_build(&dir);
    let runs: Vec<_> = cases(&dir.join("lib")).into_iter().map(|case| {
        let (gnu, dir) = (gnu.clone(), dir.clone());
        std::thread::spawn(move || {
            let expected = run(&gnu, &dir, &case.args, true);
            let actual = run(romacs, &dir, &case.args, true);
            (case, expected, actual)
        })
    }).collect();
    let mut failures = Vec::new();
    for handle in runs {
        let (case, expected, actual) = handle.join().unwrap();
        let last = |stderr: &str| stderr.lines().last().unwrap_or("").to_owned();
        let shown = |(status, stdout, stderr): &(Option<i32>, String, String)|
            match case.compare {
                Compare::Stdout => (*status, stdout.clone(), String::new()),
                Compare::LastStderr => (*status, String::new(), last(stderr)),
                Compare::Both => (*status, stdout.clone(), stderr.clone()),
            };
        if shown(&expected) != shown(&actual) {
            failures.push(format!("{:?}\n  GNU    {:?}\n  Romacs {:?}\n  Romacs stderr {}", case.args, shown(&expected), shown(&actual), actual.2));
        }
    }
    // The GUI's world and the batch world, and the batch world's use file,
    // which only a restore makes.
    let worlds = (stored(&dir, "rwi").len(), stored(&dir, "use").len());
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(worlds, (2, 1), "the sessions restored the batch world --world-build prepared");
}

/// `--world-build` in DIR, the HOME `run` gives: the store, the GUI's world
/// and the batch world.
fn world_build(dir: &Path) {
    let output = Command::new(env!("CARGO_BIN_EXE_romacs-vm-gui")).args(["--loadup", "--world-build"]).current_dir(dir)
        .env("HOME", dir).env("XDG_CONFIG_HOME", dir.join("config")).env("XDG_CACHE_HOME", dir.join("cache"))
        .env("XDG_DATA_HOME", dir.join("data")).env("XDG_STATE_HOME", dir.join("state"))
        .env_remove("WAYLAND_DISPLAY").env_remove("DISPLAY").env_remove("ROMACS_WORLD").output().unwrap();
    assert!(output.status.success(), "--world-build: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(stored(dir, "rwi").len(), 2, "--world-build built the GUI's and the batch world");
}

/// The files of DIR's default store with SUFFIX, sorted.
fn stored(dir: &Path, suffix: &str) -> Vec<std::path::PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir.join("cache/romacs/worlds")).map(|entries| entries.flatten().map(|e| e.path())
        .filter(|path| path.extension().is_some_and(|e| e == suffix)).collect()).unwrap_or_default();
    files.sort();
    files
}

/// Startup from a HOME and directory whose parent holds more entries than a
/// listing bound: GNU asks no directory whether names fold case, so loadup
/// and startup's `abbreviate-file-name` answer as beside any other.
#[test]
fn batch_startup_beside_a_huge_directory_matches_pinned_gnu() {
    let gnu = std::env::var("ROMACS_GNU_ORACLE").expect("pinned GNU oracle");
    let romacs = installed::romacs();
    let dir = std::env::temp_dir().join(format!("romacs-batch-huge-{}", std::process::id()));
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    for index in 0..4100 {
        std::fs::write(dir.join(format!("entry-{index}")), b"").unwrap();
    }
    let args: Vec<String> = ["-Q", "--batch", "--eval",
        "(princ (format \"%S\\n\" (list (file-name-case-insensitive-p default-directory) (abbreviate-file-name default-directory) (file-name-case-insensitive-p \"../entry-7\"))))"]
        .iter().map(ToString::to_string).collect();
    let expected = run(&gnu, &home, &args, true);
    let actual = run(romacs, &home, &args, true);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!((expected.0, expected.1.as_str()), (Some(0), "(nil \"~/\" nil)\n"), "GNU {expected:?}");
    assert_eq!((actual.0, actual.1.as_str()), (expected.0, expected.1.as_str()), "Romacs stderr {}", actual.2);
}

/// With ROMACS_WORLD=off, and in a fresh HOME, a batch session boots the
/// chain from source, as one does whenever its world cannot be had, and
/// makes no store: nothing is built for a HOME no Romacs ran in.
#[test]
fn batch_without_worlds_boots_from_source_as_pinned_gnu_does() {
    let gnu = std::env::var("ROMACS_GNU_ORACLE").expect("pinned GNU oracle");
    let romacs = env!("CARGO_BIN_EXE_romacs-vm-gui");
    let args: Vec<String> = ["-Q", "--batch", "--eval", "(progn (princ (list noninteractive window-system (length command-line-args))) (kill-emacs 4))"]
        .iter().map(ToString::to_string).collect();
    for world in [false, true] {
        let dir = std::env::temp_dir().join(format!("romacs-batch-source-{}-{world}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let expected = run(&gnu, &dir, &args, world);
        let actual = run(romacs, &dir, &args, world);
        let store = dir.join("cache/romacs/worlds").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((actual.0, actual.1), (expected.0, expected.1), "worlds {world}: Romacs stderr {}", actual.2);
        assert!(!store, "a session (worlds {world}) made a store");
    }
}

/// In a store that exists, a session without its world boots from source
/// while a builder prepares it, and the next restores it: one world for
/// every locale, which holds none (the startup steps run after restore),
/// so sessions alternating LANG=C and C.UTF-8 all restore it once built,
/// rebuilding nothing, and answer as pinned GNU does.
#[test]
fn batch_prepares_one_world_for_every_locale_in_an_existing_store() {
    let gnu = std::env::var("ROMACS_GNU_ORACLE").expect("pinned GNU oracle");
    let romacs = env!("CARGO_BIN_EXE_romacs-vm-gui");
    let dir = std::env::temp_dir().join(format!("romacs-batch-locales-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("cache/romacs")).unwrap();
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(dir.join("cache/romacs/worlds")).unwrap();
    let form = "(princ (list noninteractive current-language-environment locale-coding-system (terminal-coding-system)))";
    let session = |binary: &str, lang: &str| {
        let output = Command::new(binary).args(["-Q", "--batch", "--eval", form]).current_dir(&dir)
            .env("HOME", &dir).env("XDG_CONFIG_HOME", dir.join("config")).env("XDG_CACHE_HOME", dir.join("cache"))
            .env("LANG", lang).env_remove("LC_ALL").env_remove("LC_CTYPE").env_remove("LC_MESSAGES").env_remove("ROMACS_WORLD")
            .output().unwrap();
        (output.status.code(), String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
    };
    // A builder publishes the image, then its manifest.
    let built = |count: usize| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
        while stored(&dir, "rwi").iter().filter(|image| image.with_extension("json").is_file()).count() < count {
            assert!(std::time::Instant::now() < deadline, "no world {count} after 600 s");
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    };
    let mut failures = Vec::new();
    let mut check = |lang: &str| {
        let (expected, actual) = (session(&gnu, lang), session(romacs, lang));
        if (expected.0, &expected.1) != (actual.0, &actual.1) {
            failures.push(format!("LANG={lang}: GNU {expected:?}, Romacs {actual:?}"));
        }
    };
    check("C.UTF-8");
    built(1);
    assert!(stored(&dir, "use").is_empty(), "a session restored a world it had to build");
    let images: Vec<_> = stored(&dir, "rwi").iter().map(|image| std::fs::metadata(image).unwrap().modified().unwrap()).collect();
    for lang in ["C", "C.UTF-8", "C", "C.UTF-8"] { check(lang); }
    let again: Vec<_> = stored(&dir, "rwi").iter().map(|image| std::fs::metadata(image).unwrap().modified().unwrap()).collect();
    let used = stored(&dir, "use").len();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!((used, again.len(), again == images), (1, 1, true), "every locale restored the one world, none rebuilt");
}

/// The processors this process may run on, from /proc/self/status.
#[cfg(target_os = "linux")]
fn allowed_cpus() -> Vec<u32> {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    cpu_list(status.lines().find_map(|line| line.strip_prefix("Cpus_allowed_list:")).unwrap())
}

/// The processors a list such as `0-7,16-23` names.
#[cfg(target_os = "linux")]
fn cpu_list(list: &str) -> Vec<u32> {
    list.trim().split(',').flat_map(|range| {
        let (low, high) = range.split_once('-').unwrap_or((range, range));
        low.parse().unwrap()..=high.parse().unwrap()
    }).collect()
}

/// The processor count is a per-process fact, as GNU's `num-processors'
/// asks it at each call: a batch world built under one CPU affinity is
/// restored under another, in either direction and under an OpenMP
/// limit, and the restored session answers with its own count, as do
/// the startup-delayed defaults computed from it. Each session's count is
/// checked against the affinity it reports it ran with, which something
/// outside may have set over the test's own (a CPU split that re-pins a
/// build slice): then the build's and the restore's may be one affinity,
/// and the test says so.
// Linux's: world images are written from the world arena, which macOS does not have (src/world/arena.rs).
#[cfg(target_os = "linux")]
#[test]
fn a_batch_world_restores_under_another_processor_affinity() {
    let romacs = env!("CARGO_BIN_EXE_romacs-vm-gui");
    let cpus = allowed_cpus();
    let wide: Vec<String> = cpus.iter().take(8).map(u32::to_string).collect();
    let narrow = wide[..wide.len() / 2].to_vec();
    assert!(!narrow.is_empty(), "two processors needed: {cpus:?}");
    // Its counts and compile command, then the affinity its evaluating
    // thread ran with, which `num-processors' asks.
    let form = "(princ (format \"%d %d %S %s\" (num-processors) (num-processors 'current) compile-command \
                (with-temp-buffer (insert-file-contents \"/proc/thread-self/status\") \
                  (re-search-forward \"^Cpus_allowed_list:[ \\t]*\\\\(.*\\\\)$\") (match-string 1))))";
    // The default query honours OMP_NUM_THREADS; `current' is the affinity's.
    let expected = |default: usize, current: usize| format!("{default} {current} \"make -k -j{} \"", (2 * default).div_ceil(3));
    // An answer, and the count of the affinity the session ran with.
    let answered = |output: &str| -> (String, usize) {
        let (answer, list) = output.rsplit_once(' ').unwrap_or_else(|| panic!("no affinity in {output:?}"));
        (answer.to_owned(), cpu_list(list).len())
    };
    let session = |dir: &Path, cpus: &[String], omp: Option<&str>| {
        let mut command = Command::new("taskset");
        command.args(["-c", &cpus.join(","), romacs, "-Q", "--batch", "--eval", form]).current_dir(dir)
            .env("HOME", dir).env("XDG_CONFIG_HOME", dir.join("config")).env("XDG_CACHE_HOME", dir.join("cache"))
            .env_remove("ROMACS_WORLD").env_remove("OMP_THREAD_LIMIT").env_remove("OMP_NUM_THREADS");
        if let Some(omp) = omp { command.env("OMP_NUM_THREADS", omp); }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    // A session's answer and affinity count, its default count being
    // DEFAULT of that affinity's. Something outside that re-pins it while it
    // starts (after `compile-command' is set, before it reports) leaves it
    // answering for two affinities: then it runs again, up to three times.
    // Under the test's own affinity a wrong answer is final.
    let settled = |dir: &Path, cpus: &[String], omp: Option<&str>, default: &dyn Fn(usize) -> usize| {
        let mut attempt = 1;
        loop {
            let (answer, count) = answered(&session(dir, cpus, omp));
            if answer == expected(default(count), count) || count == cpus.len() || attempt == 3 {
                return (answer, count);
            }
            eprintln!("re-pinned while it started ({count} processors, not {}): again", cpus.len());
            attempt += 1;
        }
    };
    // A builder publishes the image, then its manifest.
    let built = |dir: &Path| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
        while stored(dir, "rwi").iter().filter(|image| image.with_extension("json").is_file()).count() < 1 {
            assert!(std::time::Instant::now() < deadline, "no world after 600 s");
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    };
    let modified = |path: &Path| std::fs::metadata(path).unwrap().modified().unwrap();
    for (build, restore) in [(&narrow, &wide), (&wide, &narrow)] {
        let dir = std::env::temp_dir().join(format!("romacs-batch-cpus-{}-{}", std::process::id(), build.len()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(store.recursive(true), 0o700);
        store.create(dir.join("cache/romacs/worlds")).unwrap();
        // Booted from source, its builder (under the same affinity) prepares the world.
        let (answer, built_on) = settled(&dir, build, None, &|count| count);
        assert_eq!(answer, expected(built_on, built_on), "from source on {build:?}");
        built(&dir);
        let image = stored(&dir, "rwi");
        let built_at = modified(&image[0]);
        for omp in [None, Some("1")] {
            let before = std::time::SystemTime::now();
            let (answer, restored_on) = settled(&dir, restore, omp, &|count| omp.map_or(count, |_| 1));
            let used = stored(&dir, "use");
            assert!(used.len() == 1 && modified(&used[0]) >= before, "built on {build:?}, not restored on {restore:?} (OMP {omp:?}): {used:?}");
            assert_eq!(answer, expected(omp.map_or(restored_on, |_| 1), restored_on), "restored on {restore:?}, OMP {omp:?}");
            if restored_on == built_on && omp.is_none() {
                eprintln!("built and restored on {built_on} processors: something outside set both affinities");
            }
        }
        assert_eq!((stored(&dir, "rwi"), modified(&image[0])), (image, built_at), "the world was not rebuilt");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A process with no world to restore, as the ERT runner starts them, is no
/// builder: nothing it allocates becomes an image, so it times its collections
/// (`arena::heap_is_image`) as a session does.
#[test]
fn a_process_booted_from_source_times_its_collections() {
    let dir = std::env::temp_dir().join(format!("romacs-batch-from-source-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let args: Vec<String> = ["-Q", "--batch", "--eval", "(progn (garbage-collect) (princ (list (> gc-elapsed 0.0))))"]
        .iter().map(ToString::to_string).collect();
    let (status, stdout, stderr) = run(env!("CARGO_BIN_EXE_romacs-vm-gui"), &dir, &args, false);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!((status, stdout.as_str()), (Some(0), "(t)"), "{stderr}");
}

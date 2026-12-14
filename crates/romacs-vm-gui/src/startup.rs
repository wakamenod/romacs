//! Launch: VM2's own workspace by default; `--loadup` runs the GNU-loadup
//! chain the batch package runner preloads (lisp/session/romacs-loadup-bootstrap.el),
//! with romacs stand-ins only where GNU's own command did not load, and
//! `--gnu-lisp` runs GNU's loadup.el alone. All visible results come from this VM.
use romacs_vm::Vm;
use crate::lisp_layout;
use crate::lisp_layout::own_lisp;

/// How the GUI starts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Launch {
    /// `--loadup`: the batch package runner's GNU-loadup chain
    /// ([`drive_loadup`]), the bundled packages' autoloads, the interactive
    /// session (lisp/session/romacs-gui-loadup.el), Romacs's completion defaults
    /// (lisp/completion/romacs-completion-defaults.el), then a romacs stand-in for each
    /// journey key whose GNU command the chain did not define, then the Rum
    /// workspace. Not the default: see main.rs.
    Loadup,
    /// `--gnu-lisp`: GNU's `loadup.el` and nothing romacs adds: no stand-ins,
    /// no Rum faces, no workspace. Shows what GNU's Lisp alone gives today.
    /// The boot ends before `normal-top-level`; the session then takes GNU's
    /// own steps of it before the command line ([`GNU_SESSION_STEPS`]), under
    /// its own HOME and locale, and none of `command-line`.
    GnuOnly,
    /// Default (also `--no-gnu-lisp`): VM2's own workspace with no GNU Lisp
    /// and every stand-in.
    Workspace,
}

/// Every romacs stand-in: (key, GNU's command for it in GNU's global map,
/// romacs's command). After loadup, a key gets GNU's command only if loadup
/// DEFINED it (it was unbound, or bound to something else, before loadup ran
/// GNU's files); otherwise the romacs command, which names itself
/// `romacs-...` in every command reply so it can never read as GNU's.
pub const STAND_INS: [(&str, &str, &str); 13] = [
    ("[14]", "next-line", "romacs-gui-next-line"),
    ("[down]", "next-line", "romacs-gui-next-line"),
    ("[16]", "previous-line", "romacs-gui-previous-line"),
    ("[up]", "previous-line", "romacs-gui-previous-line"),
    ("[24 50]", "split-window-below", "romacs-gui-split-below"),
    ("[24 51]", "split-window-right", "romacs-gui-split-right"),
    ("[24 48]", "delete-window", "romacs-gui-delete-window"),
    ("[24 49]", "delete-other-windows", "romacs-gui-delete-other-windows"),
    ("[24 111]", "other-window", "romacs-gui-other-window"),
    ("[24 3]", "save-buffers-kill-terminal", "romacs-gui-quit"),
    ("[24 5]", "eval-last-sexp", "romacs-gui-eval-last-sexp"),
    ("[21]", "universal-argument", "romacs-universal-argument"),
    // GNU binds C-x C-s to save-buffer in ctl-x-map (files.el:9323); GNU's
    // files.el does not load yet, so this is romacs-gui-save-buffer over the
    // C `write-region' (startup.el).
    ("[24 19]", "save-buffer", "romacs-gui-save-buffer"),
];

/// Files named on the command line (`romacs FILE...`, the desktop entry's
/// `%F`), visited in order once the workspace exists; the last one is shown.
static FILES: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Queue FILE for [`visit_queued`]. Relative names stay relative: the
/// evaluator expands them against the current buffer's `default-directory`,
/// which starts as the process directory, where `romacs FILE` was typed.
pub fn visit_at_startup(file: &str) {
    FILES.lock().unwrap().push(file.into());
}

/// Take every file [`visit_at_startup`] queued, leaving the queue empty.
fn take_queued() -> Vec<std::path::PathBuf> {
    std::mem::take(&mut *FILES.lock().unwrap())
}

/// Visit FILES in order into the selected window with
/// `romacs-gui-visit-file` (startup.el). A file the evaluator refuses
/// (VM2-FILEIO1: not UTF-8, CRLF, ...) is reported in `*romacs visit errors*`
/// and the session continues; a missing file becomes an empty buffer visiting
/// it, as GNU's find-file does.
pub fn visit_files(vm: &mut Vm, files: &[std::path::PathBuf]) -> Result<(), String> {
    visit_each(vm, files, true)
}

/// [`visit_files`] as startup.el's `process-file-arg` visits, for
/// --loadup: each buffer goes onto `romacs-gui-displayable-buffers` and
/// becomes current, and `romacs-gui-loadup-command-line-1` shows them.
fn visit_startup_files(vm: &mut Vm, files: &[std::path::PathBuf]) -> Result<(), String> {
    visit_each(vm, files, false)
}

/// Visit FILES with their `+LINE[:COLUMN]` positions: into the selected
/// window when SELECT, by their true names, else with
/// `romacs-gui-visit-file-noselect`, which expands each name as GNU's
/// `process-file-arg' does and leaves the true name to `find-file-noselect'.
fn visit_each(vm: &mut Vm, files: &[std::path::PathBuf], select: bool) -> Result<(), String> {
    let mut position = None;
    let mut literal = false;
    let mut files = files.iter();
    while let Some(file) = files.next() {
        if !literal {
            if file == std::path::Path::new("--") {
                literal = true;
                continue;
            }
            if let Some(option) = file.to_str().and_then(StartupOption::parse) {
                let value = files.next().and_then(|v| v.to_str()).ok_or_else(|| format!("{} needs a UTF-8 argument", file.display()))?;
                vm.eval_source(&option.form(value)?)?;
                continue;
            }
            if let Some(value) = file.to_str().and_then(|s| s.strip_prefix('+')) {
                let parsed = value.split_once(':').map_or_else(
                    || parse_position_number(value).map(|line| (line, 0)),
                    |(line, column)| parse_position_number(line).zip(parse_position_number(column)),
                );
                if parsed.is_some() {
                    position = parsed;
                    continue;
                }
            }
        }
        if !select {
            let file = if file.is_absolute() { file.clone() } else { std::env::current_dir().map_err(|e| e.to_string())?.join(file) };
            let path = file.to_str().ok_or_else(|| format!("{}: file name is not UTF-8", file.display()))?;
            vm.eval_source(&format!("(romacs-gui-visit-file-noselect {})", lisp_string(path)))?;
            visit_position(vm, position.take(), false)?;
            continue;
        }
        let normalized = file.canonicalize().or_else(|_| {
            let absolute = if file.is_absolute() { file.clone() } else { std::env::current_dir()?.join(file) };
            Ok::<_, std::io::Error>(absolute.parent().and_then(|p| p.canonicalize().ok())
                .zip(absolute.file_name()).map(|(p, n)| p.join(n)).unwrap_or(absolute))
        }).map_err(|e| e.to_string())?;
        let file = &normalized;
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty()).unwrap_or_else(|| file.to_string_lossy().into_owned());
        let path = file.to_str().ok_or_else(|| format!("{}: file name is not UTF-8", file.display()))?;
        vm.eval_source(&format!("(romacs-gui-visit-file {} {})", lisp_string(path), lisp_string(&name)))?;
        visit_position(vm, position.take(), true)?;
    }
    Ok(())
}

/// The command-line options startup.el `command-line-1' runs in order
/// with the file arguments (startup.el:2830-2905): `-l FILE', `-f
/// FUNCTION' and `--eval EXPRESSION', in their GNU spellings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupOption { Load, Funcall, Eval, Restore }

impl StartupOption {
    pub fn parse(arg: &str) -> Option<Self> {
        match arg {
            "-l" | "-load" | "--load" => Some(Self::Load),
            "-f" | "-funcall" | "--funcall" | "-e" => Some(Self::Funcall),
            "-eval" | "--eval" | "-execute" | "--execute" => Some(Self::Eval),
            "--restore" => Some(Self::Restore),
            _ => None,
        }
    }

    /// The form `command-line-1' evaluates for this option with VALUE:
    /// `-l' loads the true name of FILE in the directory Romacs started in
    /// when it is a regular file there, else lets `load' search
    /// `load-path'; `-f' runs
    /// a command as a command; `--eval' evaluates the expression its text
    /// starts with.
    fn form(self, value: &str) -> Result<String, String> {
        let text = lisp_string(value);
        Ok(match self {
            Self::Load => {
                let here = std::env::current_dir().map_err(|e| e.to_string())?.join(value);
                let file = match here.canonicalize() {
                    Ok(truename) if truename.is_file() => lisp_string(truename.to_str().ok_or("startup file name is not UTF-8")?),
                    _ => text,
                };
                format!("(load {file} nil t)")
            }
            // Both say the startup screen is not wanted.
            Self::Funcall => format!("(let ((f (intern {text}))) (setq inhibit-startup-screen t) (if (commandp f) (command-execute f) (funcall f)))"),
            // GNU's check for text after the expression matches anywhere
            // (startup.el:2877), so any is ignored.
            Self::Eval => format!("(progn (setq inhibit-startup-screen t) (eval (car (read-from-string {text})) t))"),
            // A session image (lisp/session/warm-restart.el), restored over what the
            // init made. A failure is reported and keeps the image; it never
            // ends the startup.
            Self::Restore => format!("(progn (setq inhibit-startup-screen t)
               (condition-case err (warm-restart-restore-image (expand-file-name {text} command-line-default-directory) t)
                 (error (message \"Session restore failed: %s; the image stays at %s\" (error-message-string err) {text}))))"),
        })
    }
}

/// Point to a `+LINE[:COLUMN]' POSITION in the visited buffer, and the
/// selected window's point with it when SELECT.
fn visit_position(vm: &mut Vm, position: Option<(u64, u64)>, select: bool) -> Result<(), String> {
    let Some((line, column)) = position else { return Ok(()) };
    if line > 0 {
        vm.eval_source(&format!("(goto-char (point-min)) (forward-line {})", line - 1))?;
    }
    if column > 0 { visit_column(vm, column - 1)?; }
    if select { vm.eval_source("(set-window-point (selected-window) (point))")?; }
    Ok(())
}

fn parse_position_number(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) { return None; }
    value.parse().ok()
}

/// startup.el's `(move-to-column (1- column))' for `+LINE:COLUMN', whose
/// columns count as current-column's do (width_rule.rs).
fn visit_column(vm: &mut Vm, target: u64) -> Result<(), String> {
    vm.eval_source(&format!("(move-to-column {target})"))?;
    Ok(())
}

/// Which command each stand-in key ended up with.
#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    pub key: &'static str,
    pub gnu: &'static str,
    /// True: GNU's command, defined by GNU's Lisp during loadup.
    pub gnu_defined: bool,
}

/// What the launch did, for the status line and the log.
#[derive(Debug)]
pub struct Started {
    pub launch: Launch,
    pub loadup: Option<crate::loadup::Loadup>,
    pub bindings: Vec<Binding>,
    /// True when loadup replaced `mode-line-format`'s buffer.c default "%-",
    /// with nil or any other value, which is left alone; false when the
    /// workspace shows the labelled [`STAND_IN_MODE_LINE`] (or, under
    /// --gnu-lisp, GNU's bare "%-").
    pub gnu_mode_line: bool,
    /// --loadup's file arguments, which [`finish_loadup`] visits once the
    /// user's init has run, where startup.el `command-line-1' visits them.
    pub files: Vec<std::path::PathBuf>,
}

impl Started {
    pub fn status(&self) -> String {
        let mut text = match &self.loadup {
            Some(l) => l.status(),
            None => "GNU Lisp not loaded (the default; --loadup runs loadup.el); every journey key is a romacs stand-in".into(),
        };
        if let Some(stop) = self.loadup.as_ref().and_then(|l| l.gnu_would_stop()) {
            text.push_str(&format!("; GNU's own dump would have stopped at {stop}"));
        }
        if self.launch != Launch::GnuOnly {
            let gnu = self.bindings.iter().filter(|b| b.gnu_defined).count();
            text.push_str(&format!("; journey keys: {gnu} GNU, {} romacs stand-in", self.bindings.len() - gnu));
        }
        text
    }
}

/// How many leaf windows, from the selected one on, in the GUI's own window
/// order: the host's paint reads it to find the selected window's snapshot.
pub const SELECTED_TAIL: &str = "(length (memq (selected-window) (romacs-gui-leaves (romacs-gui-root))))";

/// Startup's phases under the GUI's --trace-latency, one line each as they end:
/// `romacs-startup: {"phase": NAME, "at_ms": since the process began,
/// "ms": since the previous phase}`. The process began at its exec, as
/// the kernel records it; `main` is the first phase.
pub struct Phases { start: std::time::Instant, last: std::time::Instant }
thread_local! { static PHASES: std::cell::RefCell<Option<Phases>> = const { std::cell::RefCell::new(None) }; }
/// This thread's startup phases, from START; marks print only once begun
/// (the GUI begins them under --trace-latency).
pub fn begin_phases(start: std::time::Instant) { PHASES.with(|p| *p.borrow_mut() = Some(Phases::new(start))); }
/// Startup reached PHASE: timed under --trace-latency, and an event of the
/// launch screen's progress (loading.rs) whatever the trace.
pub fn mark_phase(phase: &str) {
    crate::loading::phase(phase);
    PHASES.with(|p| if let Some(p) = p.borrow_mut().as_mut() { p.mark(phase) });
}
impl Phases {
    pub fn new(start: std::time::Instant) -> Self { Self { start, last: start } }
    /// A clock of this process's exec: `main`'s now, less how long the
    /// kernel says the process has run (/proc/self/stat's start time
    /// against /proc/uptime, both in clock ticks).
    pub fn from_exec() -> Self {
        let now = std::time::Instant::now();
        let ticks = |text: &str| -> Option<f64> {
            let after = text.rsplit(") ").next()?;
            after.split(' ').nth(19)?.parse::<f64>().ok()
        };
        let running = (|| {
            let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
            let uptime: f64 = std::fs::read_to_string("/proc/uptime").ok()?.split(' ').next()?.parse().ok()?;
            let hz = romacs_vm::host::clock_ticks_per_second() as f64;
            Some(uptime - ticks(&stat)? / hz)
        })().filter(|s| *s >= 0.0 && *s < 60.0).unwrap_or(0.0);
        let start = now.checked_sub(std::time::Duration::from_secs_f64(running)).unwrap_or(now);
        Self { start, last: start }
    }
    /// When this clock began: the process's exec, for a thread's own phases.
    pub fn start(&self) -> std::time::Instant { self.start }
    pub fn mark(&mut self, phase: &str) {
        let now = std::time::Instant::now();
        romacs_vm::host::event_line("romacs-startup", &serde_json::json!({"phase": phase, "at_ms": (now - self.start).as_secs_f64() * 1000.0,
                                               "ms": (now - self.last).as_secs_f64() * 1000.0}));
        self.last = now;
    }
}


/// GNU's `lisp/` for this process; see [`lisp_dir_from`].
pub fn lisp_dir() -> std::path::PathBuf {
    let (dir, ignored) = lisp_dir_from(std::env::var_os("ROMACS_LISP_DIR"), romacs_vm::host::runtime_root, is_gnu_lisp);
    if let Some(ignored) = ignored {
        eprintln!("romacs: ROMACS_LISP_DIR {} holds no GNU Lisp; using {}", ignored.display(), dir.display());
    }
    dir
}

/// Whether DIR is a GNU Lisp tree: the directory loadup.el is in.
fn is_gnu_lisp(dir: &std::path::Path) -> bool {
    dir.join("loadup.el").is_file()
}

/// `ROMACS_LISP_DIR` when IS_GNU_LISP says it holds GNU's Lisp, else the
/// runtime tree's `lisp/` (`romacs_vm::host::runtime_root`), with the
/// override it ignored: one left from another build's layout (a tree
/// that layout had, gone) must not end the start.
fn lisp_dir_from(lisp_dir: Option<std::ffi::OsString>, runtime_root: impl FnOnce() -> std::path::PathBuf,
                 is_gnu_lisp: impl Fn(&std::path::Path) -> bool) -> (std::path::PathBuf, Option<std::path::PathBuf>) {
    match lisp_dir.map(std::path::PathBuf::from) {
        Some(dir) if is_gnu_lisp(&dir) => (dir, None),
        other => (runtime_root().join("lisp"), other),
    }
}

/// Romacs's per-user cache, `$XDG_CACHE_HOME/romacs`, or `~/.cache/romacs`
/// (the XDG base directory default), from GET: where worlds and the icon
/// font file go. None without an absolute directory to put it in; a
/// relative `XDG_CACHE_HOME` is invalid and ignored.
#[must_use]
pub fn cache_dir(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    let cache = get("XDG_CACHE_HOME").map(std::path::PathBuf::from).filter(|p| p.is_absolute())
        .or_else(|| get("HOME").map(std::path::PathBuf::from).filter(|p| p.is_absolute()).map(|h| h.join(".cache")))?;
    Some(cache.join("romacs"))
}

/// The runtime tree around the Lisp directory `dir` (`<root>/lisp`): the
/// checkout or an installed `share/romacs`, which lisp/bundled.json's paths
/// are relative to.
#[must_use]
pub fn runtime_of(dir: &std::path::Path) -> Option<&std::path::Path> {
    dir.parent()
}

fn sorted_subdirectories(dir: &std::path::Path) -> Result<Vec<std::path::PathBuf>, String> {
    let mut children = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| e.to_string())?.path();
        if entry.is_dir() {
            children.push(entry);
        }
    }
    children.sort();
    Ok(children)
}

/// The GNU-loadup chain `--loadup` shares with the batch package runner,
/// beside the GNU Lisp directory `dir`.
pub fn loadup_bootstrap(dir: &std::path::Path) -> std::path::PathBuf {
    runtime_of(dir).unwrap_or(dir).join("lisp/session/romacs-loadup-bootstrap.el")
}

/// `--loadup`'s GNU Lisp (and `--loadup-report`'s): the batch package
/// runner's chain, one file for both, on the path that runner gives it:
/// GNU's installed load-path, then the bundled Lisp the chain's own Romacs
/// layers come from.
pub fn drive_loadup(vm: &mut Vm, dir: &std::path::Path) -> Result<crate::loadup::Loadup, String> {
    let dir = &dir.canonicalize().map_err(|e| format!("GNU lisp directory {}: {e}", dir.display()))?;
    let path: Vec<_> = crate::loadup::installed_load_path(dir)?.into_iter().chain(bundled_load_path(dir)?).collect();
    // GNU preloads in batch (`temacs --batch -l loadup`), and so does the
    // batch runner: files.el, startup.el and others decide by
    // `noninteractive' while they load.  The interactive session begins
    // after the chain (lisp/session/romacs-gui-loadup.el).
    vm.eval_source("(setq noninteractive t)")?;
    let loadup = crate::loadup::drive_bootstrap(vm, &loadup_bootstrap(dir), &path)?;
    // A file of the chain that signalled, which the chain goes on past
    // where GNU's dump would stop, is noted as one of Romacs's Lisp is.
    for failure in chain_failures(vm, &loadup, &path) {
        note_lisp_error(vm, &failure)?;
    }
    Ok(loadup)
}

/// LOADUP's failures in the loader's words (`FILE: line N form K:
/// MESSAGE`), in the order they ran, a form's load sites before the form:
/// each site that signalled, at its file as SEARCH resolves it and the
/// form the loader recorded failing there, and each top-level form of the
/// chain that did, at that form.
fn chain_failures(vm: &mut Vm, loadup: &crate::loadup::Loadup, search: &[std::path::PathBuf]) -> Vec<String> {
    use crate::loadup::Outcome;
    let mut failures = vec![];
    for row in &loadup.rows {
        let Outcome::Partial { failed, line, error, .. } = &row.outcome else { continue };
        let message = site_message(vm, row.site.index).unwrap_or_else(|| error.clone());
        // Line 0: no form of the file failed (its after-load hooks did, say),
        // so the place is the site's call in the bootstrap.
        let place = if *line == 0 {
            placed(&message, &loadup.loadup, row.site.line, row.site.form + 1)
        } else {
            let file = crate::loadup::resolve(search, &row.site.name).unwrap_or_else(|| row.site.name.clone().into());
            placed(&message, &file, *line, *failed)
        };
        failures.push((row.site.form, place));
    }
    // A form's own failure: the error that escaped it, after its first line,
    // as the loader says a form's (which preloaded file it loads, here).
    failures.extend(loadup.form_failures.iter().map(|f| {
        let head = f.source.trim().lines().next().unwrap_or_default();
        (f.form, placed(&format!("{head}: {}", f.error), &loadup.loadup, f.line, f.form + 1))
    }));
    failures.sort_by_key(|(form, _)| *form);
    failures.into_iter().map(|(_, failure)| failure).collect()
}

/// MESSAGE placed at FILE, LINE and FORM in the loader's words, which
/// [`lisp_error_fields`] reads back: the place is the drive's data, never
/// one the message's text names.
fn placed(message: &str, file: &std::path::Path, line: usize, form: usize) -> String {
    format!("{}: line {line} form {form}: {message}", file.display())
}

/// What the condition the chain's load site SITE signalled says
/// (`error-message-string'), when the drive's wrapper logged one
/// (`romacs-loadup--log', src/loadup.rs) and it can be read.
fn site_message(vm: &mut Vm, site: usize) -> Option<String> {
    let message = vm.eval_source(&format!(
        "(let ((e (cdr (assq {site} romacs-loadup--log)))) (and (eq (car-safe e) 'error) (error-message-string (cdr e))))"
    )).ok()?;
    if message == romacs_vm::Fixed::NIL {
        return None;
    }
    message.bytes().ok().map(|bytes| String::from_utf8_lossy(bytes).into_owned())
}

/// Romacs's own directories of the Lisp tree `dir`, on top of GNU's: its
/// subsystem directories, in lisp/bundled.json's order, then each package
/// in lisp/packages/. No name in them is another library's, so they follow GNU's load-path without shadowing it.
pub fn bundled_load_path(dir: &std::path::Path) -> Result<Vec<std::path::PathBuf>, String> {
    // The layout names directories of the tree it lies in.
    let own = own_lisp(dir);
    let layout = lisp_layout::layout(&own)?;
    let mut path: Vec<_> = layout.directories.iter().map(|name| own.join(name)).filter(|p| p.is_dir()).collect();
    let packages = own.join(&layout.packages);
    if packages.is_dir() {
        path.extend(sorted_subdirectories(&packages)?);
    }
    Ok(path)
}

/// The library that defines the bundled packages' autoloads as it loads, by
/// scanning their directories, beside the GNU Lisp directory `dir`, when present.
pub fn bundled_autoloads(dir: &std::path::Path) -> Result<Option<std::path::PathBuf>, String> {
    let file = lisp_layout::bundled_layout(&own_lisp(dir))?["autoloads"].as_str().ok_or("lisp/bundled.json: no autoloads path")?.to_owned();
    Ok(runtime_of(dir).map(|runtime| runtime.join(file)).filter(|path| path.is_file()))
}

/// The session's load-path: `dir`, its GNU subdirectories sorted (GNU's
/// `term/` among them), then [`bundled_load_path`]. The VM's own Lisp
/// (lisp/vm/), which the VM reads itself, stays off it.
pub fn runtime_load_path(dir: &std::path::Path) -> Result<Vec<std::path::PathBuf>, String> {
    let own = lisp_layout::own_directories(&own_lisp(dir))?;
    let mut path = vec![dir.to_path_buf()];
    path.extend(sorted_subdirectories(dir)?.into_iter()
        .filter(|p| !own.iter().any(|name| p.file_name() == Some(std::ffi::OsStr::new(name)))));
    path.extend(bundled_load_path(dir)?);
    Ok(path)
}

/// Recipe line naming the Lisp tree's subdirectory set, so deleting or
/// restoring a directory (e.g. `lisp/obsolete`) changes the world key
/// instead of reusing a world built with a stale `load-path`.
pub fn lisp_subdirs_recipe(dir: &std::path::Path) -> String {
    let root = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let mut names: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    for path in crate::loadup::installed_load_path(&root).unwrap_or_default().into_iter()
        .chain(bundled_load_path(&root).unwrap_or_default())
    {
        if let Ok(rel) = path.strip_prefix(&root) && !rel.as_os_str().is_empty() {
            names.push(rel.to_string_lossy().into_owned());
        }
    }
    names.sort();
    names.dedup();
    format!("lisp-subdirs {}", serde_json::to_string(&names).unwrap_or_default())
}

const GUI_SUPPORT: &str = "(setq romacs-gui-quit-requested nil)
(fset 'romacs-gui--window-child (symbol-function 'window-child))
(defun romacs-gui-root ()
  (let ((w (selected-window))) (while (window-parent w) (setq w (window-parent w))) w))
(defun romacs-gui-leaves (w)
  (if (window-live-p w) (list w)
    (let ((child (romacs-gui--window-child w)) (leaves nil))
      (while child
        (setq leaves (append leaves (romacs-gui-leaves child)))
        (setq child (window-next-sibling child)))
      leaves)))";

/// Snapshot, before GNU's files load, what each GNU command name meant, so
/// "loadup defined it" is decided by identity, not by `fboundp` (VM2 defines
/// some GNU names natively, and those are not GNU's Lisp).
fn snapshot_gnu_commands(vm: &mut Vm) -> Result<(), String> {
    // No mapcar: VM2's Lisp prelude is not installed yet in this order.
    let entries: Vec<String> = STAND_INS.iter()
        .map(|s| format!("(cons '{0} (and (fboundp '{0}) (symbol-function '{0})))", s.1)).collect();
    vm.eval_source(&format!("(setq romacs-gui--before-loadup (list {}))", entries.join(" ")))?;
    Ok(())
}

/// Bind every stand-in key: GNU's command where loadup defined it, else
/// romacs's. Calls the preloaded `romacs-gui--bind-journey-keys` helper when
/// present so GUI launches avoid compiling a per-key form.
fn bind_journey_keys(vm: &mut Vm, after_loadup: bool) -> Result<Vec<Binding>, String> {
    let specs: Vec<String> = STAND_INS.iter()
        .map(|&(key, gnu, romacs)| format!("({key} {gnu} {romacs})")).collect();
    let after = if after_loadup { "t" } else { "nil" };
    let bytes = vm.eval_source(&format!("(romacs-gui--bind-journey-keys '({}) {after})", specs.join(" ")))?.bytes()?.to_vec();
    if !after_loadup {
        vm.eval_source("(let ((m (current-global-map))) \
            (define-key m [24 107] 'romacs-gui-kill-buffer) (define-key m [24 6] 'find-file) \
            (define-key m [24 98] 'switch-to-buffer) (define-key m [24 100] 'dired) \
            (define-key m [27 120] 'execute-extended-command) (define-key m [134217848] 'execute-extended-command))")?;
    }
    Ok(STAND_INS.iter().enumerate().map(|(i, &(key, gnu, _))| Binding {
        key, gnu, gnu_defined: after_loadup && bytes.get(i) == Some(&b'1'),
    }).collect())
}

/// Install Rum faces, editing commands, and two real buffers in an initial
/// split, on VM2's own runtime with NO GNU Lisp (`--no-gnu-lisp`). The host
/// must set its frame geometry first. After command dispatch it should
/// inspect `romacs-gui-quit-requested`: non-nil requests host shutdown.
/// The command line (`romacs FILE...`, `-l`, `-f`, `--eval`) is kept in
/// `Started::files` for [`finish_workspace`], after the user's init.
pub fn initialize(vm: &mut Vm) -> Result<Started, String> {
    let args = take_queued();
    let started = set_up_workspace(vm, &own_lisp(&lisp_root(&lisp_dir())?), args.is_empty())?;
    Ok(Started { files: args, ..started })
}

/// The command line [`initialize`] kept, run once the user's init has, as
/// startup.el `command-line-1' runs it.
pub fn finish_workspace(vm: &mut Vm, started: &Started) -> Result<(), String> {
    visit_files(vm, &started.files)
}

/// [`initialize`] visiting FILES (`romacs FILE...`) instead of the queue.
pub fn initialize_files(vm: &mut Vm, files: &[std::path::PathBuf]) -> Result<Started, String> {
    initialize_files_from_sources(vm, files, &own_lisp(&lisp_root(&lisp_dir())?))
}

/// [`initialize_files`] with Romacs's Lisp tree ROOT, whatever it is named
/// (`--batch DIR`): Romacs's files and GNU's forms both come from it.
pub fn initialize_files_from_sources(vm: &mut Vm, files: &[std::path::PathBuf], root: &std::path::Path) -> Result<Started, String> {
    let started = set_up_workspace(vm, root, files.is_empty())?;
    visit_files(vm, files)?;
    Ok(started)
}

/// The stock look where there is no Custom, the workspace: romacs-theme.el
/// declares the `default' theme's faces as the faces' own specs. A launch
/// with Custom enables the theme itself, at the end of its chain
/// (romacs-loadup-bootstrap.el); `--gnu-lisp' shows GNU's Lisp alone.
fn declare_stock_theme(vm: &mut Vm, dir: &std::path::Path) -> Result<(), String> {
    for path in ["ui/romacs-theme.el", "../etc/themes/romacs-theme-rum.el", "../etc/themes/default-theme.el"] {
        load_lisp(vm, dir, path)?;
    }
    Ok(())
}

/// The workspace with its showcase when SHOWCASE, before any file is
/// visited: Romacs's Lisp and the GNU forms it uses, from the Lisp tree DIR.
fn set_up_workspace(vm: &mut Vm, dir: &std::path::Path, showcase: bool) -> Result<Started, String> {
    // VM2's own runtime (its Lisp-written primitives), as every GUI path installs.
    vm.install_lisp_prelude()?;
    load_lisp(vm, dir, "session/romacs-startup.el")?;
    declare_stock_theme(vm, dir)?;
    load_lisp(vm, dir, "romacs-find-file.el")?;
    load_lisp(vm, dir, "completion/romacs-buffer-switch.el")?;
    initialize_editing(vm, dir)?;
    // No GNU minibuffer.el here: the workspace's own readers.
    load_lisp(vm, dir, "completion/romacs-workspace-completion.el")?;
    initialize_coding(vm, dir)?;
    for path in WORKSPACE_LISP { load_lisp(vm, dir, path)?; }
    crate::eval_last_sexp::define(vm)?;
    let bindings = bind_journey_keys(vm, false)?;
    let started = Started { launch: Launch::Workspace, loadup: None, bindings, gnu_mode_line: false, files: vec![] };
    workspace(vm, &started, showcase)?;
    load_gui_extensions(vm, &lisp_dir())?;
    Ok(started)
}

/// Romacs's Lisp the workspace takes after its file coding, in order.
const WORKSPACE_LISP: [&str; 8] = ["romacs-dired.el", "ui/romacs-key-hint.el", "terminal/romacs-term.el", "terminal/romacs-term-events.el",
                                   "vm/process.el", "session/romacs-install-command.el", "progmodes/romacs-project.el", "romacs-fontify.el"];

/// `--loadup` and `--gnu-lisp`: run GNU's Lisp (the shared chain, or
/// loadup.el). `font` is the launch font's native `defface default` source,
/// declared before GNU's Lisp, so GNU's own `defface` leaves it, and the Rum
/// faces, alone. `--gnu-lisp`'s loadup.el drive excludes GNU's Custom and face
/// files instead (loadup.rs, deviation 2).
pub fn initialize_loadup(vm: &mut Vm, launch: Launch, font: Option<&str>) -> Result<Started, String> {
    initialize_loadup_from(vm, launch, font, &lisp_dir())
}

/// [`initialize_loadup`] with GNU's Lisp from `dir`.
pub fn initialize_loadup_from(vm: &mut Vm, launch: Launch, font: Option<&str>, dir: &std::path::Path) -> Result<Started, String> {
    let files = take_queued();
    let dir = &lisp_root(dir)?;
    let loadup = initialize_chain(vm, launch, font, dir)?;
    install_session_definitions(vm, launch, dir)?;
    let session = start_session(vm, launch, loadup, dir)?;
    open_workspace(vm, session, &files, dir)
}

/// One canonical directory for loadup and for finding the runtime around it:
/// `.` or a symlinked lisp/ must not pick a different sibling.
pub fn lisp_root(dir: &std::path::Path) -> Result<std::path::PathBuf, String> {
    romacs_vm::host::canonicalize(dir).map_err(|e| format!("GNU lisp directory {}: {e}", dir.display()))
}

/// The launch up to the end of the GNU-loadup chain and the bundled
/// packages' autoloads: what a world of this launch holds.
pub fn initialize_chain(vm: &mut Vm, launch: Launch, font: Option<&str>, dir: &std::path::Path) -> Result<crate::loadup::Loadup, String> {
    // Plain functions only, defined with VM2's own `defun` before GNU's
    // byte-run.el replaces it; the host's paint and quit checks read them.
    vm.eval_source(GUI_SUPPORT)?;
    if launch == Launch::Loadup {
        for path in CHAIN_LISP { load_lisp(vm, &own_lisp(dir), path)?; }
        crate::eval_last_sexp::define(vm)?;
    }
    if let Some(font) = font { vm.eval_source(font)?; }
    snapshot_gnu_commands(vm)?;
    let loadup = if launch == Launch::Loadup { drive_loadup(vm, dir)? } else {
        // loadup.el and GNU's subdirs.el step (done by the drive) compute
        // GNU's own load-path; the bundled Lisp follows it.
        let loadup = crate::loadup::drive(vm, dir)?;
        let bundled: Vec<String> = bundled_load_path(dir)?.iter().map(|p| lisp_string(&p.to_string_lossy())).collect();
        if !bundled.is_empty() {
            vm.eval_source(&format!("(setq load-path (append load-path (list {})))", bundled.join(" ")))?;
        }
        loadup
    };
    // The bundled packages are installed, not preloaded: their autoloads
    // come next, as `package-activate-all' runs before site and user init.
    // --gnu-lisp, like `emacs -Q', activates no packages.
    if launch == Launch::Loadup && let Some(autoloads) = bundled_autoloads(dir)? {
        vm.load_file(&autoloads).map_err(|e| format!("{}: {e}", autoloads.display()))?;
    }
    Ok(loadup)
}

/// A launch restored from its world (`world::Carry`) from the chain's end on.
pub fn resume_loadup(vm: &mut Vm, launch: Launch, loadup: crate::loadup::Loadup) -> Result<Started, String> {
    let files = take_queued();
    let dir = lisp_root(&lisp_dir())?;
    let session = start_session(vm, launch, loadup, &dir)?;
    let started = open_workspace(vm, session, &files, &dir);
    mark_phase("workspace");
    started
}

/// `--gnu-lisp`'s session steps, GNU's own forms of startup.el
/// `normal-top-level` (startup.el:584-592, 640-668), taken at session time
/// under the session's HOME and environment: the boot ends before them
/// (loadup.rs, deviation 3), and `--gnu-lisp` has no startup of Romacs's.
/// The command line is processed once, the per-user directory, Unix's
/// end-of-line mnemonics and the locale. Not the rest of `command-line`.
/// A chain that never defined GNU's startup has none of them to take.
const GNU_SESSION_STEPS: &str = r#"(when (fboundp 'normal-top-level)
  (setq command-line-processed t)
  (setq startup--xdg-config-home-emacs
        (let ((xdg-config-home (getenv-internal "XDG_CONFIG_HOME")))
          (if xdg-config-home
              (concat xdg-config-home "/emacs/")
            startup--xdg-config-default)))
  (setq user-emacs-directory
        (startup--xdg-or-homedot startup--xdg-config-home-emacs nil))
  (setq eol-mnemonic-dos "(DOS)"
        eol-mnemonic-mac "(Mac)")
  (set-locale-environment nil))"#;

/// Romacs's Lisp a `--loadup` launch takes from its runtime tree before the
/// chain, on the VM's own `defun`: the session's startup steps and its
/// install command.
const CHAIN_LISP: [&str; 2] = ["session/romacs-startup.el", "session/romacs-install-command.el"];

/// Romacs's layers after the chain that only define, in order, each group
/// where its Lisp test holds (None: always): icomplete, which its completion
/// defaults build on, and the session's command libraries.
const SESSION_DEFINITIONS: [(Option<&str>, &[&str]); 7] = [
    // GNU's icomplete, which lisp/completion/romacs-completion-defaults.el
    // requires and whose own require signals when a runtime lacks it. The
    // orderless and fzf completion styles, matched natively; styles any
    // init can name in `completion-styles', where the runtime has GNU's
    // completion.
    (Some("(require 'icomplete nil t)"), &["completion/romacs-completion-candidates.el",
                                           "completion/romacs-orderless.el", "completion/romacs-fzf.el"]),
    // The session's command log is one each interactive process starts
    // itself (`romacs-usage-log-start').
    (None, &["completion/romacs-buffer-switch.el", "ui/romacs-key-hint.el", "terminal/romacs-term.el",
             "terminal/romacs-term-events.el", "vm/process.el", "session/romacs-usage-log.el"]),
    // Compiled Lisp made ahead while the session is idle, so a first
    // `require' finds its artifact (`romacs-precompile-start').
    (Some("(fboundp 'add-hook)"), &["session/romacs-precompile.el"]),
    // Layers are child frames, which GNU's frame.el makes. Pane chrome,
    // applied to the frame once the session is on its display
    // (romacs-gui-loadup.el), and the chrome colours layers use; the
    // renderer's options (cursor appearance); a bar where
    // text goes in, a block where it does not; Romacs's menus over layers
    // (one look, motion and keyboard model); its icons, in dired and
    // ibuffer too, and each pane's header, off until
    // `romacs-pane-header-mode' is enabled.
    (Some("(fboundp 'make-frame)"), &["ui/romacs-chrome.el", "ui/romacs-effects.el", "ui/romacs-cursor.el",
                                      "ui/romacs-layer.el", "ui/romacs-popup.el", "ui/romacs-icons.el",
                                      "ui/romacs-icons-surfaces.el", "ui/romacs-pane-header.el"]),
    // Vertical completion with the minibuffer in a layer, off until
    // `romacs-complete-mode' is enabled; evaluation results in a chip after
    // the sexp, off until `romacs-eval-chip-mode' is enabled.
    (Some("(and (fboundp 'make-frame) (featurep 'minibuffer))"), &["completion/romacs-complete.el",
                                                                   "ui/romacs-eval-chip.el"]),
    // The scheduler for animations drawn in buffer text, and the startup
    // screen's logo, its first client, where the chain gave them the GNU
    // Lisp they use (simple.el, nadvice.el, timer.el).
    (Some("(and (fboundp 'buffer-disable-undo) (fboundp 'add-function) (fboundp 'run-at-time) (fboundp 'make-composed-keymap))"),
     &["ui/romacs-animate.el", "ui/romacs-landing.el"]),
    // Romacs's interactive defaults and the GNU libraries they set, which
    // [`before_init`] turns on, where the chain's tree has those libraries
    // (elec-pair, the first, standing for them; a test's scratch tree may not).
    (Some("(require 'elec-pair nil t)"), &["session/romacs-defaults.el"]),
];

/// Romacs's editing commands and the libraries they visit and fontify
/// with, among the session's definitions, so a world holds them as its
/// own: the command loop's native dispatch asks that of
/// `romacs-delete-selection-before-command` (command_loop/dispatch.rs).
const EDITING_LISP: [&str; 5] = ["romacs-find-file.el", "romacs-editing.el", "progmodes/romacs-project.el",
                                 "romacs-fontify.el", "romacs-treesit.el"];

/// Every file of Romacs's Lisp a `--loadup` launch loads from its tree but
/// the session's own (`start_session`), which a test's scratch tree stands
/// in for.
#[cfg(test)]
fn launch_lisp() -> impl Iterator<Item = &'static str> {
    CHAIN_LISP.into_iter().chain(SESSION_DEFINITIONS.into_iter().flat_map(|(_, paths)| paths.iter().copied()))
        .chain(EDITING_LISP)
}

/// Load PATH of Romacs's Lisp tree DIR ([`own_lisp`] for a launch of GNU's
/// Lisp; the tree it was given for a workspace, `--batch DIR`), as
/// `load' does: a world build records
/// what it read, so an edited file builds the world again, a source boot
/// reads the file as it is now, and `load-history' names it, as GNU's
/// preloaded files are named. A launch never runs a copy of the tree
/// compiled into this executable. A file that signals keeps what it
/// defined before the error, and the launch goes on, as the chain goes on
/// past a GNU file that signals: its error, naming the file and line, is
/// noted for [`report_lisp_errors`].
fn load_lisp(vm: &mut Vm, dir: &std::path::Path, path: &str) -> Result<(), String> {
    match vm.load_file(&dir.join(path)) {
        Ok(_) => Ok(()),
        Err(error) => note_lisp_error(vm, &error),
    }
}

/// The Lisp variable holding the errors of Romacs's Lisp this launch noted,
/// newest first: a world keeps those of its build, which each session
/// restored from it reports as its own.
const LISP_ERRORS: &str = "romacs--startup-lisp-errors";

/// The errors of Romacs's Lisp this launch noted ([`load_lisp`]), in the
/// order they happened, each as [`lisp_error_fields`] gives it: what a
/// world build tells whoever prepares it.
///
/// # Errors
///
/// The VM's error when it cannot serialize the notes.
pub fn noted_lisp_errors(vm: &mut Vm) -> Result<Vec<serde_json::Value>, String> {
    let json = vm.eval_source(&format!("(if (and (boundp '{LISP_ERRORS}) {LISP_ERRORS})
                                            (json-serialize (vconcat (reverse {LISP_ERRORS})))
                                          \"[]\")"))?;
    let errors: Vec<String> = serde_json::from_slice(json.bytes()?).map_err(|e| format!("noted Lisp errors: {e}"))?;
    Ok(errors.iter().map(String::as_str).map(lisp_error_fields).collect())
}

/// Say on stderr each error of Romacs's Lisp a restored world's build
/// noted, as a boot from source says them while it boots.
///
/// # Errors
///
/// The VM's error when it cannot read the notes.
pub fn say_noted_lisp_errors(vm: &mut Vm) -> Result<(), String> {
    for error in noted_lisp_errors(vm)? {
        eprintln!("romacs: {}", error["error"].as_str().unwrap_or_default());
    }
    Ok(())
}

/// A noted error of Romacs's Lisp as JSON: its file and line where the
/// loader's message names them (`FILE: line N form M: ...`, at the first
/// such whole delimiter, which a file's name may hold part of), and the
/// message.
#[must_use]
pub fn lisp_error_fields(error: &str) -> serde_json::Value {
    let number = |text: &str| -> Option<(u64, usize)> {
        let digits = text.chars().take_while(char::is_ascii_digit).count();
        Some((text[..digits].parse().ok()?, digits))
    };
    let place = error.match_indices(": line ").find_map(|(at, delimiter)| {
        let rest = &error[at + delimiter.len()..];
        let (line, digits) = number(rest)?;
        let form = rest[digits..].strip_prefix(" form ")?;
        let (_, digits) = number(form)?;
        form[digits..].starts_with(": ").then_some((&error[..at], line))
    });
    match place {
        Some((file, line)) => serde_json::json!({"file": file, "line": line, "error": error}),
        None => serde_json::json!({"error": error}),
    }
}

thread_local! {
    /// The first error of Romacs's Lisp this thread's startup noted.
    static FIRST_NOTED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// The first error of Romacs's Lisp the startup on this thread noted and
/// went on past ([`load_lisp`]): often the cause of a failure after it,
/// so a failed start's screen and a degraded session show it first.
#[must_use]
pub fn first_noted_lisp_error() -> Option<String> {
    FIRST_NOTED.with(|first| first.borrow().clone())
}

/// Note ERROR for [`report_lisp_errors`] (the first for
/// [`first_noted_lisp_error`]), and say it on stderr.
fn note_lisp_error(vm: &mut Vm, error: &str) -> Result<(), String> {
    eprintln!("romacs: {error}");
    FIRST_NOTED.with(|first| { first.borrow_mut().get_or_insert_with(|| error.to_owned()); });
    vm.eval_source(&format!("(progn (defvar {LISP_ERRORS} nil) (setq {LISP_ERRORS} (cons {} {LISP_ERRORS})))",
                            lisp_string(error))).map(drop)
}

/// Show each error of Romacs's Lisp this launch noted ([`load_lisp`]), once:
/// in *Messages*, in the usage log and in a warning the first frame shows,
/// as an init's error is shown, in the order they happened (the session's
/// first frame echoes the first, [`first_noted_lisp_error`]). The form
/// calls only what is defined, since
/// the Lisp that failed may be what would show it, and a way of showing
/// one that signals keeps none of the others from being shown.
///
/// # Errors
///
/// The VM's error when it cannot evaluate the report itself.
pub fn report_lisp_errors(vm: &mut Vm) -> Result<(), String> {
    vm.eval_source(&format!("(when (boundp '{LISP_ERRORS})
       (let ((errors (reverse {LISP_ERRORS})))
         (setq {LISP_ERRORS} nil)
         (while errors
           (let ((error (car errors)))
             (condition-case nil (message \"Romacs Lisp failed: %s\" error) (error nil))
             (condition-case nil
                 (when (fboundp 'romacs-usage-log-note) (romacs-usage-log-note \"lisp-error\" :error error))
               (error nil))
             (condition-case nil
                 (when (fboundp 'display-warning) (display-warning 'romacs (concat \"Romacs Lisp failed: \" error) :error))
               (error nil)))
           (setq errors (cdr errors)))))")).map(drop)
}

/// A session restored from a world: the oldest error of Romacs's Lisp its
/// build noted (the world keeps them) becomes [`first_noted_lisp_error`],
/// before any startup step of this process can fail or note its own.
///
/// # Errors
///
/// The VM's error when it cannot read the notes.
pub fn first_noted_from_world(vm: &mut Vm) -> Result<(), String> {
    let oldest = vm.eval_source(&format!("(and (boundp '{LISP_ERRORS}) (car (reverse {LISP_ERRORS})))"))?;
    if oldest != romacs_vm::Fixed::NIL {
        let oldest = String::from_utf8_lossy(oldest.bytes()?).into_owned();
        FIRST_NOTED.with(|first| { first.borrow_mut().get_or_insert(oldest); });
    }
    Ok(())
}

/// Romacs's layers after the chain that only define ([`SESSION_DEFINITIONS`]),
/// and its editing commands ([`EDITING_LISP`]). They read and set nothing of the process, so a world holds them with the
/// chain (world.rs); a source boot takes them after it. Dired is GNU's
/// dired.el here: the workspace's browser would shadow its autoloads and
/// its `defvar` of `dired-mode-map` would keep GNU's keys out.
pub fn install_session_definitions(vm: &mut Vm, launch: Launch, dir: &std::path::Path) -> Result<(), String> {
    if launch != Launch::Loadup {
        return Ok(());
    }
    for (test, paths) in SESSION_DEFINITIONS {
        let held = match test { None => true, Some(test) => vm.eval_source(test)? != romacs_vm::Fixed::NIL };
        if held {
            for path in paths { load_lisp(vm, &own_lisp(dir), path)?; }
        }
    }
    for path in EDITING_LISP { load_lisp(vm, &own_lisp(dir), path)?; }
    // A chain that stopped short leaves GNU editing functions romacs-editing.el
    // calls undefined: each comes from the GNU file in the tree that defines it.
    define_gnu_editing(vm, dir)?;
    // Preload GUI startup definitions into the world (`romacs--dumping' skips
    // running `romacs-gui-loadup-start') so restored launches skip parsing them.
    if vm.eval_source("(and (fboundp 'romacs--dumping) (romacs--dumping) (fboundp 'normal-top-level))")? != romacs_vm::Fixed::NIL {
        load_lisp(vm, &own_lisp(dir), "session/romacs-gui-loadup.el")?;
    }
    mark_phase("session-definitions");
    Ok(())
}

/// The interactive session, after the chain and
/// [`install_session_definitions`]: this process's startup steps on this
/// display, Romacs's defaults for GNU's minibuffer completion, which the
/// user's init may override, the layers that set a delayed variable or
/// enable a mode (what a world build refuses), and the journey keys, up to
/// the workspace.
pub fn start_session(vm: &mut Vm, launch: Launch, loadup: crate::loadup::Loadup, dir: &std::path::Path) -> Result<Started, String> {
    if launch == Launch::Loadup {
        vm.open_display();
        if vm.eval_source("(fboundp 'romacs-gui-loadup-start)")? == romacs_vm::Fixed::NIL {
            load_lisp(vm, &own_lisp(dir), "session/romacs-gui-loadup.el")?;
        } else {
            vm.eval_source("(romacs-gui-loadup-start)")?;
        }
        mark_phase("romacs-gui-loadup.el");
        load_lisp(vm, &own_lisp(dir), "completion/romacs-completion-defaults.el")?;
        mark_phase("romacs-completion-defaults.el");
    }
    // buffer.c's default is "%-" until bindings.el replaces it.
    let gnu_mode_line = vm.eval_source("(not (equal (default-value 'mode-line-format) \"%-\"))")? != romacs_vm::Fixed::NIL;
    if launch == Launch::GnuOnly {
        vm.eval_source(GNU_SESSION_STEPS)?;
        return Ok(Started { launch, loadup: Some(loadup), bindings: vec![], gnu_mode_line, files: vec![] });
    }
    let bindings = bind_journey_keys(vm, true)?;
    mark_phase("journey-keys");
    Ok(Started { launch, loadup: Some(loadup), bindings, gnu_mode_line, files: vec![] })
}

/// The launch after [`start_session`]: the GUI's extensions and the
/// mode line, with FILES kept for [`finish_loadup`], which visits them
/// and shows the startup screen once the user's init has run.
pub fn open_workspace(vm: &mut Vm, started: Started, files: &[std::path::PathBuf], dir: &std::path::Path) -> Result<Started, String> {
    if started.launch == Launch::GnuOnly {
        if !files.is_empty() {
            return Err("FILE arguments need romacs's visiting command, which --gnu-lisp does not install".into());
        }
        vm.eval_source(&format!(
            "(progn (set-buffer (get-buffer-create \"*scratch*\")) (erase-buffer)
                    (insert {} \"\\n\\n\" {} \"\\n\\nNo romacs stand-ins (--gnu-lisp). Close the window to quit.\\n\\n\")
                    (set-window-buffer (selected-window) (current-buffer)) (goto-char (point-max))
                    (set-window-point (selected-window) (point)))",
            lisp_string(&started.status()), lisp_string(&mode_line_note(started.gnu_mode_line)),
        ))?;
        return Ok(started);
    }
    load_gui_extensions(vm, dir)?;
    // Without bindings.el's `mode-line-format' every buffer shows the
    // labelled stand-in, which the user's init may replace; with it, a
    // visited file keeps GNU's.
    vm.eval_source(&format!("(setq romacs-gui-preserve-mode-line {})", if started.gnu_mode_line { "t" } else { "nil" }))?;
    if !started.gnu_mode_line {
        vm.eval_source(&format!("(set-default 'mode-line-format (append {STAND_IN_MODE_LINE} '(\"   Rum / VM\")))"))?;
    }
    Ok(Started { files: files.to_vec(), ..started })
}

/// startup.el `command-line's -Q (startup.el:1416): no init file, no site
/// file, no X resources, so no startup screen.  Evaluated before the
/// user's init would load, by the GUI's --loadup and the batch session.
pub const QUICK_START: &str = "(progn (setq init-file-user nil site-run-file nil inhibit-x-resources t)
  (put 'site-run-file 'standard-value '(nil)))";

/// What a session that is not -Q takes instead of [`QUICK_START`]: the
/// system's site-lisp directories before `load-path`, each with its
/// subdirs.el, as GNU's startup has them (lisp/session/romacs-site-lisp.el).
pub const SITE_LISP_START: &str = "(progn (require 'romacs-site-lisp) (romacs-site-lisp-start))";

/// A --loadup session's last steps before the user's init: -Q's settings
/// ([`QUICK_START`]) or else the site-lisp ([`SITE_LISP_START`]), then the
/// session's start of lisp/session/romacs-defaults.el:
/// its libraries' per-user files, and Romacs's interactive defaults unless
/// -Q, which keeps GNU's values; the init may override them or turn them
/// off with `romacs-defaults-mode'.
pub fn before_init(vm: &mut Vm, launch: Launch, quick: bool) -> Result<(), String> {
    if launch == Launch::Loadup {
        vm.eval_source(if quick { QUICK_START } else { SITE_LISP_START })?;
        vm.eval_source(&format!("(when (fboundp 'romacs-defaults-start) (romacs-defaults-start {}))",
                                if quick { "t" } else { "nil" }))?;
        vm.eval_source("(when (fboundp 'romacs-gui-loadup-before-init) (romacs-gui-loadup-before-init))")?;
    }
    Ok(())
}

/// The buffer --loadup shows where GNU shows its "*GNU Emacs*" startup
/// screen.  *scratch* stays GNU's: `initial-scratch-message' and whatever
/// the user's init wrote.
pub const STARTUP_SCREEN: &str = "*Romacs*";

/// --loadup's startup once the user's init has loaded, in startup.el's
/// order (lisp/session/romacs-gui-loadup.el): `command-line's end with
/// `after-init-hook', `command-line-1' visiting the file arguments,
/// resolving `initial-buffer-choice', showing the buffers and then the
/// startup screen, here [`STARTUP_SCREEN`], and `normal-top-level's
/// frame settings and startup hooks.
pub fn finish_loadup(vm: &mut Vm, started: &Started) -> Result<(), String> {
    vm.eval_source("(romacs-gui-loadup-after-init)")?;
    visit_startup_files(vm, &started.files)?;
    match vm.eval_source("(romacs-gui-loadup-command-line-1)")?.display()?.as_str() {
        "nil" => {}
        screen => startup_screen(vm, started, screen == "concise")?,
    }
    vm.eval_source("(romacs-gui-loadup-normal-top-level)")?;
    Ok(())
}

/// GNU startup.el's `display-startup-screen' (startup.el:2708): once, a
/// read-only [`STARTUP_SCREEN`] with the launch's status, shown as GNU
/// shows its screen, beside the visited buffers when CONCISE.  The screen
/// is `romacs-gui-loadup-startup-buffer's, which `romacs-landing-show'
/// brings back later.  The launch's status line goes to *Messages*.
fn startup_screen(vm: &mut Vm, started: &Started, concise: bool) -> Result<(), String> {
    let name = lisp_string(STARTUP_SCREEN);
    if vm.eval_source(&format!("(get-buffer {name})"))? != romacs_vm::Fixed::NIL {
        return Ok(());
    }
    vm.eval_source(&format!(
        "(progn
           (message \"%s\" {status})
           (romacs-gui-loadup-startup-screen (romacs-gui-loadup-startup-buffer {name}) {concise}))",
        status = lisp_string(&started.status()),
        concise = if concise { "t" } else { "nil" },
    ))?;
    Ok(())
}

/// The workspace's editing commands, and the GNU functions they call from
/// the tree DIR's GNU files, which the workspace runs none of.
fn initialize_editing(vm: &mut Vm, dir: &std::path::Path) -> Result<(), String> {
    load_lisp(vm, dir, "romacs-editing.el")?;
    define_gnu_editing(vm, dir)
}

/// GNU's editing functions romacs-editing.el calls, by the GNU file that
/// defines each.
const GNU_EDITING: [(&str, &[&str]); 3] = [
    ("subr.el", &["plusp", "add-to-history", "ignore", "string=", "undefined"]),
    ("files.el", &["files--ensure-directory", "make-directory"]),
    ("simple.el", &["mark", "set-mark", "push-mark", "pop-mark", "push-mark-command", "pop-to-mark-command",
                    "set-mark-command", "beginning-of-buffer", "kill-new", "current-kill", "backward-word",
                    "kill-word", "backward-kill-word"]),
];

/// Spans of top-level forms, as `crate::loadup::form_spans` gives them.
type Spans = std::rc::Rc<Vec<(usize, usize, usize)>>;

/// Define each function of [`GNU_EDITING`] this VM lacks from its file in
/// the tree DIR ([`gnu_source`]), read only for a file one is missing from.
/// A function is missing when unbound; the kill ring's also while it is
/// still the VM's native function, which GNU's replace, and `undefined'
/// while it is keyboard.el's stand-in (`romacs--undefined-stand-in').
fn define_gnu_editing(vm: &mut Vm, dir: &std::path::Path) -> Result<(), String> {
    for (file, names) in GNU_EDITING {
        let mut missing = Vec::new();
        for name in names {
            let test = if matches!(*name, "kill-new" | "current-kill") {
                format!("(or (not (fboundp '{name})) (subrp (symbol-function '{name})))")
            } else if *name == "undefined" {
                "(or (not (fboundp 'undefined)) (eq (symbol-function 'undefined) romacs--undefined-stand-in))".to_owned()
            } else {
                format!("(not (fboundp '{name}))")
            };
            if vm.eval_source(&test)? != romacs_vm::Fixed::NIL { missing.push(*name); }
        }
        if missing.is_empty() { continue; }
        let (source, spans) = gnu_source(dir, file)?;
        for name in missing {
            let prefixes = [format!("(defun {name}"), format!("(defvar {name}"), format!("(defalias '{name}")];
            let definitions: Vec<_> = spans.iter().filter(|&&(start, end, _)| {
                prefixes.iter().any(|prefix| source[start..end].strip_prefix(prefix)
                    .is_some_and(|tail| tail.starts_with(char::is_whitespace)))
            }).collect();
            let [&(start, end, _)] = definitions[..] else { return Err(format!("Expected one GNU editing definition: {name}")) };
            vm.eval_source(&source[start..end])?;
        }
    }
    Ok(())
}

/// The GNU file FILE of the Lisp tree DIR as it holds it now, read through
/// the host (a world built with it goes stale when it changes), with its
/// top-level forms' spans (`crate::loadup::form_spans`): scanned again only
/// when its text differs from the last scan's on this thread, as editing
/// and coding take forms from the same large files (subr.el, files.el) for
/// every workspace.
fn gnu_source(dir: &std::path::Path, file: &str) -> Result<(std::rc::Rc<String>, Spans), String> {
    type Scans = std::collections::HashMap<std::path::PathBuf, (std::rc::Rc<String>, Spans)>;
    thread_local! { static SCANS: std::cell::RefCell<Scans> = Default::default(); }
    let path = dir.join(file);
    let source = romacs_vm::host::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let scanned = SCANS.with(|scans| scans.borrow().get(&path).filter(|(text, _)| **text == source).cloned());
    if let Some(scanned) = scanned { return Ok(scanned); }
    let source = std::rc::Rc::new(source);
    let spans = std::rc::Rc::new(crate::loadup::form_spans(&source)?);
    SCANS.with(|scans| scans.borrow_mut().insert(path, (source.clone(), spans.clone())));
    Ok((source, spans))
}

/// The workspace's file coding: without loadup only coding.c's built-in
/// systems exist, so a visit of UTF-8 text would find nothing. Evaluate,
/// verbatim from the pinned mirror, mule.el's `define-coding-system' and
/// visit bookkeeping and mule-conf.el's fundamental, Latin-1 and UTF-8
/// definitions. Visiting and saving then choose codings as GNU does:
/// mule.el's `set-auto-coding' (BOM signatures, `coding:' cookies and
/// `auto-coding-functions') is `set-auto-coding-function', and mule-cmds.el's
/// `select-safe-coding-system' is `select-safe-coding-system-function', with
/// the byte-run.el, subr.el, files.el and mule-util.el helpers they call. Finally
/// romacs-coding.el sets the state GNU's locale startup reaches. Each head
/// names exactly one top-level form.
fn initialize_coding(vm: &mut Vm, dir: &std::path::Path) -> Result<(), String> {
    for (file, heads) in [
        ("emacs-lisp/byte-run.el", &[
            "(defalias 'function-put", "(defalias 'byte-run--set-speed",
            "(defmacro eval-and-compile", "(defmacro defsubst",
        ][..]),
        ("subr.el", &[
            "(defun caar", "(defmacro ignore-errors", "(defsubst string-match-p", "(defun ensure-list",
        ][..]),
        ("files.el", &[
            "(defvar find-file-literally", "(put 'find-file-literally",
            "(defvar inhibit-local-variables-regexps", "(defvar inhibit-local-variables-suffixes",
            "(defvar inhibit-local-variables-ignore-case", "(defun inhibit-local-variables-p",
            "(defvar file-name-version-regexp", "(defun file-name-sans-versions",
            "(defvar file-auto-mode-skip", "(defun set-auto-mode-1",
        ][..]),
        ("international/mule-util.el", &["(defmacro with-coding-priority"][..]),
        ("international/mule.el", &[
            "(defun define-coding-system", "(defun coding-system-type",
            "(defun coding-system-category", "(defun coding-system-get", "(defun coding-system-equal",
            "(defvar-local buffer-file-coding-system-explicit",
            "(defcustom auto-coding-alist", "(defcustom auto-coding-regexp-alist",
            "(defun auto-coding-regexp-alist-lookup", "(defvar auto-coding-file-name",
            "(defcustom auto-coding-functions", "(defvar set-auto-coding-for-load",
            "(defun auto-coding-alist-lookup",
            "(put 'enable-character-translation 'permanent-local",
            "(put 'enable-character-translation 'safe-local-variable",
            "(defun find-auto-coding", "(defun set-auto-coding", "(setq set-auto-coding-function",
            "(defun after-insert-file-set-coding", "(defun find-new-buffer-file-coding-system",
            "(defun sgml-xml-auto-coding-function", "(defun sgml-html-meta-auto-coding-function",
        ][..]),
        ("international/mule-conf.el", &[
            "(define-coding-system-alias 'binary", "(define-coding-system-alias 'unix",
            "(define-coding-system-alias 'dos", "(define-coding-system-alias 'mac",
            "(define-coding-system 'prefer-utf-8", "(define-coding-system 'raw-text",
            "(define-coding-system 'no-conversion-multibyte", "(define-coding-system 'iso-latin-1",
            "(define-coding-system-alias 'iso-8859-1", "(define-coding-system-alias 'latin-1",
            "(define-coding-system 'utf-8", "(define-coding-system 'utf-8-with-signature",
            "(define-coding-system 'utf-8-auto", "(define-coding-system-alias 'mule-utf-8",
            "(define-coding-system-alias 'cp65001", "(define-coding-system 'utf-8-emacs",
            "(define-coding-system-alias 'emacs-internal",
            "(aset latin-extra-code-table ?\\221", "(aset latin-extra-code-table ?\\222",
            "(aset latin-extra-code-table ?\\223", "(aset latin-extra-code-table ?\\224",
            "(aset latin-extra-code-table ?\\225", "(aset latin-extra-code-table ?\\226",
        ][..]),
        ("international/mule-cmds.el", &[
            "(defun coding-system-change-eol-conversion", "(defun coding-system-change-text-conversion",
            "(defvar sort-coding-systems-predicate", "(defun sort-coding-systems",
            "(defun find-coding-systems-region", "(defvar last-coding-system-specified",
            "(defvar select-safe-coding-system-accept-default-p",
            "(defun select-safe-coding-system", "(setq select-safe-coding-system-function",
            "(defvar language-info-alist", "(defun get-language-info",
            "(defcustom current-language-environment",
        ][..]),
    ] {
        let (source, spans) = gnu_source(dir, file)?;
        for head in heads {
            let forms: Vec<_> = spans.iter().map(|&(start, end, _)| &source[start..end])
                .filter(|form| form.strip_prefix(head).is_some_and(|tail| tail.starts_with(char::is_whitespace)))
                .collect();
            let [form] = forms[..] else { return Err(format!("Expected one GNU coding form: {head}")) };
            vm.eval_source(form)?;
        }
    }
    load_lisp(vm, dir, "international/romacs-coding.el")
}

/// Evaluate sorted `.el` command modules beside GNU's runtime Lisp directory.
/// Both checkouts and installed `share/romacs` use
/// `lisp/session/romacs-gui-extensions`; a missing directory is optional.
/// Modules call `romacs-gui-install-command` with a key and quoted definition.
/// Errors abort startup with the module path; GNU-only startup does not load them.
pub fn load_gui_extensions(vm: &mut Vm, dir: &std::path::Path) -> Result<(), String> {
    let dir = dir.canonicalize().map_err(|e| format!("{}: {e}", dir.display()))?;
    let root = runtime_of(&dir).ok_or("Lisp directory is not in a runtime tree")?
        .join("lisp/session/romacs-gui-extensions");
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("{}: {error}", root.display())),
    };
    let mut modules = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", root.display()))?.path();
        if path.extension().is_some_and(|extension| extension == "el") && path.is_file() {
            modules.push(path);
        }
    }
    modules.sort();
    for path in modules {
        let source = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        vm.eval_source(&source).map_err(|e| format!("GUI command module {}: {e}", path.display()))?;
    }
    Ok(())
}

fn mode_line_note(gnu: bool) -> String {
    if gnu { "Mode line: GNU's mode-line-format.".into() } else {
        "Mode line: mode-line-format is still buffer.c's \"%-\" after loadup (bindings.el did not reach it), so --gnu-lisp draws that.".into()
    }
}

/// The mode line used when `mode-line-format` keeps buffer.c's default
/// after loadup: the default launch loads no GNU Lisp, and under `--loadup`
/// bindings.el can stop before its default (see ledger/divergences GUI-ML1). Built from GNU's own
/// %-constructs in GNU's order (coding, modified, remote, buffer name,
/// position, line) and expanded by GNU's display_mode_element/decode_mode_spec;
/// the label says on screen that bindings.el did not load. [`workspace`] gives
/// each of its buffers its own copy with that buffer's tag appended.
pub const STAND_IN_MODE_LINE: &str =
    r#"'("-" "%z%*%+%@" "  " "%12b" "   " "%p L%l" "   " "[stand-in: no bindings.el]")"#;

/// The Rum workspace: *scratch* with a status that names, per key, whether
/// GNU or romacs is running it. With SHOWCASE (no FILE arguments) it sits
/// beside a buffer of VM2 evaluations; without, *scratch* fills the frame and
/// no evaluations buffer exists, so a visited file gets the whole window as
/// in GNU's `emacs FILE`.
fn workspace(vm: &mut Vm, started: &Started, showcase: bool) -> Result<(), String> {
    vm.eval_source(&format!("(setq romacs-gui-preserve-mode-line {})", if started.gnu_mode_line { "t" } else { "nil" }))?;
    let mode_line = if started.gnu_mode_line { "nil" } else { "t" };
    vm.eval_source(&format!(
        r#"(progn
  (set-buffer (get-buffer-create "*scratch*"))
  (erase-buffer)
  {screen}
  (setq romacs-gui-scratch-start (point))
  (when {mode_line}
    (set-default 'mode-line-format (append @STAND_IN_MODE_LINE@ '("   Rum / VM")))
    (make-local-variable 'mode-line-format)
    (setq mode-line-format (append @STAND_IN_MODE_LINE@ '("   Rum / VM"))))
  (set-window-buffer nil (current-buffer))
  (setq romacs-gui-welcome-window (selected-window))
  (set-window-point romacs-gui-welcome-window romacs-gui-scratch-start))"#,
        screen = screen_text(started, "\nType below; multibyte text works.\n\n"),
    ).replace("@STAND_IN_MODE_LINE@", STAND_IN_MODE_LINE))?;
    if !showcase {
        return Ok(());
    }
    vm.eval_source(&format!(
        r#"(progn
  (setq romacs-gui-results-window (romacs-gui-split t))
  (set-buffer (get-buffer-create "*VM evaluations*"))
  (erase-buffer)
  (when {mode_line}
    (make-local-variable 'mode-line-format)
    (setq mode-line-format (append @STAND_IN_MODE_LINE@ '("   evaluated at startup"))))
  (romacs-gui-line "Evaluated by VM" 'font-lock-function-name-face)
  (insert "\n")
  (set-window-buffer romacs-gui-results-window (current-buffer)))"#,
    ).replace("@STAND_IN_MODE_LINE@", STAND_IN_MODE_LINE))?;
    for source in [
        "(+ 20 22)",
        "(let ((n 7)) (list (* n n) (+ n 1) (- n 1)))",
        "(substring \"Hello, κόσμε!\" 0)",
        "(progn (defun romacs-demo-sum (xs) (if xs (+ (car xs) (romacs-demo-sum (cdr xs))) 0)) (romacs-demo-sum '(3 5 8 13)))",
    ] {
        // Convert immediately to Rust-owned text. No unrooted Value survives an
        // allocation or another evaluation, including under a small GC floor.
        // The default launch aborts on a failing showcase form, as before
        // this lane; after loadup a form may reach GNU code the VM cannot
        // run yet, and the window shows the error instead.
        let printed = match vm.eval_source(source) {
            Ok(result) => format!("=> {}", result.display()?),
            Err(error) if started.launch != Launch::Workspace => format!("=> error: {error}"),
            Err(error) => return Err(format!("showcase evaluation {source}: {error}")),
        };
        let label = if source.starts_with("(progn") {
            "(romacs-demo-sum '(3 5 8 13))"
        } else {
            source
        };
        vm.eval_source(&format!(
            "(progn (romacs-gui-line {} 'romacs-code) (romacs-gui-line {} 'romacs-result) (insert \"\\n\"))",
            lisp_string(label), lisp_string(&printed),
        ))?;
    }
    let stats = vm.heap_stats();
    let sample = format!(
        "Heap sample after evaluation\n  {} live objects / {} bytes\n  {} allocations / {} collections\n",
        stats.live_objects, stats.live_bytes, stats.allocations, stats.collections,
    );
    vm.eval_source(&format!(
        "(progn (romacs-gui-line {} 'romacs-comment) (goto-char 1) (set-window-point romacs-gui-results-window 1) (select-window romacs-gui-welcome-window) (set-buffer (window-buffer (selected-window))) (goto-char romacs-gui-scratch-start) (set-window-point romacs-gui-welcome-window romacs-gui-scratch-start))",
        lisp_string(&sample),
    ))?;
    Ok(())
}

/// Forms inserting the launch's status into the current buffer: per key,
/// whether GNU or romacs runs it, with HELP after the status.
fn screen_text(started: &Started, help: &str) -> String {
    let mut by_gnu: Vec<String> = vec![];
    let mut stand_in: Vec<String> = vec![];
    for b in &started.bindings {
        let entry = format!("{} {}", key_label(b.key), b.gnu);
        if b.gnu_defined { by_gnu.push(entry) } else { stand_in.push(entry) }
    }
    by_gnu.dedup();
    stand_in.dedup();
    let list = |items: &[String]| if items.is_empty() { "  (none)\n".to_owned() } else {
        items.iter().map(|i| format!("  {i}\n")).collect::<String>()
    };
    format!(
        r#"(romacs-gui-line "romacs / VM" 'font-lock-function-name-face)
  (romacs-gui-line {status} 'romacs-comment)
  (insert {help})
  (romacs-gui-line "GNU COMMANDS (C in GNU, Rust here)" 'font-lock-function-name-face)
  (insert "C-f C-b  char      C-a C-e  line      C-d  delete\n\n")
  (romacs-gui-line "GNU'S LISP COMMANDS, LOADED BY LOADUP" 'font-lock-function-name-face)
  (insert {by_gnu} "\n")
  (romacs-gui-line "ROMACS STAND-INS (GNU'S COMMAND DID NOT LOAD)" 'font-lock-function-name-face)
  (insert {stand_in} "  DEL  delete back (VM2's delete-backward-char)\n\n")
  (romacs-gui-line "FILES AND BUFFERS" 'font-lock-function-name-face)
  (insert "C-x C-f  find local file       C-x b  switch buffer\n")
  (insert "M-x  run interactive command by name     C-x d  browse directory\n")
  (insert "TAB completes; M-p/M-n history; C-g cancels. Local UTF-8 paths.\n")
  (insert "Dired: n/p move, RET open, ^ parent, g refresh, q return.\n\n")
  (romacs-gui-line "NOT YET" 'font-lock-function-name-face)
  (insert "M-< M->: need simple.el.\n")
  (insert "Errors show GNU's message below; the session survives.\n\n")"#,
        status = lisp_string(&started.status()),
        help = lisp_string(help),
        by_gnu = lisp_string(&list(&by_gnu)),
        stand_in = lisp_string(&list(&stand_in)),
    )
}

fn key_label(key: &str) -> String {
    let inner = key.trim_matches(|c| c == '[' || c == ']');
    inner.split(' ').map(|k| match k.parse::<u32>() {
        Ok(n) if n < 32 => format!("C-{}", char::from_u32(n + 96).unwrap_or('?')),
        Ok(n) => char::from_u32(n).map(String::from).unwrap_or_default(),
        Err(_) => format!("<{k}>"),
    }).collect::<Vec<_>>().join(" ")
}

pub fn lisp_string(text: &str) -> String {
    format!(
        "\"{}\"",
        text.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_home::private_home;
    use romacs_vm::CommandEvent;

    fn printed(vm: &mut Vm, source: &str) -> String {
        let value = vm
            .eval_source(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        value.display().unwrap()
    }
    /// Buffer `name`'s own `mode-line-format`, or `GLOBAL` when it follows
    /// the default value (VM2 has no `local-variable-p`: move the default
    /// and see whether the buffer's value follows it).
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

    fn fileio_fixture(case: &str) -> (Vm, std::path::PathBuf) {
        let root = std::env::temp_dir()
            .join("romacs-fileio-gui-evidence").join(format!("{case}-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let file = root.join("notes.org");
        std::fs::write(&file, "first\nsecond\nthird\n").unwrap();
        let mut vm = Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        vm.set_collection_floor(1);
        initialize_files(&mut vm, std::slice::from_ref(&file)).unwrap();
        assert_eq!(printed(&mut vm, "buffer-file-name"), lisp_string(file.to_str().unwrap()), "filename must not be ignored");
        assert_eq!(printed(&mut vm, "(buffer-string)"), "\"first\\nsecond\\nthird\\n\"");
        if let Ok(mutant) = std::env::var("ROMACS_FILEIO_GUI_MUTANT") {
            let source = match mutant.as_str() {
                "supersession" => "(defun verify-visited-file-modtime (&optional buffer) t)",
                "identity" => "(setq romacs-gui-visits nil)",
                "quit" => "(defun romacs-gui-quit () (interactive) (setq romacs-gui-quit-requested t))",
                "indicator" => "(set-default 'mode-line-format '(\"  %b\"))",
                "kill-retain" => "(defun romacs-gui-kill-confirmed (buffer) nil)",
                "kill-wrong-target" => "(defun romacs-gui-kill-confirmed (buffer) (kill-buffer (current-buffer)) (romacs-gui-live-visits))",
                "prompt" => "(defun romacs-gui-echo (text) nil)",
                _ => panic!("unknown GUI mutant {mutant}"),
            };
            printed(&mut vm, source);
        }
        (vm, file)
    }

    fn fileio_native_keys(vm: &mut Vm, keys: &[i64]) {
        let mut commands = crate::command::Commands::default();
        let mut presentation = crate::presentation::Presentation::default();
        for code in keys {
            let outcome = presentation.command(vm, &mut commands, CommandEvent::Character(*code)).unwrap();
            if let Some(outcome) = outcome { println!("native key={code}: {outcome:?}"); }
        }
    }

    #[test]
    fn fileio_gui_kill_confirmed_y_removes_buffer() {
        let (mut vm, file) = fileio_fixture("kill-confirmed");
        printed(&mut vm, "(setq fileio-kill-victim (current-buffer) fileio-kill-name \"notes.org\")");
        fileio_native_keys(&mut vm, &[120, 24, 107]);
        assert_ne!(printed(&mut vm, "romacs-gui-pending"), "nil");
        fileio_native_keys(&mut vm, &[121]);
        assert_eq!(printed(&mut vm, "(eq fileio-kill-victim (get-buffer-create fileio-kill-name))"), "nil", "confirmed y retained victim in the native buffer registry");
        assert_eq!(printed(&mut vm, "(memq fileio-kill-victim romacs-gui-visits)"), "nil");
        assert_eq!(printed(&mut vm, "romacs-gui-pending"), "nil");
        assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "nil");
        assert_eq!(std::fs::read_to_string(file).unwrap(), "first\nsecond\nthird\n");
    }

    #[test]
    fn fileio_gui_kill_n_and_quit_retain_buffer() {
        for answer in [110, 7] {
            let (mut vm, _) = fileio_fixture(&format!("kill-cancel-{answer}"));
            printed(&mut vm, "(setq fileio-kill-victim (current-buffer) fileio-kill-name \"notes.org\")");
            fileio_native_keys(&mut vm, &[120, 24, 107, answer]);
            assert_eq!(printed(&mut vm, "(eq fileio-kill-victim (get-buffer-create fileio-kill-name))"), "t");
            assert_ne!(printed(&mut vm, "(memq fileio-kill-victim romacs-gui-visits)"), "nil");
            assert_eq!(printed(&mut vm, "romacs-gui-pending"), "nil");
            let text = printed(&mut vm, "(buffer-string)");
            fileio_native_keys(&mut vm, &[121]);
            assert_ne!(printed(&mut vm, "(buffer-string)"), text);
        }
    }

    #[test]
    fn fileio_gui_kill_query_veto_retains_visit() {
        let (mut vm, _) = fileio_fixture("kill-veto");
        printed(&mut vm, "(setq fileio-kill-victim (current-buffer) fileio-kill-queries 0 kill-buffer-query-functions '(fileio-kill-veto)) (defun fileio-kill-veto () (setq fileio-kill-queries (+ fileio-kill-queries 1)) nil)");
        fileio_native_keys(&mut vm, &[120, 24, 107, 121]);
        assert_eq!(printed(&mut vm, "fileio-kill-queries"), "1");
        assert_eq!(printed(&mut vm, "(buffer-live-p fileio-kill-victim)"), "t");
        assert_ne!(printed(&mut vm, "(memq fileio-kill-victim romacs-gui-visits)"), "nil");
        assert_eq!(printed(&mut vm, "romacs-gui-pending"), "nil");
        assert!(printed(&mut vm, "(buffer-string)").contains('x'));
    }

    #[test]
    fn fileio_gui_kill_confirmed_helper_uses_captured_target() {
        let (mut vm, _) = fileio_fixture("kill-target");
        printed(&mut vm, "(setq fileio-kill-victim (current-buffer)) (set-buffer (get-buffer-create \"kill-bystander\")) (set-window-buffer (selected-window) (current-buffer)) (setq fileio-kill-bystander (current-buffer)) (romacs-gui-kill-confirmed fileio-kill-victim)");
        assert_eq!(printed(&mut vm, "(buffer-live-p fileio-kill-victim)"), "nil", "confirmed helper killed current buffer instead of captured victim");
        assert_eq!(printed(&mut vm, "(buffer-live-p fileio-kill-bystander)"), "t");
        assert_eq!(printed(&mut vm, "(memq fileio-kill-victim romacs-gui-visits)"), "nil");
    }

    #[test]
    fn fileio_gui_kill_clean_and_unvisited_buffers() {
        for unvisited in [false, true] {
            let (mut vm, _) = fileio_fixture(&format!("kill-clean-{unvisited}"));
            if unvisited {
                printed(&mut vm, "(set-buffer (get-buffer-create \"kill-unvisited\")) (set-window-buffer (selected-window) (current-buffer)) (insert \"unvisited text\")");
            }
            printed(&mut vm, "(setq fileio-kill-victim (current-buffer))");
            fileio_native_keys(&mut vm, &[24, 107]);
            assert_eq!(printed(&mut vm, "(buffer-live-p fileio-kill-victim)"), "nil");
            assert_eq!(printed(&mut vm, "romacs-gui-pending"), "nil");
        }
    }

    /// startup.el `command-line-1': `-l', `-f' and `--eval' run where they
    /// stand among the files, after the files before them are visited.
    #[test]
    fn command_line_options_run_in_order_with_the_files() {
        let root = std::env::temp_dir().join(format!("romacs-startup-options-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let (lib, file) = (root.join("lib.el"), root.join("a.txt"));
        std::fs::write(&lib, "(setq startup-order (list 'loaded)) (defun startup-mark () (setq startup-order (cons 'marked startup-order)))").unwrap();
        std::fs::write(&file, "text\n").unwrap();
        let mut vm = Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        let args: Vec<std::path::PathBuf> = ["-l", lib.to_str().unwrap(), file.to_str().unwrap(),
            "--eval", "(setq startup-order (cons (buffer-name) startup-order))", "-f", "startup-mark"].iter().map(Into::into).collect();
        initialize_files(&mut vm, &args).unwrap();
        assert_eq!(printed(&mut vm, "startup-order"), "(marked \"a.txt\" loaded)");
        let trailing: Vec<std::path::PathBuf> = ["--eval", "(setq startup-x 1) junk"].iter().map(Into::into).collect();
        visit_files(&mut vm, &trailing).unwrap();
        assert_eq!(printed(&mut vm, "(list startup-x inhibit-startup-screen)"), "(1 t)");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A workspace launch runs its command line after the user's init, so
    /// `-f' reaches a function the init defined.
    #[test]
    fn a_workspace_runs_its_command_line_after_the_init() {
        let mut vm = Vm::new();
        vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
        let started = initialize(&mut vm).unwrap();
        let started = Started { files: ["-f", "init-command"].iter().map(Into::into).collect(), ..started };
        printed(&mut vm, "(defun init-command () (setq init-command-ran t))");
        finish_workspace(&mut vm, &started).unwrap();
        assert_eq!(printed(&mut vm, "init-command-ran"), "t");
    }

    #[test]
    fn fileio_gui_kill_external_death_does_not_leave_stale_visits() {
        let (mut vm, file) = fileio_fixture("kill-external-death");
        printed(&mut vm, "(setq fileio-kill-victim (current-buffer)) (insert \"unsaved\") (romacs-gui-confirm 'kill) (kill-buffer fileio-kill-victim) (romacs-gui-answer-yes) (romacs-gui-quit)");
        assert_eq!(printed(&mut vm, "romacs-gui-pending"), "nil");
        assert_eq!(printed(&mut vm, "(memq fileio-kill-victim romacs-gui-visits)"), "nil");
        visit_files(&mut vm, &[file]).unwrap();
        assert_eq!(printed(&mut vm, "(eq fileio-kill-victim (current-buffer))"), "nil");
        assert_eq!(printed(&mut vm, "(buffer-string)"), "\"first\\nsecond\\nthird\\n\"");
    }

    #[test]
    fn fileio_gui_e2e_three_before_after_loss_repros() {
        for before in [true, false] {
            let phase = if before { "BEFORE" } else { "AFTER" };
            for case in ["external", "duplicate", "quit"] {
                let (mut vm, file) = fileio_fixture(&format!("e2e-{phase}-{case}"));
                if before { printed(&mut vm, include_str!("../evidence/fileio-gui-before.el")); }
                fileio_native_keys(&mut vm, &[120]);
                match case {
                    "external" => {
                        std::fs::write(&file, "external writer\n").unwrap();
                        fileio_native_keys(&mut vm, &[24, 19]);
                        let disk = std::fs::read_to_string(&file).unwrap();
                        assert_eq!(disk == "external writer\n", !before);
                        println!("{phase} E2E external overwrite: disk={disk:?}");
                    }
                    "duplicate" => {
                        visit_files(&mut vm, &[file.parent().unwrap().join("./notes.org")]).unwrap();
                        fileio_native_keys(&mut vm, &[24, 19]);
                        let disk = std::fs::read_to_string(&file).unwrap();
                        assert_eq!(disk.starts_with('x'), !before);
                        println!("{phase} E2E duplicate alias save: disk={disk:?}");
                    }
                    "quit" => {
                        fileio_native_keys(&mut vm, &[24, 3]);
                        assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), if before { "t" } else { "nil" });
                        if !before {
                            fileio_native_keys(&mut vm, &[110]);
                            assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "nil");
                            assert!(printed(&mut vm, "(buffer-string)").contains('x'));
                        }
                        println!("{phase} E2E unsaved quit: shutdown permitted={before}");
                    }
                    _ => unreachable!(),
                }
            }
        }
    }

    #[test]
    fn fileio_gui_native_close_prompts_and_keeps_pending_redraw() {
        let (mut vm, file) = fileio_fixture("native-close");
        printed(&mut vm, "(insert \"unsaved\")");
        let mut presentation = crate::presentation::Presentation::default();
        presentation.submitted(1, std::time::Instant::now());
        assert!(!presentation.window_close(&mut vm).unwrap(), "native WindowClose bypassed unsaved confirmation");
        assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "nil");
        // The question is the echo area's message, which the idle pass shows.
        crate::echo::sync_current_message(&mut vm).unwrap();
        let prompt = printed(&mut vm, "(with-current-buffer (window-buffer (minibuffer-window)) (buffer-string))");
        assert!(prompt.contains("(y/n"), "native close must show the keyboard quit prompt: {prompt}");
        assert!(!presentation.ready(), "must not overwrite an in-flight frame");
        presentation.completed(1);
        assert!(presentation.ready(), "pending native-close prompt must redraw after the in-flight frame");
        fileio_native_keys(&mut vm, &[110]);
        assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "nil");
        assert!(!presentation.window_close(&mut vm).unwrap());
        fileio_native_keys(&mut vm, &[7]);
        assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "nil");
        assert!(!presentation.window_close(&mut vm).unwrap());
        fileio_native_keys(&mut vm, &[121]);
        assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "t");
        assert_eq!(std::fs::read_to_string(file).unwrap(), "first\nsecond\nthird\n");
    }

    #[test]
    fn fileio_gui_quit_rejects_stale_consent_after_other_input() {
        assert_no_stale_consent(false);
    }

    #[test]
    fn fileio_gui_native_close_rejects_stale_consent_after_other_input() {
        assert_no_stale_consent(true);
    }

    fn assert_no_stale_consent(native_close: bool) {
        {
            for interleave in ["edit", "hidden", "switch", "save"] {
                let (mut vm, file) = fileio_fixture(&format!("stale-{native_close}-{interleave}"));
                printed(&mut vm, "(setq fileio-original (current-buffer)) (insert \"unsaved\")");
                if interleave == "hidden" {
                    printed(&mut vm, "(set-buffer (get-buffer-create \"*scratch*\")) (set-window-buffer (selected-window) (current-buffer))");
                }
                let mut presentation = crate::presentation::Presentation::default();
                let mut commands = crate::command::Commands::default();
                if native_close {
                    assert!(!presentation.window_close(&mut vm).unwrap());
                } else {
                    for code in [24, 3] {
                        presentation.command(&mut vm, &mut commands, CommandEvent::Character(code)).unwrap();
                    }
                }
                assert_ne!(printed(&mut vm, "romacs-gui-pending"), "nil");
                if interleave == "switch" {
                    printed(&mut vm, "(set-buffer (get-buffer-create \"*scratch*\")) (set-window-buffer (selected-window) (current-buffer))");
                }
                let before_keys = printed(&mut vm, "(buffer-string)");
                let keys: &[i64] = if interleave == "save" { &[24, 19, 121] }
                    else if interleave == "switch" { &[121] } else { &[97, 121] };
                for code in keys {
                    presentation.command(&mut vm, &mut commands, CommandEvent::Character(*code)).unwrap();
                }
                assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "nil", "late y consent: native_close={native_close}, interleave={interleave}");
                assert_eq!(printed(&mut vm, "romacs-gui-pending"), "nil");
                let original = printed(&mut vm, "(with-current-buffer fileio-original (buffer-string))");
                assert!(original.contains("unsaved"));
                if interleave == "edit" {
                    assert_eq!(original, "\"unsavedayfirst\\nsecond\\nthird\\n\"");
                } else if interleave == "hidden" {
                    assert_eq!(printed(&mut vm, "(buffer-string)"), format!("{}ay\"", before_keys.strip_suffix('"').unwrap()));
                    assert_eq!(original, "\"unsavedfirst\\nsecond\\nthird\\n\"");
                }
                if interleave != "save" {
                    assert_eq!(std::fs::read_to_string(&file).unwrap(), "first\nsecond\nthird\n");
                } else {
                    assert!(std::fs::read_to_string(&file).unwrap().contains("unsaved"));
                }
                assert!(printed(&mut vm, "(buffer-string)").contains('y'), "late y must insert normally");
                println!("stale consent rejected: native_close={native_close}, interleave={interleave}");
            }
        }
    }

    #[test]
    fn fileio_gui_quit_checks_hidden_visit_and_restores_answer_keys() {
        let (mut vm, _) = fileio_fixture("hidden");
        printed(&mut vm, "(insert \"unsaved\") (set-buffer (get-buffer-create \"*scratch*\")) (set-window-buffer (selected-window) (current-buffer))");
        fileio_native_keys(&mut vm, &[24, 3, 110]);
        assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "nil");
        let before = printed(&mut vm, "(buffer-string)");
        fileio_native_keys(&mut vm, &[121]);
        assert_ne!(printed(&mut vm, "(buffer-string)"), before, "answer y must return to ordinary insertion after n in a non-visiting buffer");
        assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "nil");
    }

    #[test]
    fn fileio_modtime_command_save_prompts_and_skips_content_reads() {
        use std::os::unix::fs::MetadataExt;
        let (mut vm, file) = fileio_fixture("mtime-command");
        let meta = std::fs::metadata(&file).unwrap();
        let original = std::fs::read(&file).unwrap();
        printed(&mut vm, "(insert \"local\")");
        // A same-size, unchanged-modtime external write is deliberately not
        // detected by GNU. The production C-x C-s route must never read it.
        std::fs::write(&file, vec![b'z'; original.len()]).unwrap();
        let stamp = std::time::UNIX_EPOCH + std::time::Duration::new(meta.mtime() as u64, meta.mtime_nsec() as u32);
        std::fs::File::open(&file).unwrap().set_times(std::fs::FileTimes::new().set_modified(stamp)).unwrap();
        printed(&mut vm, "(fset 'insert-file-contents (lambda (&rest args) (signal 'error '(\"CONTENT_READ_FORBIDDEN\")))) nil");
        fileio_native_keys(&mut vm, &[24, 19]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "localfirst\nsecond\nthird\n", "MTIME_COMMAND_NO_CONTENT_READ");
        printed(&mut vm, "(insert \"again\")");
        std::fs::write(&file, "external writer\n").unwrap();
        fileio_native_keys(&mut vm, &[24, 19]);
        assert_eq!(printed(&mut vm, "(car romacs-gui-pending)"), "save", "MTIME_SUPERSESSION_PROMPT");
        assert_eq!(printed(&mut vm, "(with-current-buffer (window-buffer (minibuffer-window)) (buffer-string))"), "\"File changed on disk; overwrite it? (y/n; C-g cancels)\"", "MTIME_TARGET_MESSAGE");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "external writer\n");
        fileio_native_keys(&mut vm, &[110]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "external writer\n", "MTIME_CANCEL_PRESERVES_DISK");
        fileio_native_keys(&mut vm, &[24, 19, 121]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "localagainfirst\nsecond\nthird\n", "MTIME_CONFIRMED_SAVE");
        assert_eq!(printed(&mut vm, "(verify-visited-file-modtime)"), "t");
        assert_eq!(printed(&mut vm, "(with-current-buffer (window-buffer (minibuffer-window)) (buffer-string))"),
                   format!("\"Wrote {}\"", file.display()), "MTIME_CONFIRMED_NOT_CANCELLED");
        println!("C-x C-s saved unchanged metadata with CONTENT_READ_FORBIDDEN; supersession n/y through native command dispatch");
    }

    #[test]
    fn fileio_gui_supersession_preserves_external_bytes() {
        for modified in [false, true] {
            let (mut vm, file) = fileio_fixture(if modified { "supersession-dirty" } else { "supersession-clean" });
            if modified { printed(&mut vm, "(insert \"local edit\")"); }
            std::fs::write(&file, "external edit\n").unwrap();
            let before = printed(&mut vm, "(buffer-string)");
            let outcome = vm.eval_source("(romacs-gui-save-buffer)").map(|_| ()).map_err(|e| e.to_string());
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "external edit\n", "save overwrote an external writer (modified={modified}, outcome={outcome:?})");
            assert_eq!(printed(&mut vm, "(buffer-string)"), before);
            if modified { assert_eq!(printed(&mut vm, "(car romacs-gui-pending)"), "save", "dirty supersession must prompt"); }
            println!("supersession modified={modified}: disk external edit preserved, buffer preserved");
        }
    }

    #[test]
    fn fileio_gui_supersession_fails_closed_on_unreadable_text_or_removed_file() {
        for binary in [false, true] {
            let (mut vm, file) = fileio_fixture(if binary { "binary-external" } else { "removed-external" });
            printed(&mut vm, "(insert \"local edit\")");
            let original = printed(&mut vm, "(buffer-string)");
            if binary { std::fs::write(&file, [255, 0, 128]).unwrap(); }
            else { std::fs::remove_file(&file).unwrap(); }
            vm.eval_source("(romacs-gui-save-buffer)").unwrap();
            assert_eq!(printed(&mut vm, "(car romacs-gui-pending)"), "save");
            assert_eq!(printed(&mut vm, "(buffer-string)"), original);
            if binary { assert_eq!(std::fs::read(file).unwrap(), vec![255, 0, 128]); }
            else { assert!(!file.exists(), "save must not recreate an externally removed file"); }
        }
    }

    #[test]
    fn file_identity_gui_hardlink_reuses_native_visit() {
        let (mut vm, file) = fileio_fixture("identity-hardlink");
        let hard = file.with_file_name("hard.org");
        let _ = std::fs::remove_file(&hard);
        std::fs::hard_link(&file, &hard).unwrap();
        printed(&mut vm, "(setq identity-original (current-buffer)) (insert \"live\")");
        let sym = file.with_file_name("symlink.org");
        let _ = std::fs::remove_file(&sym);
        std::os::unix::fs::symlink(&file, &sym).unwrap();
        for alias in [hard, sym, file.parent().unwrap().join("./notes.org")] {
            visit_files(&mut vm, &[alias]).unwrap();
            assert_eq!(printed(&mut vm, "(eq identity-original (current-buffer))"), "t", "IDENTITY_GUI_HARDLINK_REUSES_NATIVE_BUFFER");
        }
        assert_eq!(printed(&mut vm, "(eq identity-original (current-buffer))"), "t", "IDENTITY_GUI_HARDLINK_REUSES_NATIVE_BUFFER");
        assert_eq!(printed(&mut vm, "(buffer-string)"), "\"livefirst\\nsecond\\nthird\\n\"", "IDENTITY_GUI_PRESERVES_EDITS");
    }

    #[test]
    fn file_identity_gui_adopts_direct_lisp_visit_and_checks_quit() {
        let (mut vm, file) = fileio_fixture("identity-direct");
        let direct = file.with_file_name("direct.org");
        let hard = file.with_file_name("direct-hard.org");
        std::fs::write(&direct, "direct-disk").unwrap();
        let _ = std::fs::remove_file(&hard);
        std::fs::hard_link(&direct, &hard).unwrap();
        printed(&mut vm, &format!("(setq identity-direct (get-buffer-create (generate-new-buffer-name \"direct\"))) (set-buffer identity-direct) (insert-file-contents {} t) (insert \"live\")", lisp_string(direct.to_str().unwrap())));
        visit_files(&mut vm, &[hard]).unwrap();
        assert_eq!(printed(&mut vm, "(eq identity-direct (current-buffer))"), "t", "IDENTITY_GUI_ADOPTS_DIRECT_LISP_VISIT");
        assert_eq!(printed(&mut vm, "(and (memq identity-direct romacs-gui-visits) (romacs-gui-dirty-p) t)"), "t", "IDENTITY_GUI_ADOPTED_VISIT_REMAINS_DIRTY");
    }

    #[test]
    fn file_identity_gui_unreadable_duplicate_reports_without_aborting() {
        use std::os::unix::fs::PermissionsExt;
        let (mut vm, file) = fileio_fixture("identity-unreadable");
        let denied = file.with_file_name("denied.org");
        let hard = file.with_file_name("denied-hard.org");
        std::fs::write(&denied, "denied").unwrap();
        let _ = std::fs::remove_file(&hard);
        std::fs::hard_link(&denied, &hard).unwrap();
        std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(std::fs::read(&denied).is_err(), "IDENTITY_DENIED_FIXTURE_REALLY_UNREADABLE");
        let result = visit_files(&mut vm, &[denied.clone(), denied.clone(), hard]);
        std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(result.is_ok(), "IDENTITY_GUI_DUPLICATE_PERMISSION_ERROR_MUST_NOT_ABORT: {result:?}");
        assert_eq!(printed(&mut vm, "(length romacs-gui-visit-errors)"), "3", "IDENTITY_GUI_EACH_DENIED_VISIT_RECORDED");
    }

    #[test]
    fn fileio_gui_duplicate_visit_reuses_live_edits() {
        let (mut vm, file) = fileio_fixture("duplicate");
        printed(&mut vm, "(setq fileio-first-buffer (current-buffer)) (insert \"local edit\")");
        let alias = file.parent().unwrap().join("./notes.org");
        visit_files(&mut vm, &[alias]).unwrap();
        assert_eq!(printed(&mut vm, "(eq fileio-first-buffer (current-buffer))"), "t", "second visit created a stale competing buffer");
        assert_eq!(printed(&mut vm, "(buffer-string)"), "\"local editfirst\\nsecond\\nthird\\n\"");
        chord(&mut vm, 19);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "local editfirst\nsecond\nthird\n");
        println!("duplicate alias visit retained same buffer and saved its live edits");
    }

    #[test]
    fn fileio_gui_modified_quit_requires_explicit_confirmation() {
        let (mut vm, file) = fileio_fixture("quit");
        printed(&mut vm, "(insert \"unsaved\")");
        chord(&mut vm, 3);
        assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "nil", "C-x C-c discarded unsaved work without confirmation");
        // The question is the echo area's message, shown once the command returns.
        crate::echo::show_current_message(&mut vm).unwrap();
        let prompt = printed(&mut vm, "(with-current-buffer (window-buffer (minibuffer-window)) (buffer-string))");
        assert!(prompt.contains("(y/n"), "GUI confirmation must be visible, not stdout only: {prompt}");
        key(&mut vm, 110);
        assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "nil");
        assert!(printed(&mut vm, "(buffer-string)").contains("unsaved"));
        chord(&mut vm, 3);
        key(&mut vm, 7);
        assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "nil");
        chord(&mut vm, 3);
        key(&mut vm, 121);
        assert_eq!(printed(&mut vm, "romacs-gui-quit-requested"), "t");
        assert_eq!(std::fs::read_to_string(file).unwrap(), "first\nsecond\nthird\n");
        println!("quit: initial request, n and C-g preserve editor; y explicitly permits discard");
    }

    #[test]
    fn fileio_gui_modified_kill_requires_explicit_confirmation() {
        let (mut vm, _) = fileio_fixture("kill");
        printed(&mut vm, "(setq fileio-kill-name (current-buffer)) (insert \"unsaved\")");
        chord(&mut vm, 107);
        assert_eq!(printed(&mut vm, "(and (get-buffer fileio-kill-name) t)"), "t", "C-x k discarded unsaved buffer");
        key(&mut vm, 110);
        assert_eq!(printed(&mut vm, "(and (get-buffer fileio-kill-name) t)"), "t");
        chord(&mut vm, 107);
        key(&mut vm, 121);
        assert_eq!(printed(&mut vm, "(and (get-buffer fileio-kill-name) t)"), "t", "get-buffer preserves a retained buffer object's identity, even when dead");
        assert_eq!(printed(&mut vm, "(buffer-live-p fileio-kill-name)"), "nil", "KILL_CONFIRMED_BUFFER_DEAD");
    }

    #[test]
    fn fileio_gui_plus_line_is_not_a_filename() {
        let (mut vm, file) = fileio_fixture("plus-line");
        initialize_files(&mut vm, &["+2".into(), file.clone()]).unwrap();
        assert_eq!(printed(&mut vm, "(point)"), "7");
        initialize_files(&mut vm, &["+2:3".into(), file.clone()]).unwrap();
        assert_eq!(printed(&mut vm, "buffer-file-name"), lisp_string(file.to_str().unwrap()));
        assert_eq!(printed(&mut vm, "(point)"), "9");
        let literal = std::env::current_dir().unwrap().join("+2:3");
        initialize_files(&mut vm, &["--".into(), "+2:3".into()]).unwrap();
        assert_eq!(printed(&mut vm, "buffer-file-name"), lisp_string(literal.to_str().unwrap()));
        assert_eq!(printed(&mut vm, "(buffer-string)"), "\"\"");
        assert_eq!(printed(&mut vm, "(let ((buffers romacs-gui-visits) (found nil)) (while buffers (with-current-buffer (car buffers) (when (and buffer-file-name (string-match \"/+2$\" buffer-file-name)) (setq found t))) (setq buffers (cdr buffers))) found)"), "nil");
    }

    #[test]
    fn fileio_gui_position_columns_follow_display_cells_and_require_digits() {
        let (mut vm, file) = fileio_fixture("display-columns");
        for (text, argument, point) in [("\tabc\n", "+1:4", "2"), ("日本語\n", "+1:3", "2"), ("a\u{301}b\n", "+1:3", "4")] {
            printed(&mut vm, &format!("(erase-buffer) (insert {})", lisp_string(text)));
            visit_files(&mut vm, &[argument.into(), file.clone()]).unwrap();
            assert_eq!(printed(&mut vm, "(point)"), point, "{argument}: {text:?}");
        }
        printed(&mut vm, "(setq romacs-gui-preserve-mode-line t) (set-default 'mode-line-format '(\"GNU sentinel\"))");
        visit_files(&mut vm, std::slice::from_ref(&file)).unwrap();
        assert_eq!(printed(&mut vm, "(default-value 'mode-line-format)"), "(\"GNU sentinel\")");
        for name in ["++2", "+2:+3", "+2:", "+:3"] {
            assert!(parse_position_number(name).is_none());
            visit_files(&mut vm, &[name.into()]).unwrap();
            assert_eq!(printed(&mut vm, "buffer-file-name"), lisp_string(std::env::current_dir().unwrap().join(name).to_str().unwrap()));
        }
        let mut gnu_only = Vm::new();
        gnu_only.eval_source(GUI_SUPPORT).unwrap();
        assert!(crate::presentation::Presentation::default().window_close(&mut gnu_only).unwrap(), "GNU-only launch must still allow native window close without GUI stand-ins");
    }

    #[test]
    fn fileio_gui_reverse_edit_to_saved_bytes_stays_modified() {
        let (mut vm, file) = fileio_fixture("counter-history");
        let before = vm.frame_snapshot(1200, 800).unwrap().windows[0].snapshot.mode_line.clone().unwrap().utf8;
        let original = printed(&mut vm, "(buffer-string)");
        fileio_native_keys(&mut vm, &[120, 127]);
        assert_eq!(printed(&mut vm, "(buffer-string)"), original, "COUNTERS_GUI_REVERSE_BYTES_EQUAL");
        let dirty = printed(&mut vm, "(romacs-gui-dirty-p)");
        let reversed = vm.frame_snapshot(1200, 800).unwrap().windows[0].snapshot.mode_line.clone().unwrap().utf8;
        println!("COUNTERS_REVERSE_EDIT bytes_equal=true dirty={dirty} before={before:?} reversed={reversed:?}; insertion followed by DEL, not undo");
        assert_eq!(dirty, "t", "COUNTERS_GUI_HISTORY_NOT_TEXT_EQUALITY");
        assert_ne!(before, reversed, "COUNTERS_GUI_REVERSE_INDICATOR_STAYS_MODIFIED");
        fileio_native_keys(&mut vm, &[24, 19]);
        assert_eq!(printed(&mut vm, "(romacs-gui-dirty-p)"), "nil", "COUNTERS_GUI_SAVE_CLEARS_NATIVE_STATE");
        assert_eq!(std::fs::read_to_string(file).unwrap(), "first\nsecond\nthird\n");
    }

    #[test]
    fn fileio_gui_visiting_wires_modified_indicator() {
        let (mut vm, _) = fileio_fixture("indicator");
        let before = vm.frame_snapshot(1200, 800).unwrap().windows[0].snapshot.mode_line.clone().unwrap().utf8;
        key(&mut vm, 120);
        let dirty = vm.frame_snapshot(1200, 800).unwrap().windows[0].snapshot.mode_line.clone().unwrap().utf8;
        chord(&mut vm, 19);
        let saved = vm.frame_snapshot(1200, 800).unwrap().windows[0].snapshot.mode_line.clone().unwrap().utf8;
        assert_ne!(before, dirty, "visited buffer mode line does not expose modification");
        assert_eq!(before, saved);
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

    /// GNU's `loadup.el` preload order for the WARM census: loadup's first 17
    /// load sites.
    const GNU_BOOTSTRAP_CHAIN: [&str; 17] = [
        "emacs-lisp/debug-early", "emacs-lisp/byte-run", "emacs-lisp/backquote", "subr",
        "keymap", "version", "widget", "custom", "emacs-lisp/map-ynp", "international/mule",
        "international/mule-conf", "env", "format", "bindings", "window", "files",
        "emacs-lisp/macroexp",
    ];

    #[test]
    fn preload_chain_is_the_warm_census_chain() {
        let script = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/lisp-census")).unwrap();
        let start = script.find("BOOTSTRAP_CHAIN = [").expect("census chain") + "BOOTSTRAP_CHAIN = [".len();
        let list = &script[start..start + script[start..].find(']').unwrap()];
        let census: Vec<&str> = list.split(',').map(|s| s.trim().trim_matches('\'')).filter(|s| !s.is_empty()).collect();
        assert_eq!(census, GNU_BOOTSTRAP_CHAIN.to_vec());
        // ... and it is loadup.el's own first 17 load sites, which the GUI runs.
        let loadup = std::fs::read_to_string(lisp_dir().join("loadup.el")).unwrap();
        let (_, sites) = crate::loadup::load_sites(&loadup).unwrap();
        let first: Vec<&str> = sites.iter().take(17).map(|s| s.name.as_str()).collect();
        assert_eq!(first, GNU_BOOTSTRAP_CHAIN.to_vec());
    }

    /// Run `f` on a thread with the GUI evaluator's 64 MiB stack.
    fn on_evaluator<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new().stack_size(64 << 20).spawn(f).unwrap().join().unwrap()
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

    /// A runtime root for `--loadup`: `lisp/` holding FILES, and in it
    /// `session/` holding BOOTSTRAP as the shared chain and an interactive
    /// session file that clears `noninteractive` and stands in for the
    /// startup sequence. Returns `lisp/`.
    fn scratch_runtime(name: &str, bootstrap: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let root = scratch_lisp(name, &[]);
        let gnu = root.join("lisp");
        std::fs::create_dir_all(&gnu).unwrap();
        for directory in ["lisp/session", "lisp/completion"] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        // Romacs's own Lisp, which the launch loads from its tree, its
        // layout, and the GNU files it takes editing functions a short
        // chain lacks from.
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lisp");
        for path in launch_lisp().chain(["bundled.json"]).chain(GNU_EDITING.iter().map(|(file, _)| *file)) {
            let link = gnu.join(path);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(source.join(path), link).unwrap();
        }
        for (file, text) in files {
            // A file of the tree's own replaces its link, never the source.
            let _ = std::fs::remove_file(gnu.join(file));
            std::fs::write(gnu.join(file), text).unwrap();
        }
        std::fs::write(loadup_bootstrap(&gnu), bootstrap).unwrap();
        // A scratch chain has no startup.el: its session file clears
        // `noninteractive', stands in for the screen's directory and
        // keymap, and always shows the full startup screen.
        std::fs::write(root.join("lisp/session/romacs-gui-loadup.el"), "(setq noninteractive nil)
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
        std::fs::write(root.join("lisp/completion/romacs-completion-defaults.el"), "(provide 'romacs-completion-defaults)\n").unwrap();
        gnu
    }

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
        // org-modern: bundled package of its own.
        let directory = dir.join("packages/org-modern");
        assert!(path.contains(&directory), "BUNDLED_DEPENDENCY_NOT_LOADABLE: org-modern");
        assert_eq!(printed(&mut vm, "(locate-file-internal \"org-modern\" load-path '(\".el\"))"),
            lisp_string(&directory.join("org-modern.el").to_string_lossy()));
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
        for (name, file) in [("gnosis", "gnosis/gnosis.el"), ("org-modern", "org-modern/org-modern.el"),
                             ("keymap-popup", "keymap-popup/keymap-popup.el")] {
            assert_eq!(locate(&mut vm, name), lisp_string(&root.join("lisp/packages").join(file).to_string_lossy()), "{name}");
        }
        assert_eq!(locate(&mut vm, "romacs-mcp-companion"), lisp_string(&root.join("lisp/agents/romacs-mcp-companion.el").to_string_lossy()));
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
        assert!(bundled[..packages].iter().all(|p| p.parent() == Some(dir.as_path())), "subsystems before packages: {bundled:?}");
        assert!(dir.join("agents/romacs-mcp-companion.el").is_file());
        for (directory, file) in [("agents", "romacs-agent.el"), ("packages/gnosis", "gnosis.el"), ("packages/org-modern", "org-modern.el")] {
            let entry = dir.join(directory);
            assert!(path.contains(&entry) && entry.join(file).is_file(), "{} not loadable from {path:?}", entry.join(file).display());
        }
        let root = std::env::temp_dir().join(format!("romacs-loadpath-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("lisp/emacs-lisp")).unwrap();
        std::os::unix::fs::symlink(dir.join("bundled.json"), root.join("lisp/bundled.json")).unwrap();
        assert_eq!(runtime_load_path(&root.join("lisp")).unwrap(), vec![root.join("lisp"), root.join("lisp/emacs-lisp")]);
        for directory in ["lisp/ui", "lisp/packages/websocket", "lisp/vm"] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        let installed = runtime_load_path(&root.join("lisp")).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(installed, vec![root.join("lisp"), root.join("lisp/emacs-lisp"), root.join("lisp/ui"),
            root.join("lisp/packages/websocket")]);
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
    /// `emacs -Q`, activates none. (tests/bundled_autoloads.rs in romacs-vm
    /// shows a call loading each package.)
    #[test]
    fn loadup_autoloads_bundled_package_commands_without_loading_them() {
        let dir = lisp_dir().canonicalize().unwrap();
        let owned = runtime_of(&dir).unwrap().to_path_buf();
        let (gnu_only, loadup) = on_evaluator(move || {
            let query = |vm: &mut Vm, form: &str| vm.eval_source(form).and_then(|v| v.display()).unwrap_or_else(|e| format!("ERR {e}"));
            let (mut vm, loadup) = crate::test_world::chain(crate::test_world::Boot::GNU_ONLY);
            resume_loadup(&mut vm, Launch::GnuOnly, loadup).unwrap();
            let gnu_only = query(&mut vm, "(list (fboundp 'gnosis-dashboard) (featurep 'romacs-bundled-autoloads))");
            let (mut vm, loadup) = crate::test_world::chain(crate::test_world::Boot::LOADUP);
            private_home(&mut vm, "autoloads");
            let started = resume_loadup(&mut vm, Launch::Loadup, loadup).unwrap();
            finish_loadup(&mut vm, &started).unwrap();
            let loadup = [("gnosis-dashboard", "gnosis-dashboard", "gnosis/gnosis-dashboard.el"),
                          ("org-modern-mode", "org-modern", "org-modern/org-modern.el")].map(|(name, library, file)| {
                let file = lisp_string(&owned.join("lisp/packages").join(file).to_string_lossy());
                query(&mut vm, &format!("(list (nth 1 (symbol-function '{name})) (commandp '{name}) (featurep '{library})
                                               (equal (locate-file-internal \"{library}\" load-path '(\".el\")) {file})
                                               (and (assoc {file} load-history) t))"))
            });
            (gnu_only, loadup)
        });
        assert_eq!(gnu_only, "(nil nil)", "--gnu-lisp activates no bundled package");
        assert_eq!(loadup, [r#"("gnosis-dashboard" t nil t nil)"#, r#"("org-modern" t nil t nil)"#],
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
                .and_then(|v| v.display()).map_err(|e| e.to_string());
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

    /// `--loadup`: GNU's command takes a key only when the chain's GNU
    /// files DEFINED it; a GNU name VM2 already had is not GNU's Lisp, and a
    /// key whose GNU command did not load keeps romacs's self-naming stand-in.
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
            // A GNU command name the VM defines natively (stands for VM2's own
            // functions under GNU's names): loadup does not touch it.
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

    /// The scenarios of fixtures/startup-order-gui.txt, a test each, so each
    /// runs in a process of its own and restores the session's world.
    const STARTUP_ORDER: &str = include_str!("../tests/fixtures/startup-order-gui.txt");

    /// The fixture's scenarios: name, arguments, keys, init and GNU's record.
    fn startup_order_cases() -> Vec<[&'static str; 5]> {
        let lines: Vec<&str> = STARTUP_ORDER.lines().filter(|line| !line.starts_with(";;")).collect();
        lines.chunks(5).map(|case| [case[0], case[1], case[2], case[3], case[4]]).collect()
    }

    /// The startup-order scenario SCENARIO (`startup_order_tests`).
    fn startup_order(scenario: &'static str) {
        on_evaluator(move || {
            let [name, args, keys, init, expected] = startup_order_cases().into_iter().find(|case| case[0] == scenario)
                .unwrap_or_else(|| panic!("fixtures/startup-order-gui.txt has no scenario {scenario}"));
            let (mut vm, loadup) = crate::test_world::chain(crate::test_world::Boot::LOADUP);
            let home = private_home(&mut vm, &format!("order-{name}"));
            std::fs::create_dir_all(home.join("sub")).unwrap();
            for (file, text) in [("visited.txt", "visited\n"), ("chosen.txt", "chosen\n"), ("sub/visited.txt", "visited\n")] {
                std::fs::write(home.join(file), text).unwrap();
            }
            let mut started = resume_loadup(&mut vm, Launch::Loadup, loadup).unwrap();
            // GNU ran in HOME, so relative names and the command line's
            // directory are HOME's.
            printed(&mut vm, &format!("(let ((dir {})) (setq command-line-default-directory dir)
                                         (dolist (b (buffer-list)) (with-current-buffer b (setq default-directory dir))))",
                                      lisp_string(&format!("{}/", home.display()))));
            let quick = args.split(' ').any(|arg| arg == "-Q");
            started.files = args.split(' ').filter(|arg| arg.ends_with(".txt")).map(|arg| home.join(arg)).collect();
            if quick { printed(&mut vm, QUICK_START); }
            // Where the GUI loads the user's init; -Q's probe comes in
            // through -l, which no scenario's record can tell apart.
            printed(&mut vm, &format!("(progn (defvar startup-order-screen {}) {init} t)", lisp_string(STARTUP_SCREEN)));
            finish_loadup(&mut vm, &started).unwrap();
            let record = if keys.is_empty() { "(startup-order-record)".to_owned() } else {
                let codes: Vec<i64> = keys.split(' ').map(|key| key.parse().unwrap()).collect();
                let bindings = printed(&mut vm, &format!("(startup-order-bindings '({keys}))"));
                let (mut commands, mut presentation) = (crate::command::Commands::default(), crate::presentation::Presentation::default());
                for code in codes {
                    presentation.command(&mut vm, &mut commands, romacs_vm::CommandEvent::Character(code)).unwrap();
                    printed(&mut vm, &format!("(startup-order-key-note {code})"));
                }
                format!("(startup-order-key-record '{bindings})")
            };
            let record = printed(&mut vm, &format!("(let ((print-escape-newlines t)) (prin1-to-string {record}))"));
            let record: String = serde_json::from_str(&record).unwrap();
            // On the default launcher, a starts an agent, SPC pauses
            // the mark and q closes the screen (GUI-STARTUP1).
            let expected = expected.replace("\"*GNU Emacs*\"", &lisp_string(STARTUP_SCREEN))
                .replace("(undefined scroll-up-command ", "(romacs-agent-start romacs-landing-pause ")
                .replace(" exit-splash-screen)", " romacs-startup-screen-close)");
            let _ = std::fs::remove_dir_all(&home);
            assert!(record == expected, "{name}:\n  romacs {record}\n  gnu    {expected}");
        });
    }

    /// What --loadup does after the user's init, in startup.el's order,
    /// against pinned GNU on a window system (fixtures/startup-order-gui.py),
    /// with *Romacs* where GNU shows *GNU Emacs*: a file argument visited
    /// after `after-init-hook' and shown with the concise screen beside it;
    /// *scratch* keeping the text the init wrote, screen or not;
    /// `initial-buffer-choice' as a function, t and a file name selected
    /// ahead of the file arguments; -Q's `inhibit-x-resources' inhibiting
    /// the screen; `initial-frame-alist' applied between the startup hooks
    /// and `window-setup-hook' on both paths; an `emacs-startup-hook'
    /// that sets `inhibit-startup-hooks' stopping `window-setup-hook'; the
    /// screen in the command line's directory beside a file from another;
    /// and its keymap through the GUI's command dispatch: typing leaves it,
    /// SPC and DEL scroll, q kills it and shows *scratch* again. A test a
    /// scenario, and one that the tests are the fixture's scenarios.
    macro_rules! startup_order_tests {
        ($($test:ident: $name:literal),* $(,)?) => {
            $(#[test]
              fn $test() { startup_order($name) })*

            #[test]
            fn startup_after_the_init_has_a_test_a_scenario() {
                let names: Vec<&str> = startup_order_cases().iter().map(|case| case[0]).collect();
                assert_eq!(names, [$($name),*], "fixtures/startup-order-gui.txt and startup_order_tests! differ");
            }
        };
    }

    startup_order_tests! {
        startup_after_the_init_hook_then_file: "hook-then-file",
        startup_after_the_init_own_scratch_screen: "own-scratch-screen",
        startup_after_the_init_own_scratch_inhibited: "own-scratch-inhibited",
        startup_after_the_init_choice_function: "choice-function",
        startup_after_the_init_choice_t: "choice-t",
        startup_after_the_init_choice_string_and_file: "choice-string-and-file",
        startup_after_the_init_quick: "quick",
        startup_after_the_init_frame_screen: "frame-screen",
        startup_after_the_init_frame_inhibited: "frame-inhibited",
        startup_after_the_init_startup_hook_inhibits: "startup-hook-inhibits",
        startup_after_the_init_screen_directory: "screen-directory",
        startup_after_the_init_screen_keys: "screen-keys",
    }

    /// The GNU Lisp boot ends before `normal-top-level` (loadup.rs,
    /// deviation 3), so a world holds nothing of its builder's session: with
    /// the whole tree under the builder's HOME, which this test arranges, no
    /// `~' is cached from that HOME and `default-directory' stays absolute.
    /// The session then takes GNU's steps under its own HOME and locale
    /// (`GNU_SESSION_STEPS'): its directory is still there, its per-user
    /// directory is under its HOME, and its coding systems are its locale's.
    #[test]
    fn a_boot_under_home_keeps_nothing_of_the_builders_session() {
        let (booted, started) = on_evaluator(|| {
            let dir = lisp_dir().canonicalize().unwrap();
            let builder = dir.ancestors().nth(2).unwrap().to_string_lossy().into_owned();
            let mut vm = Vm::new();
            vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
            vm.eval_source(&format!("(setq process-environment (cons {} process-environment))", lisp_string(&format!("HOME={builder}")))).unwrap();
            let loadup = initialize_chain(&mut vm, Launch::GnuOnly, None, &dir).unwrap();
            install_session_definitions(&mut vm, Launch::GnuOnly, &dir).unwrap();
            let state = "(list (string-prefix-p (expand-file-name \"~\") default-directory) (file-name-absolute-p default-directory) \
                          (string-prefix-p \"~\" default-directory) abbreviated-home-dir command-line-processed)";
            let booted = printed(&mut vm, state);
            private_home(&mut vm, "boot-under-home");
            vm.eval_source("(setq process-environment (append '(\"LANG=en_US.UTF-8\" \"LC_ALL\" \"LC_CTYPE\") process-environment))").unwrap();
            resume_loadup(&mut vm, Launch::GnuOnly, loadup).unwrap();
            (booted, printed(&mut vm, "(list (file-directory-p default-directory) (string-prefix-p \"~\" default-directory) command-line-processed \
                                             (string-prefix-p (expand-file-name \"~\") (expand-file-name user-emacs-directory)) \
                                             eol-mnemonic-dos current-locale-environment locale-coding-system)"))
        });
        assert_eq!(booted, "(t t nil nil nil)", "the boot: under HOME, absolute, no ~, no cached home, no command line");
        assert_eq!(started, "(t nil t t \"(DOS)\" \"en_US.UTF-8\" utf-8-unix)",
                   "the session: its directory, no ~, GNU's steps under its own HOME and locale");
    }

    /// `--loadup` on this tree: it runs the batch package runner's chain,
    /// every load site of lisp/session/romacs-loadup-bootstrap.el in order and each
    /// complete, then the interactive session; the window keeps a mode line
    /// and a cursor, and GNU's commands run the journey keys.
    #[test]
    fn loadup_launch_runs_the_shared_chain_and_keeps_a_cursor() {
        let (rows, complete, sites, mode_line, keys, live, ran, bundled) = on_evaluator(|| {
            let (mut vm, loadup) = crate::test_world::chain(crate::test_world::Boot { echo_area: true, ..crate::test_world::Boot::LOADUP });
            private_home(&mut vm, "shared-chain");
            let started = resume_loadup(&mut vm, Launch::Loadup, loadup).unwrap();
            finish_loadup(&mut vm, &started).unwrap();
            let loadup = started.loadup.as_ref().unwrap();
            let rows: Vec<String> = loadup.rows.iter().map(|r| r.site.name.clone()).collect();
            // A nested file of the Lisp tree is named from its directory, as a row is.
            let nested: Vec<&str> = loadup.rows.iter().flat_map(|r| &r.nested).map(|n| n.0.as_str()).collect();
            assert!(nested.contains(&"emacs-lisp/pcase.el"), "{}", loadup.table());
            let tree = lisp_dir().canonicalize().unwrap().to_string_lossy().into_owned();
            assert!(!nested.iter().any(|n| n.starts_with(&tree)), "{}", loadup.table());
            let complete = (loadup.complete(), loadup.form_failures.len(), printed(&mut vm, "(list noninteractive (featurep 'romacs-loadup-bootstrap) (display-graphic-p))"));
            let text = std::fs::read_to_string(loadup_bootstrap(&lisp_dir())).unwrap();
            let sites: Vec<String> = crate::loadup::load_sites(&text).unwrap().1.into_iter().map(|s| s.name).collect();
            let snapshot = vm.frame_snapshot(1200, 800).unwrap();
            let mode_line = snapshot.windows[0].snapshot.mode_line.is_some();
            // The session's bindings, read where no screen keymap shadows
            // them (*Romacs* binds keys of its own).
            let keys: Vec<(bool, String)> = started.bindings.iter().map(|b| {
                let v = vm.eval_source(&format!("(with-current-buffer \"*scratch*\" (key-binding {}))", b.key)).unwrap();
                (b.gnu_defined, v.display().unwrap())
            }).collect();
            // The live path after loadup: the host's selection query, then
            // keys through the same dispatch the GUI uses.
            let ask = |vm: &mut Vm, source: &str| match vm.eval_source(source) {
                Ok(v) => v.display().unwrap(),
                Err(error) => format!("ERR {error}"),
            };
            let gnosis = lisp_dir().canonicalize().unwrap().join("packages/gnosis");
            let bundled = ask(&mut vm, &format!("(and (member {} load-path) t)", lisp_string(&gnosis.to_string_lossy())));
            let mut live = vec![ask(&mut vm, SELECTED_TAIL)];
            let (mut commands, mut presentation) = (crate::command::Commands::default(), crate::presentation::Presentation::default());
            let mut press = |vm: &mut Vm, keys: &[i64]| -> Vec<String> {
                keys.iter().filter_map(|k| presentation.command(vm, &mut commands, romacs_vm::CommandEvent::Character(*k)).unwrap())
                    .map(|o| format!("{}{}", o.command.unwrap_or_default(), o.signal.map(|s| format!(" SIGNAL {}", s.condition)).unwrap_or_default()))
                    .collect()
            };
            let mut ran = vec![];
            for keys in [&[24, 50][..], &[24, 51], &[24, 111], &[24, 49]] {
                ran.extend(press(&mut vm, keys));
                live.push(ask(&mut vm, "(length (romacs-gui-leaves (romacs-gui-root)))"));
            }
            // The startup screen is read-only; evaluate in *scratch*.
            vm.eval_source("(progn (switch-to-buffer \"*scratch*\") (goto-char (point-max)))").unwrap();
            ran.extend(press(&mut vm, &[40, 43, 32, 49, 32, 50, 41, 24, 5]));
            live.push(ask(&mut vm, "(let ((old (current-buffer))) (set-buffer (window-buffer (minibuffer-window))) (prog1 (buffer-string) (set-buffer old)))"));
            vm.collect_garbage();
            live.push(ask(&mut vm, SELECTED_TAIL));
            (rows, complete, sites, mode_line, keys, live, ran, bundled)
        });
        assert_eq!(rows, sites);
        assert_eq!(complete, (sites.len(), 0, "(nil t t)".to_owned()), "every site complete, no form failed, an interactive graphical session");
        assert!(mode_line, "the default window has no mode line, so layout would draw no cursor");
        for (gnu, command) in keys {
            assert_eq!(gnu, !command.starts_with("romacs-"), "{command}");
        }
        // The startup screen's one window; C-x 2, C-x 3 split, C-x o moves,
        // C-x 1 leaves one; C-x C-e evaluates; all with GNU's window.el loaded.
        // romacs' bundled Lisp follows GNU's installed load-path.
        assert_eq!(bundled, "t", "lisp/packages/gnosis not on load-path after loadup");
        assert_eq!(live, ["1", "2", "3", "3", "1", r#""3 (#o3, #x3, ?\\C-c)""#, "1"], "{ran:?}");
        assert!(ran.iter().all(|r| !r.contains("SIGNAL")), "{ran:?}");
        assert!(ran.contains(&"eval-last-sexp".to_owned()), "{ran:?}");
    }

    /// `--loadup`'s graphic session measures its one font, the frame's
    /// canonical character: `window-font-width' and `window-font-height',
    /// which read `font-info' on a multi-font display, are the frame's
    /// character size as pinned GNU pgtk's are for its default font (10 and
    /// 25 for Iosevka-14), for every face as for `default', a font that
    /// does not open has no information, and isearch, which sizes its
    /// prompt by them, finds as GNU's does.
    #[test]
    fn loadup_measures_the_frame_font_for_isearch() {
        let answer = on_evaluator(|| {
            let (mut vm, loadup) = crate::test_world::chain(crate::test_world::Boot { frame: (1200, 800, 25, 10), ..crate::test_world::Boot::LOADUP });
            private_home(&mut vm, "font-info");
            let started = resume_loadup(&mut vm, Launch::Loadup, loadup).unwrap();
            finish_loadup(&mut vm, &started).unwrap();
            printed(&mut vm, "(list (display-multi-font-p) (window-font-width) (window-font-height)
                (aref (font-info (face-font 'default)) 11) (font-info \"-no-such-font-*\")
                (window-font-width nil 'fixed-pitch) (window-font-height nil 'bold) (face-font 'italic nil ?a)
                (with-temp-buffer (switch-to-buffer (current-buffer)) (insert \"abc steam def\") (goto-char 1)
                  (isearch-mode t) (isearch-process-search-string \"steam\" \"steam\") (isearch-done) (point)))")
        });
        assert_eq!(answer, "(t 10 25 10 nil 10 25 \"tty\" 10)");
    }

    /// `--loadup` with no launch font: the default face is Romacs's own
    /// size, 14 points, through the chain's headless faces and the graphical
    /// session, whatever the frame's cell was, and the delayed settings are an
    /// interactive session's, under its user directory, as GNU's startup
    /// computes them.
    #[test]
    fn loadup_session_keeps_the_default_font_and_takes_interactive_settings() {
        let (launch, session, settings, values) = on_evaluator(|| {
            let mut vm = Vm::new();
            vm.set_frame_geometry(1200, 800, 20, 10).unwrap();
            let home = private_home(&mut vm, "session");
            let launch = vm.display_default_face().unwrap();
            let started = initialize_loadup(&mut vm, Launch::Loadup, None).unwrap();
            finish_loadup(&mut vm, &started).unwrap();
            let session = vm.display_default_face().unwrap();
            let config = lisp_string(&format!("{}/config/romacs/", home.display()));
            let settings = printed(&mut vm, &format!(
                "(list global-font-lock-mode blink-cursor-mode
                       (equal (expand-file-name abbrev-file-name) (concat {config} \"abbrev_defs\"))
                       (equal auto-save-list-file-prefix (concat {config} \"auto-save-list/.saves-\")))"));
            let values = printed(&mut vm, "(format \"%s %s\" abbrev-file-name auto-save-list-file-prefix)");
            (launch, session, settings, values)
        });
        assert!((session.pixel_size - FOURTEEN_POINTS).abs() < 0.01, "{launch:?} at launch, {session:?} in the session");
        assert_eq!(settings, "(t t t t)", "{values}");
    }

    /// A face defined after the launch font, a package's settings theme
    /// enabled (`use-package''s, for `:custom-face'), and the library that
    /// enables it leave the default face's realised font and the stock
    /// theme alone, as in GNU: only a colour scheme replaces the stock
    /// theme.
    #[test]
    fn faces_and_settings_themes_after_launch_keep_the_default_face() {
        let (before, after, themes) = on_evaluator(|| {
            let (mut vm, loadup) = crate::test_world::chain(crate::test_world::Boot::LOADUP);
            private_home(&mut vm, "late-faces");
            let started = resume_loadup(&mut vm, Launch::Loadup, loadup).unwrap();
            finish_loadup(&mut vm, &started).unwrap();
            let before = vm.display_default_face().unwrap();
            vm.eval_source("(progn (defface romacs-late-face '((t :foreground \"red\" :weight bold)) \"A late face.\")
                (require 'use-package-core)
                (custom-declare-theme 'romacs-late-settings nil)
                (custom-theme-set-faces 'romacs-late-settings '(romacs-late-face ((t :slant italic))))
                (enable-theme 'romacs-late-settings))").unwrap();
            let after = vm.display_default_face().unwrap();
            (before, after, printed(&mut vm, "(and (memq 'default custom-enabled-themes) t)"))
        });
        assert_eq!(after, before);
        assert_eq!(themes, "t");
    }

    /// `--loadup` visiting a Lisp file: its first redisplay runs jit-lock
    /// through `fontification-functions` over the rows the window shows, so
    /// the snapshot carries font-lock's faces with no `font-lock-ensure`;
    /// text beyond the window stays unfontified, and an unchanged redisplay
    /// calls nothing.
    #[test]
    fn loadup_redisplay_fontifies_a_visited_lisp_file_through_jit_lock() {
        let (before, first, second, state, keyword) = on_evaluator(|| {
            let (mut vm, loadup) = crate::test_world::chain(crate::test_world::Boot::LOADUP);
            private_home(&mut vm, "jit-lock");
            let started = resume_loadup(&mut vm, Launch::Loadup, loadup).unwrap();
            finish_loadup(&mut vm, &started).unwrap();
            let subr = std::fs::read_to_string(lisp_dir().join("subr.el")).unwrap();
            let lines: Vec<&str> = subr.lines().take(2000).collect();
            let dir = scratch_lisp("jit-lock-visit", &[("sample.el", &(lines.join("\n") + "\n"))]);
            visit_files(&mut vm, &[dir.join("sample.el")]).unwrap();
            vm.eval_source("(progn (setq romacs-jit-log nil)
                (advice-add 'jit-lock-function :before (lambda (pos) (setq romacs-jit-log (cons pos romacs-jit-log)))))").unwrap();
            let shown = "(with-current-buffer \"sample.el\" (list major-mode font-lock-mode (and (memq 'jit-lock-function fontification-functions) t) (next-single-property-change 1 'face)))";
            let before = printed(&mut vm, shown);
            let frame = vm.frame_snapshot(1200, 800).unwrap();
            let first = printed(&mut vm, "(reverse romacs-jit-log)");
            vm.frame_snapshot(1200, 800).unwrap();
            let second = printed(&mut vm, "(reverse romacs-jit-log)");
            let state = printed(&mut vm, "(with-current-buffer \"sample.el\"
                (let* ((window (get-buffer-window)) (start (window-start window))
                       (shown (save-excursion (goto-char start) (forward-line 40) (point))))
                  (list (= start 1) (get-text-property 1 'fontified)
                        (< (next-single-property-change 1 'fontified nil (point-max)) (+ shown jit-lock-chunk-size))
                        (get-text-property (1- (point-max)) 'fontified)
                        (seq-every-p (lambda (pos) (< pos shown)) romacs-jit-log)
                        (save-excursion (goto-char 1) (search-forward \"(defmacro\") (get-text-property (- (point) 8) 'face)))))");
            let window = frame.windows.iter().map(|w| &w.snapshot).find(|w| w.text.utf8.starts_with(";;; subr.el")).unwrap();
            let at = window.text.utf8.find("(defmacro").unwrap() + 1;
            let run = window.text.face_runs.iter().find(|run| run.bytes.contains(&at)).unwrap();
            let keyword = window.faces[run.face.0 as usize].foreground != window.faces[0].foreground;
            (before, first, second, state, keyword)
        });
        assert_eq!(before, "(emacs-lisp-mode t t nil)");
        assert_ne!(first, "nil", "redisplay ran no fontification");
        assert_eq!(second, first, "an unchanged redisplay fontified again");
        assert_eq!(state, "(t t t nil t font-lock-keyword-face)");
        assert!(keyword, "the snapshot shows `(defmacro' in the default face");
    }
}

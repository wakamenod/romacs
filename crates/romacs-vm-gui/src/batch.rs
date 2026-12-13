//! Headless editor host for source-loaded Lisp tests and development probes,
//! and GNU's `emacs --batch'.
//!
//! A GNU batch session boots from its own world (`romacs_vm::world`): the
//! VM at GNU's dump point, the batch chain's loadup without its startup
//! steps ([`chain`], `romacs--dumping`), keyed by this executable and
//! [`recipe`], in `--world-store`, else `ROMACS_WORLD_STORE` ([`STORE_ENV`]),
//! else the user's cache (`world::default_store`) when that exists, unless
//! ROMACS_WORLD=off. It
//! holds nothing of its builder's HOME, per-user directory or locale: each
//! restored session takes the startup steps in its own process
//! (`romacs-world-restart`), so one world serves every HOME and locale of
//! the same user.
//!
//! A session that names no store restores the installation's world first,
//! `EXECUTABLE.worlds` beside the executable, when one was prepared there
//! (`--world-build --batch`; the curl installer prepares none): it only
//! reads that store, writing no lock, use stamp or digest there. Then the
//! user's store. No session is slower
//! than a boot from source: one whose world is missing or stale boots the
//! chain from source while a detached builder, under the world's lock,
//! prepares it for the next; a session in a fresh HOME makes no store at
//! all. `--world-build` prepares the batch world beside the GUI's. The
//! batch world is not the GUI's: their recipes differ, so neither restores
//! the other's, and `prune` bounds each family alone.
use romacs_vm::Vm;
use romacs_vm::world::store::{Launch, World};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};

/// `--batch ROMACS_LISP_DIRECTORY [--init-file FILE]' runs the forms on stdin
/// over Romacs's own Lisp; any other `--batch' command line is GNU's
/// ([`run_emacs`]). QUICK is a `-Q' before `--batch', STORE a
/// `--world-store' before it.
pub fn run(args: Vec<String>, quick: bool, store: Option<PathBuf>) -> Result<(), String> {
    let own = matches!(args.as_slice(), [dir] | [dir, _, _] if std::path::Path::new(dir).is_dir())
        && (args.len() == 1 || args[1] == "--init-file");
    if !own { return run_emacs(args, quick, store); }
    let init = args.get(2).map(PathBuf::from);
    let root = PathBuf::from(&args[0]).canonicalize().map_err(|error| error.to_string())?;
    let mut source = String::new();
    std::io::stdin().read_to_string(&mut source).map_err(|error| error.to_string())?;
    if source.trim().is_empty() { return Err("batch input is empty".into()); }
    super::spawn_evaluator(move || {
        let mut vm = Vm::new();
        vm.set_frame_geometry(1000, 700, 20, 10)?;
        attach_cells(&mut vm);
        super::startup::initialize_files_from_sources(&mut vm, &[], &root)?;
        // A file of Romacs's Lisp that signalled, which a session goes on
        // without, fails a headless run: each, with its file and line.
        let noted = super::startup::noted_lisp_errors(&mut vm)?;
        if !noted.is_empty() {
            return Err(noted.iter().filter_map(|error| error["error"].as_str()).collect::<Vec<_>>().join("\n"));
        }
        if let Some(path) = init && !super::user_init::load(&mut vm, &path)? {
            return Err(format!("Explicit init file does not exist: {}", path.display()));
        }
        let value = vm.eval_source(&source)?.display()?;
        println!("{value}");
        vm.shutdown_background_processes()
    })?.join().map_err(|_| "batch evaluator panicked".to_owned())?
}

/// Lay VM's windows out as paint does, in its frame's character cells
/// (`LayoutEngine::cells`): a batch session's rows, columns and motion
/// are the layout's, and it opens no font.
pub(super) fn attach_cells(vm: &mut Vm) {
    let (line, column) = vm.canonical_cell();
    let engine = romacs_layout::LayoutEngine::cells(line, column);
    vm.set_layout_host(Some(Box::new(super::measure::Host { engine: std::rc::Rc::new(std::cell::RefCell::new(engine)) })));
}

/// GNU's `emacs --batch ARGS': the GNU-loadup chain `--loadup' shares with
/// the batch package runner, then startup.el's `command-line' as a batch
/// session takes it: the leading options it consumes, no init file and no
/// packages (startup.el:1367), the end of initialization
/// (`romacs--after-init'), then `command-line-1' over the rest (`-L',
/// `-l', `-f', `--eval' and the others), then `(kill-emacs t)'
/// (startup.el:1748-1751), all of it under `top-level''s catch, as GNU's
/// `top_level_1` evaluates `normal-top-level'. An error that reaches top
/// level goes to `command-error-function' as keyboard.c cmd_error sends it,
/// whose batch default prints it and ends the session with status 255;
/// top_level_1's handler is GNU's C `error', so the debugger may run first.
/// A throw to `top-level' abandons the rest and enters the command loop at
/// depth 0 (keyboard.c `command_loop`) under its own catch, as GNU's batch
/// does: a throw out of that loop ends the session normally. The VM up to
/// the chain's end is the batch world's ([`boot`]).
fn run_emacs(args: Vec<String>, quick: bool, store: Option<PathBuf>) -> Result<(), String> {
    let store = batch_store(store, |name| std::env::var_os(name));
    let (quick, args) = command_line_options(args, quick);
    configure_compiled_lisp(store.as_deref(), false, None);
    super::spawn_evaluator(move || -> Result<(), String> {
        let mut vm = boot(store, false)?;
        attach_cells(&mut vm);
        // Pages for agents and tests, headless; the helper starts at the
        // first page. The session ends by `exit', which drops nothing, so
        // its hook ends the helper.
        let browser = romacs_vm_gui::browser_service::Service::new(std::sync::Arc::new(|| {}));
        let browser_end = browser.shutdown_handle();
        vm.set_browser_host(Some(Box::new(browser)));
        vm.set_session_host(Some(Box::new(move |code| {
            use std::io::Write;
            browser_end.run();
            let _ = std::io::stdout().flush();
            let _ = std::io::stderr().flush();
            std::process::exit(code)
        })));
        let args: Vec<String> = args.iter().map(|arg| super::startup::lisp_string(arg)).collect();
        vm.eval_source(&format!("(romacs--batch-top-level {} '({}))", if quick { "t" } else { "nil" }, args.join(" ")))?;
        Err("kill-emacs returned".into())
    })?.join().map_err(|_| "batch evaluator panicked".to_owned())?
}

/// The world store a batch session that names none on its command line
/// takes from its environment: what a test runner hands the sessions its
/// tests start, which inherit it, as its hosts take `--world-store`.
const STORE_ENV: &str = "ROMACS_WORLD_STORE";

/// A batch session's store: GIVEN by `--world-store`, else the one
/// [`STORE_ENV`] names in GET's environment, absolute as `--world-store`
/// makes it; none when that is unset or empty.
fn batch_store(given: Option<PathBuf>, get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    given.or_else(|| std::path::absolute(get(STORE_ENV).filter(|store| !store.is_empty())?).ok())
}

/// The environment variables a compile process takes from the session that
/// starts it. Every other one has the compile environment's own value
/// ([`compile_environment`]), the same in every session, so the compile
/// identity binds it and a compile's reads of it are no inputs.
const COMPILE_INHERITS: [&str; 4] = ["PATH", "LD_LIBRARY_PATH", "ROMACS_RUNTIME_ROOT", "ROMACS_LISP_DIR"];
/// The compiled-Lisp store a compile process publishes in, as the session
/// that started it named it.
const COMPILE_STORE: &str = "ROMACS_COMPILED_LISP_STORE";

/// A compile process's whole environment, for the store STORE: the
/// [`COMPILE_INHERITS`] names, a HOME and temporary directory of its own
/// in the store (HOME is its working directory too), the C.UTF-8 locale
/// and compiled Lisp on. It is the compile world's too, which a compile
/// process builds, so the compile identity asks that world's environment
/// records of it; what differs from one compile to the next (the file
/// compiled, the process that started it: `compiled_lisp::compile_command`)
/// is no part of it. None of the user's HOME, XDG directories, locale or identity
/// reaches a compile, as none reaches GNU's installed `.elc`
/// files, which `make` compiled: what a compile makes of a file is the
/// same under every HOME, and every HOME shares it.
fn compile_environment(store: &Path) -> Vec<(OsString, OsString)> {
    COMPILE_INHERITS.iter()
        .filter_map(|name| Some((OsString::from(name), std::env::var_os(name)?)))
        .chain([("HOME".into(), store.join("home").into()), ("TMPDIR".into(), store.join("tmp").into()),
                ("LANG".into(), "C.UTF-8".into()), (COMPILE_STORE.into(), store.into()),
                ("ROMACS_COMPILED_LISP".into(), "on".into())])
        .collect()
}

/// The compiled-Lisp store, and whether this process may compile into it:
/// the one [`COMPILE_STORE`] names (a compile process's); else `lisp/`
/// beside a named world store WORLDS, when that exists; else the
/// installation's, `EXECUTABLE.lisp/` beside the executable, which every
/// HOME shares as it shares GNU's installed `.elc` files, or the user's
/// cache when the installation's cannot be made. Only a user with a world
/// store compiles, or an INTERACTIVE session, which makes one as it starts:
/// a batch session in a fresh HOME reads what is compiled and loads the
/// rest from source, as GNU does without `.elc` files.
fn compiled_store(worlds: Option<&Path>, interactive: bool) -> Option<(PathBuf, bool)> {
    if let Some(store) = std::env::var_os(COMPILE_STORE) { return Some((store.into(), true)); }
    let made = |store: &Path| interactive || store.is_dir();
    if let Some(worlds) = worlds { return made(worlds).then(|| (worlds.with_file_name("lisp"), true)); }
    let user = super::world::default_store(|name| std::env::var_os(name)).filter(|store| made(store));
    let installed = beside_executable("lisp")?;
    // Made, or found made as a directory by a session starting beside this
    // one: whoever comes first, both use the installation's store.
    let private = |dir: &Path| {
        use std::os::unix::fs::DirBuilderExt;
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) { Ok(()) } else { Err(e) }
            }
            other => other,
        }
    };
    if installed.is_dir() || (user.is_some() && private(&installed).is_ok()) {
        return Some((installed, user.is_some()));
    }
    user.map(|worlds| (worlds.with_file_name("lisp"), true))
}

/// Load compiled Lisp in this process (`romacs_vm::compiled_lisp`) when
/// it is asked for (by default in an INTERACTIVE session) and worlds can
/// be made ([`worlds_unavailable`]), from the store [`compiled_store`] finds (WORLDS is a
/// `--world-store` given). A compile process restores the compile world,
/// the batch world of the compile environment in the store's `worlds/`,
/// and that world's identity keys every artifact. An interactive session
/// never waits for a compile: a load with no artifact reads source and the
/// session compiles the file in the background (lisp/session/romacs-precompile.el).
/// COMPILING is the file a compile process compiles.
pub fn configure_compiled_lisp(worlds: Option<&Path>, interactive: bool, compiling: Option<&Path>) {
    if !romacs_vm::compiled_lisp::requested(interactive) || worlds_unavailable().is_some() { return; }
    let Some((store, compiles)) = compiled_store(worlds, interactive) else { return };
    configure_store(store, compiles, interactive, compiling);
}

/// Load compiled Lisp in a worker isolate from STORE, the store its
/// spawner, an interactive session, loads from (`isolate-compiled-store`),
/// without ever compiling into it. A miss reads source; the spawner's
/// background compiles reach every file of the installation's trees in
/// time.
pub fn configure_worker_compiled_lisp(store: PathBuf) {
    if !romacs_vm::compiled_lisp::requested(true) || worlds_unavailable().is_some() { return; }
    configure_store(store, false, true, None);
}

/// Why this process can have no worlds, and so no compile world to key
/// compiled Lisp by: worlds are off (`ROMACS_WORLD`), or its heap is no world
/// arena, which no image maps into (`World::launch` boots such a process
/// from source). Compiled Lisp is off then, as no compile identity can be
/// had. None when it can have them.
fn worlds_unavailable() -> Option<&'static str> {
    if romacs_vm::world::store::disabled() {
        Some("worlds are off (ROMACS_WORLD=off)")
    } else if !romacs_vm::world::arena::active() {
        Some("no world arena: this process's heap cannot hold a world image")
    } else {
        None
    }
}

/// The installation's Lisp trees, every directory of it a session loads
/// Lisp from by name: DIR, its lisp/ (canonical), with its bundled
/// `load-path' (each walked whole), and the installation's themes,
/// `custom-theme-load-path''s `t': the themes/ of `data-directory', the
/// etc/ of RUNTIME_ROOT (forwarded.rs), which every session loads its stock
/// theme from, wherever ROMACS_LISP_DIR puts lisp/. Canonical, as DIR is and
/// as a load names its file, through a symlinked runtime root too.
fn installation_lisp(dir: &Path, runtime_root: &Path) -> Vec<PathBuf> {
    let mut trees = vec![dir.to_owned()];
    trees.extend(super::startup::bundled_load_path(dir).unwrap_or_default());
    let themes = romacs_vm::host::canonicalize(runtime_root.join("etc/themes"));
    trees.extend(themes.ok().filter(|themes| themes.is_dir()));
    trees
}

/// Load compiled Lisp from STORE; COMPILES when this process may compile
/// into it; DEFER_MISSES when no load may wait for a compile; COMPILING,
/// the file a compile process compiles.
fn configure_store(store: PathBuf, compiles: bool, defer_misses: bool, compiling: Option<&Path>) {
    let Ok(dir) = super::startup::lisp_root(&super::startup::lisp_dir()) else { return };
    let Ok(exe) = std::env::current_exe() else { return };
    // The tree the Lisp lies in, by its true name (DIR is canonical): the
    // directory holding it as `lisp/` beside `etc/`, as every runtime tree
    // does, however it was named (ROMACS_LISP_DIR, as tools/test-ert names
    // it, or the executable's place). Artifacts and the compile identity name
    // its files relative to it (`compiled_lisp::Config::root`). A Lisp tree
    // with no such tree around it: every file by its path.
    let root = tree_root(&dir);
    let runtime = installation_lisp(&dir, &romacs_vm::host::runtime_root());
    let environment = compile_environment(&store);
    let recipe = recipe(&dir);
    let worlds = store.join("worlds");
    let made = |name| { use std::os::unix::fs::DirBuilderExt; std::fs::DirBuilder::new().recursive(true).mode(0o700).create(store.join(name)).is_ok() };
    let compiler = if compiles && made("home") && made("tmp") {
        vec![exe.into(), "--world-store".into(), worlds.clone().into(), "--compile-lisp".into()]
    } else {
        vec![]
    };
    let compile_processes = environment.clone();
    romacs_vm::compiled_lisp::configure(romacs_vm::compiled_lisp::Config {
        compiler,
        environment,
        inherited: &COMPILE_INHERITS,
        defer_misses,
        store,
        // What an artifact is computed from, wherever this executable and
        // its Lisp tree lie: this build's inputs (`ROMACS_BUILD_ID`, build.rs),
        // the libraries it loaded, the compile world's geometry and the Lisp
        // its build read, named relative to the tree. Not the executable's
        // file: two builds of one commit differ there (romacs#277). The world
        // is made once (its key still binds the executable).
        //
        // Which manifest names the Lisp. A process that restored the compile
        // world (a compile process) takes the manifest of the image it runs
        // (`RESTORED`), unchecked: the key then labels what it compiles with
        // the code that compiled it, whatever was published since. If a
        // preloaded file changed, that key is one no loader's matches, which
        // costs an unused artifact, never a wrong load. Any other process
        // (a source boot, a session, a tree's process) loads what was
        // compiled, so it takes the published manifest checked against the
        // files now (`World::lisp_files_digest`): a changed file gives no
        // identity, and the load compiles, which rebuilds the world. Its
        // environment records are asked of the compile environment, where
        // the world is built and restored, not of this process's: a
        // session's or an installer's LOGNAME is none of a compile's.
        //
        // A store the compile world cannot live in (a path through a
        // symlink, say) or a library that cannot be identified gives none
        // for good; no compile world published yet gives none for now.
        identity: Box::new({
            let world = std::sync::OnceLock::new();
            let roots: Vec<PathBuf> = root.iter().cloned().collect();
            let environment = compile_processes;
            move || {
                use romacs_vm::compiled_lisp::NoIdentity;
                let world = world.get_or_init(|| World::new(worlds.clone(), recipe.clone()).map_err(|e| e.to_string())).as_ref()
                    .map_err(|why| NoIdentity::Unavailable(format!("no compile world in {}: {why}", worlds.display())))?;
                let (source, lisp) = compile_lisp_digest(world, &roots, &environment, RESTORED.get());
                diagnose(&serde_json::json!({"compile_identity": source, "lisp": lisp}));
                let lisp = lisp.ok_or(NoIdentity::Pending)?;
                let libraries = romacs_vm::world::store::libraries_identity()
                    .map_err(|why| NoIdentity::Unavailable(format!("no compile identity: {why}")))?;
                Ok(format!("compile build {} libraries {libraries} {GEOMETRY} lisp {lisp}", env!("ROMACS_BUILD_ID")))
            }
        }),
        runtime,
        root,
    }, compiling);
}

/// `--compile-lisp FILE`: a compile process. The batch session's VM, with
/// the session's `load-path` (`compiled_lisp::LOAD_PATH`), compiles FILE
/// and publishes its artifact, whose path the last line of standard
/// output names. A FILE that failed to compile, now or when the held
/// artifact was made, exits with `COMPILE_FAILED_EXIT`, its record
/// written: it loads as source. With no compile world to key the compile
/// by, it exits with `NO_COMPILE_WORLD_EXIT`.
pub fn compile_lisp(file: PathBuf, store: Option<PathBuf>) -> Result<(), String> {
    let file = std::path::absolute(&file).map_err(|e| e.to_string())?;
    if let Some(home) = std::env::var_os("HOME") { std::env::set_current_dir(home).map_err(|e| e.to_string())?; }
    configure_compiled_lisp(store.as_deref(), false, Some(&file));
    let status = super::spawn_evaluator(move || -> Result<i32, String> {
        let mut vm = boot(store, true)?;
        attach_cells(&mut vm);
        if romacs_vm::compiled_lisp::no_compile_world() {
            eprintln!("romacs-compile: {}: no compile world", file.display());
            return Ok(romacs_vm::compiled_lisp::NO_COMPILE_WORLD_EXIT);
        }
        // A tree's compile (none given) keeps the chain's own.
        if let Ok(path) = std::env::var(romacs_vm::compiled_lisp::LOAD_PATH)
            && !path.is_empty()
        {
            let dirs: Vec<PathBuf> = path.lines().map(PathBuf::from).collect();
            vm.set_load_path(&dirs)?;
        }
        let load_path = vm.compile_load_path()?;
        let (artifact, held, failed) = vm.compile_lisp_file(&file)?;
        vm.shutdown_background_processes()?;
        // For a person reading the compile log; the process that started this
        // one reads its record alone. The tree's compile checks what it finds
        // on the same `load-path'.
        println!("romacs-compile: {} {}", if held { "held" } else { "compiled" }, artifact.display());
        romacs_vm::compiled_lisp::write_record(&artifact, held, load_path)?;
        Ok(if failed.is_some() { romacs_vm::compiled_lisp::COMPILE_FAILED_EXIT } else { 0 })
    })?.join().map_err(|_| "compile process panicked".to_owned())??;
    if status != 0 {
        std::process::exit(status);
    }
    Ok(())
}

/// `--compile-lisp-tree [--jobs N]`: compile the installation's Lisp
/// trees into its store ahead of use (`compiled_lisp::compile_tree`), N
/// compile processes at a time, as an interactive session of this
/// installation would compile them, and print the summary as JSON. Fails
/// when compiled Lisp is off, the store is unusable, a file's compile
/// process failed or its artifact did not survive the store's maintenance,
/// or the tree's artifacts exceed the store's budget. A run whose only
/// faults are files that failed to compile (their artifacts say so, and
/// they load as source) exits with status 2, for the installer to judge.
pub fn compile_lisp_tree(jobs: usize) -> Result<(), String> {
    if let Some(why) = worlds_unavailable() {
        return Err(format!("compiled Lisp is off in this process: {why}"));
    }
    configure_compiled_lisp(None, true, None);
    let summary = romacs_vm::compiled_lisp::compile_tree(jobs)?;
    println!("{summary}");
    let empty = |field: &str| summary[field].as_array().is_none_or(Vec::is_empty);
    if !empty("failed") || !empty("lost") {
        return Err("some files of the tree have no usable artifact (see the summary)".into());
    }
    if summary["over_budget"] == true {
        return Err("the tree's artifacts exceed the compiled-Lisp store's budget (see the summary)".into());
    }
    if !empty("errors") {
        eprintln!("romacs-compile: some files of the tree failed to compile and load as source (see the summary)");
        std::process::exit(romacs_vm::compiled_lisp::COMPILE_FAILED_EXIT);
    }
    Ok(())
}

/// The installation's directory `EXECUTABLE.SUFFIX` beside this executable.
pub(crate) fn beside_executable(suffix: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.with_file_name(format!("{}.{suffix}", exe.file_name()?.to_string_lossy())))
}

/// Say WHAT on stderr when a harness asks why a session booted as it did
/// (`ROMACS_DIAGNOSTICS=1`): otherwise a batch session is as quiet as GNU's.
fn diagnose(what: &serde_json::Value) {
    if std::env::var_os("ROMACS_DIAGNOSTICS").is_some_and(|v| v == "1") {
        romacs_vm::host::event_line("romacs-world", what);
    }
}

/// A restored VM made this process's: its startup steps taken
/// (`romacs-world-restart`), and the errors of Romacs's Lisp its world's
/// build noted said on stderr, as a boot from source says them: unless
/// that is the compile log, which its build's said them in.
fn restarted(mut vm: Vm) -> Result<Vm, String> {
    vm.world_reinit();
    if !romacs_vm::compiled_lisp::nested() {
        super::startup::say_noted_lisp_errors(&mut vm)?;
    }
    vm.eval_source("(romacs-world-restart)")?;
    Ok(vm)
}

/// The tree the Lisp directory DIR lies in, by its true name (DIR is
/// canonical): the directory holding it as `lisp/` beside `etc/`, as every
/// runtime tree does. None for a Lisp tree with no such tree around it.
fn tree_root(dir: &Path) -> Option<PathBuf> {
    dir.parent()
        .filter(|tree| dir.file_name().is_some_and(|n| n == "lisp") && tree.join("etc").is_dir())
        .map(Path::to_path_buf)
}

/// The digest of the Lisp compiled code made against WORLD (the compile
/// world) is keyed by, named relative to ROOTS, and which manifest gave it:
/// `restored`, the manifest of the world this process RESTORED, when that
/// is WORLD (a compile process), else `published`, WORLD's published
/// manifest checked against the files now, its environment records against
/// ENVIRONMENT, a compile process's (`configure_store` says why).
fn compile_lisp_digest(world: &World, roots: &[PathBuf], environment: &[(OsString, OsString)],
                       restored: Option<&(PathBuf, [u8; 32], serde_json::Value)>) -> (&'static str, Option<String>) {
    match restored {
        Some((store, key, manifest)) if *store == world.store && *key == world.key =>
            ("restored", romacs_vm::world::store::lisp_digest(manifest, roots)),
        _ => ("published", world.lisp_files_digest(roots, environment)),
    }
}

/// The world this process restored, by its store and key, with the manifest
/// of the image it runs: what compiled Lisp it makes is keyed by. A process
/// static, as the compiled-Lisp configuration is: that configuration, with
/// its identity, is made before `boot` runs (`compiled_lisp::configure`
/// reads the process while it is single threaded) and asked lazily by
/// loads long after, where `boot`'s result is out of reach.
static RESTORED: std::sync::OnceLock<(PathBuf, [u8; 32], serde_json::Value)> = std::sync::OnceLock::new();

/// The batch session's VM up to the chain's end: a world restored, then
/// this process's startup steps; else the chain from source, as a session
/// without worlds boots, while a builder prepares the world for the next
/// session ([`world`]), or, when WAIT (a compile process, whose world keys
/// what it compiles), once it has. With no STORE named, the installation's
/// world serves first ([`installed_world`]). A builder prunes the store,
/// builds the world and exits here.
fn boot(store: Option<PathBuf>, wait: bool) -> Result<Vm, String> {
    let dir = super::startup::lisp_root(&super::startup::lisp_dir())?;
    if store.is_none() && let Some(vm) = installed_world(&dir) {
        return restarted(*vm);
    }
    let launched = world(store, &dir).map(|world| (world.launch::<()>(|| builder_args(&world), wait, |_| {}), world));
    let Some((launched, world)) = launched else { return chain(&dir) };
    match launched {
        Launch::Restored { vm, manifest, .. } => {
            diagnose(&serde_json::json!({"mode": "restored", "store": world.store, "guard": format!("{:?}", romacs_vm::world::arena::executable_guard())}));
            let _ = RESTORED.set((world.store.clone(), world.key, manifest));
            restarted(*vm)
        }
        Launch::Build => {
            // Room for this world among its family's (its lock file there
            // makes it the current one), before the build begins; no other
            // family's world goes.
            match world.prune_family() {
                Ok(deleted) if deleted.is_empty() => {}
                Ok(deleted) => romacs_vm::host::event_line("romacs-world", &serde_json::json!({"event": "pruned", "worlds": deleted})),
                Err(error) => eprintln!("romacs-world: prune failed: {error}"),
            }
            let result = build(&world, &dir);
            match &result {
                Ok(len) => romacs_vm::host::event_line("romacs-world", &serde_json::json!({"event": "world-build", "ok": true, "image_bytes": len})),
                Err(error) => eprintln!("romacs-world: build failed: {error}"),
            }
            std::process::exit(if result.is_ok() { 0 } else { 1 })
        }
        Launch::Chain { reason } => {
            diagnose(&serde_json::json!({"mode": "source", "reason": reason}));
            chain(&dir)
        }
    }
}

/// The installation's batch world over the GNU Lisp in DIR, restored from
/// `EXECUTABLE.worlds` without writing there, when worlds are on and it is
/// usable now.
fn installed_world(dir: &Path) -> Option<Box<Vm>> {
    let store = beside_executable("worlds").filter(|store| store.is_dir() && !romacs_vm::world::store::disabled())?;
    match World::restore_read_only::<()>(&store, recipe(dir)) {
        Ok((_, vm, ())) => {
            diagnose(&serde_json::json!({"mode": "restored", "store": store, "installed": true, "guard": format!("{:?}", romacs_vm::world::arena::executable_guard())}));
            Some(vm)
        }
        Err(reason) => {
            diagnose(&serde_json::json!({"installed": store, "reason": reason}));
            None
        }
    }
}

/// `--world-build`'s batch half, beside the GUI's world: the batch world
/// in STORE made usable, unless the installation's serves this executable
/// already. The GUI's world is what the build is for: a batch world not captured
/// or failed is a warning, and its sessions boot from source.
pub fn prepare_beside(store: PathBuf) {
    let installed = super::startup::lisp_root(&super::startup::lisp_dir()).ok()
        .zip(beside_executable("worlds").filter(|store| store.is_dir()))
        .is_some_and(|(dir, installed)| World::ready_read_only(&installed, recipe(&dir)));
    if installed {
        romacs_vm::host::event_line("romacs-world", &serde_json::json!({"event": "batch-world", "skipped": "the installation's serves"}));
    } else if let Err(reason) = prepare(store) {
        romacs_vm::host::event_line("romacs-world", &serde_json::json!({"event": "batch-world", "ok": false, "warning": reason}));
    }
}

/// `--world-build` for a batch session: its world in STORE made usable,
/// built by a builder or waited for, as `world::prepare` makes the GUI's.
/// An installer names the installation's store, `EXECUTABLE.worlds`.
pub fn prepare(store: PathBuf) -> Result<(), String> {
    let dir = super::startup::lisp_root(&super::startup::lisp_dir())?;
    let world = World::new(store, recipe(&dir)).map_err(|e| e.to_string())?;
    match world.prepare(|| builder_args(&world), |_| {}) {
        Ok(manifest) => {
            romacs_vm::host::event_line("romacs-world", &serde_json::json!({"mode": "prepared", "launch": "batch", "key": manifest["key"],
                                                                         "lisp_errors": manifest["events"]["lisp_errors"]}));
            Ok(())
        }
        Err(reason) => Err(format!("batch world not prepared: {reason}")),
    }
}

/// The batch world over the GNU Lisp in DIR, in STORE (`--world-store`)
/// or the default store when that exists already: a session never waits
/// for a build, and one in a fresh HOME makes no store. None when worlds
/// are off, or the store cannot be used, which a named store says.
fn world(store: Option<PathBuf>, dir: &Path) -> Option<World> {
    if romacs_vm::world::store::disabled() { return None; }
    let named = store.is_some();
    let store = store.or_else(|| super::world::default_store(|name| std::env::var_os(name)).filter(|store| store.is_dir()))?;
    match World::new(store, recipe(dir)) {
        Ok(world) => Some(world),
        // The default store's session stays as quiet as GNU's.
        Err(reason) => {
            if named { romacs_vm::host::event_line("romacs-world", &serde_json::json!({"mode": "source", "reason": reason.to_string()})); }
            None
        }
    }
}

/// What keys a batch world beside the executable: the batch chain over
/// the GNU Lisp in DIR, on GNU batch's initial terminal frame, from this
/// executable's path (the family `prune` bounds). No environment: the
/// chain up to the dump point reads none of the user's directories or
/// locale, and what else of the environment it reads its records bind.
/// The batch world's frame: GNU batch's initial terminal frame, 80 columns
/// by 25 lines of 1x1 characters (ledger/divergences VM2-WIN5).
const GEOMETRY: &str = "geometry 80 25 1 1";

pub(crate) fn recipe(dir: &Path) -> Vec<String> {
    let exe = std::env::current_exe().map_or_else(|e| e.to_string(), |p| p.display().to_string());
    vec!["consumer romacs-vm-gui".into(), "launch batch".into(), format!("exe {exe}"), GEOMETRY.into(),
         format!("lisp {}", dir.display()), crate::startup::lisp_subdirs_recipe(dir)]
}

/// A builder's arguments for WORLD: its store, absolute, then `--batch'.
fn builder_args(world: &World) -> Vec<std::ffi::OsString> {
    vec!["--world-store".into(), world.store.clone().into(), "--batch".into()]
}

/// The batch chain from source: a VM on GNU batch's initial terminal
/// frame, 80 columns by 25 lines of 1x1 characters (ledger/divergences
/// VM2-WIN5), through the GNU-loadup chain over DIR and its startup
/// steps. What a session without a world boots, and what a batch world
/// holds up to the dump point.
fn chain(dir: &Path) -> Result<Vm, String> {
    let mut vm = Vm::new();
    vm.world_begin();
    vm.set_frame_geometry(80, 25, 1, 1)?;
    super::startup::drive_loadup(&mut vm, dir)?;
    Ok(vm)
}

/// The builder: the chain in build mode up to GNU's dump point, then the
/// world published. The image's length.
fn build(world: &World, dir: &Path) -> Result<usize, String> {
    world.begin_build().map_err(|e| e.to_string())?;
    romacs_vm::host::end_at_dump_point();
    world.build(|| {
        let mut vm = chain(dir)?;
        // Romacs's Lisp that failed in the build, for the manifest: each
        // session restored from the world says the same errors itself.
        let events = serde_json::json!({"lisp_errors": super::startup::noted_lisp_errors(&mut vm)?});
        Ok((vm, (), events))
    })
}

/// The leading options startup.el `command-line' consumes before
/// `command-line-1' (startup.el:1375-1440), as far as a batch session
/// heeds them: whether one was -Q, and the rest.
fn command_line_options(args: Vec<String>, mut quick: bool) -> (bool, Vec<String>) {
    let mut rest = args.into_iter().peekable();
    while let Some(arg) = rest.peek() {
        match arg.as_str() {
            "-Q" | "-quick" | "--quick" => quick = true,
            "-q" | "-no-init-file" | "--no-init-file" | "-no-site-file" | "--no-site-file"
            | "-no-x-resources" | "--no-x-resources" => {}
            _ => break,
        }
        rest.next();
    }
    (quick, rest.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ROMACS_WORLD_STORE` names a batch session's store when its command
    /// line names none, made absolute; unset or empty, it names none, and
    /// `--world-store` wins over it.
    #[test]
    fn the_environment_names_a_store_the_command_line_does_not() {
        let named = |given: Option<&str>, value: Option<&str>| {
            batch_store(given.map(PathBuf::from), |name| (name == STORE_ENV).then_some(value).flatten().map(OsString::from))
        };
        assert_eq!(named(None, Some("/run/worlds")), Some(PathBuf::from("/run/worlds")));
        let relative = named(None, Some("worlds")).unwrap();
        assert!(relative.is_absolute() && relative.ends_with("worlds"), "{relative:?}");
        assert_eq!(named(None, Some("")), None);
        assert_eq!(named(None, None), None);
        assert_eq!(named(Some("/argv/worlds"), Some("/run/worlds")), Some(PathBuf::from("/argv/worlds")));
    }

    /// A runtime root reached through a symlink names its themes by their
    /// true path, as a load of a theme names its file.
    #[test]
    fn the_installations_themes_are_named_by_their_true_path() {
        let root = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("romacs-installation-lisp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("real/etc/themes")).unwrap();
        std::fs::create_dir_all(root.join("real/lisp")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let trees = installation_lisp(&root.join("real/lisp"), &root.join("link"));
        assert!(trees.contains(&root.join("real/etc/themes")), "{trees:?}");
        assert!(!trees.iter().any(|tree| tree.starts_with(root.join("link"))), "{trees:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A compile process keys by the manifest of the world it restored,
    /// whatever was published since; any other process, or one that
    /// restored another store's world, by the published manifest.
    #[test]
    fn a_compile_process_keys_by_the_world_it_restored() {
        let store = std::env::temp_dir().join(format!("romacs-compile-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&store);
        std::fs::create_dir_all(&store).unwrap();
        let key = [0x3c; 32];
        let world = World { store: store.clone(), key, recipe: vec![] };
        // Each manifest read a file that is not there: it holds as long as
        // that stays so, and the two name different Lisp.
        let manifest = |name: &str| serde_json::json!({"records": [{"kind": "file-read",
            "path": store.join(name).to_str().unwrap(), "result": {"errno": libc::ENOENT}}]});
        let (v1, v2) = (manifest("v1.el"), manifest("v2.el"));
        let published = store.join(format!("{}.json", key.iter().map(|b| format!("{b:02x}")).collect::<String>()));
        std::fs::write(&published, v2.to_string()).unwrap();
        let roots = [store.clone()];
        let digest = |m| romacs_vm::world::store::lisp_digest(m, &roots);
        assert_ne!(digest(&v1), digest(&v2));
        let restored = (store.clone(), key, v1.clone());
        assert_eq!(compile_lisp_digest(&world, &roots, &[], Some(&restored)), ("restored", digest(&v1)), "the restored world");
        assert_eq!(compile_lisp_digest(&world, &roots, &[], None), ("published", digest(&v2)), "the published world");
        let elsewhere = (store.join("other"), key, v1.clone());
        assert_eq!(compile_lisp_digest(&world, &roots, &[], Some(&elsewhere)), ("published", digest(&v2)), "another store's world");
        let _ = std::fs::remove_dir_all(&store);
    }
}

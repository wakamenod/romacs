//! Compiled Lisp: Romacs's analogue of `.elc` files (design note
//! lazy-libraries.md). A load of a library by its name runs an artifact
//! instead of reading, expanding and compiling the source: the units a
//! compile process made from the file, in order, under GNU's compiled-load
//! semantics (`loader::file`). That is every such load, not only
//! those GNU would satisfy with compiled code: a user's packages and the
//! libraries on `load-path` are compiled as package.el compiles a package
//! it installs (ledger/divergences VM2-LOADCOMPILED). A `load` that names the
//! `.el` reads source, as GNU's does.
//!
//! A compile process is a batch session over the base world that walks
//! the file by bytecomp's file-compilation rules (lisp/elisp/compiler/romacs-compile.el),
//! compiles each form the walk emits with Romacs's compiler, and
//! publishes the artifact in the store (`store`). Compile-time evaluation
//! happens there, once per compile. Its host reads are recorded
//! (`host::Mode::Record`) with the files it loads; a load checks each
//! again with Rust host calls only (`host::replay`), never Lisp, and
//! compiles afresh when one changed.
//!
//! A compile runs in the compile environment the embedder gives
//! (`Config`): its own world, HOME and locale, the same in every session,
//! so what it makes of a file depends on the file and its observed inputs
//! only, and sessions under any HOME share it, as GNU's installed `.elc`
//! files are shared. That world's identity keys every artifact.
//!
//! Which loads are compiled is decided once per process: only when
//! `ROMACS_COMPILED_LISP=on`, the embedder configured a store (`configure`),
//! and this is no world build. Without a store every load reads source,
//! as a GNU installation without `.elc` files, and without a compile
//! identity to be had it compiles nothing (`identity`).
mod background;
mod compiler;
pub(crate) mod codec;
pub(crate) mod stats;
mod tree;
mod identity;
pub(crate) mod store;
mod unit;
#[cfg(test)]
mod compiled_lisp_tests;

use crate::{Arc, Result, Value, Vm, host};
pub(crate) use background::{note_idle, start as start_background, stop as stop_background};
pub use tree::compile_tree;
pub use identity::{NO_COMPILE_WORLD_EXIT, NoIdentity, no_compile_world};
pub(crate) use stats::Route;
use stats::Miss;
use serde_json::{Value as Json, json};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// What a process needs to load compiled Lisp.
pub struct Config {
    /// The compile command: a program and its leading arguments, to which
    /// the source file is appended. The process it starts boots on the
    /// compile world, restored or built and waited for, whose identity
    /// keys what it compiles (`identity`).
    /// Empty when this process compiles nothing: it loads what is
    /// compiled already, and source otherwise.
    pub compiler: Vec<OsString>,
    /// A compile process's whole environment, compiled Lisp on in it
    /// (`ROMACS_COMPILED_LISP=on`), but for what each compile adds
    /// (`compile_command`).
    pub environment: Vec<(OsString, OsString)>,
    /// The variables of ENVIRONMENT that come from the session starting
    /// the compile: a compile's reads of them are observed inputs. The
    /// others' values are the compile environment's own, bound by its
    /// identity.
    pub inherited: &'static [&'static str],
    /// A load with no artifact reads source and leaves the file to a
    /// background compile (`background`), instead of compiling it first:
    /// an interactive session's, where no load may wait for a compile.
    pub defer_misses: bool,
    /// The store.
    pub store: PathBuf,
    /// The compile environment's identity, the world a compile process
    /// restores: asked at the first compiled load, so a process that loads
    /// nothing pays nothing, and again while it is pending.
    pub identity: Box<dyn Fn() -> std::result::Result<String, NoIdentity> + Send + Sync>,
    /// The installation's Lisp trees, whose files have a compiled form as
    /// GNU's installed `.elc` files do.
    pub runtime: Vec<PathBuf>,
    /// The installation's tree (`lisp/`, `etc/`), by its true name: what an
    /// artifact names files of relative to (`store::rooted`), so a copy of
    /// the tree elsewhere, a candidate install say, reuses its artifacts.
    /// None: every file by its path.
    pub root: Option<PathBuf>,
}

/// The configuration, with what this process read of its environment
/// when configured: before a compile process records its inputs, so the
/// machinery's own reads are none of them.
struct Configured {
    config: Config,
    chain: String,
    trace: bool,
    /// A compile of a tree's (`tree`): its publications leave the store's
    /// maintenance to the tree's end.
    no_prune: bool,
    /// A compile process's channel to the process that started it: the
    /// file it writes its record to (`write_record`).
    record: Option<PathBuf>,
    /// A compile process another started: its standard error is the
    /// store's compile log, which every compile's diagnostic reaches once,
    /// and its compile world is the one it booted on (`Config::compiler`).
    nested: bool,
    /// This process's temporary directory, where the records of the
    /// compile processes it starts are made (`start_compile`): its own, not
    /// the shared store, so a record a killed process leaves is no store's.
    scratch: PathBuf,
    identity: identity::Identity,
}

static CONFIG: std::sync::OnceLock<Configured> = std::sync::OnceLock::new();

/// Whether this process loads compiled Lisp: `ROMACS_COMPILED_LISP=on` or
/// off says; unset, an INTERACTIVE session does and a batch one does not.
#[must_use]
pub fn requested(interactive: bool) -> bool {
    host::getenv("ROMACS_COMPILED_LISP").map_or(interactive, |v| v == "on")
}

/// Load compiled Lisp with CONFIG for the rest of this process; a second
/// call changes nothing. COMPILING is the file a compile process compiles
/// (`Vm::compile_lisp_file`): on its chain from the start, so no load of it
/// while the process boots starts a compile of it, whose artifact the
/// process would then find held, its diagnostic left in the compile log.
pub fn configure(config: Config, compiling: Option<&Path>) {
    let inherited = host::getenv(CHAIN).map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
    // By its true name, as a load names the file it reads (`admitted_load').
    let own = compiling.map(|file| host::canonicalize(file).unwrap_or_else(|_| file.to_owned()));
    let chain = on_chain(inherited, own.as_deref());
    let trace = host::getenv("ROMACS_COMPILED_LISP_TRACE").is_some();
    let no_prune = host::getenv(NO_PRUNE).is_some();
    // A launch marker, as PARENT is: compile-time code that reads
    // `process-environment' sees no path of this one compile.
    let record = host::take_marker(RECORD).map(PathBuf::from);
    let scratch = scratch_dir(host::getenv("TMPDIR"));
    if host::getenv(BACKGROUND).is_some() {
        // HOST(thread): process startup, before any VM of this process runs
        host::lower_priority(host::Priority::Idle);
    }
    // A compile process ends with the process that started it, and within
    // a deadline: nothing outlives a session or holds its queue forever.
    // The name is its own, not its children's (a world builder, say).
    let parent: Option<u32> = host::take_marker(PARENT).and_then(|p| p.to_str()?.parse().ok());
    let nested = parent.is_some();
    if let Some(parent) = parent {
        // HOST(thread): process startup, before any VM of this process runs
        host::die_with_parent(parent);
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_mins(10));
            // HOST(escape): stdout and stderr are sends another process reads
            // HOST(thread): the compile's watchdog thread, which holds no Vm
            eprintln!("romacs-compile: deadline passed");
            // A nested compile this process waits on keeps its record file
            // in this process's temporary directory (the store's tmp/, the
            // compile environment's): a few bytes left there, read by
            // nothing. A stated limit; see `finish_compile`.
            // HOST(escape): the compile watchdog's exit, which its parent sees as the child's status
            // HOST(thread): the compile's watchdog thread, which holds no Vm
            std::process::exit(124);
        });
    }
    let _ = CONFIG.set(Configured { config, chain, trace, no_prune, record, nested, scratch, identity: identity::Identity::new() });
}

/// The chain CHAIN with FILE on it, unless it is there already (the
/// process that started this one put it there).
fn on_chain(mut chain: String, file: Option<&Path>) -> String {
    let name = file.map(|file| file.to_string_lossy().into_owned());
    if let Some(name) = name.filter(|name| !chain.lines().any(|line| line == name.as_str())) {
        chain.push_str(&name);
        chain.push('\n');
    }
    chain
}

/// Whether this process is a compile process another started: its
/// standard error is the store's compile log (`start_compile`), which says
/// each compile's diagnostic and each world's errors once already.
#[must_use]
pub fn nested() -> bool {
    configured().is_some_and(|configured| configured.nested)
}

/// Count a load of PATH that took ROUTE, once its input is in hand
/// (`stats`).
pub(crate) fn note_load(path: &Path, route: Route) {
    stats::note(path, route, compiles());
}

/// This process's compiled loads so far (`stats`), with the store and the
/// compile identity that keyed them: None while unknown (no store, or
/// nothing has asked the identity yet: a load, or `identity`).
pub(crate) fn stats() -> (stats::Stats, Option<&'static Path>, Option<&'static str>) {
    let identity = configured().and_then(|c| c.identity.known());
    (stats::snapshot(), store_dir(), identity)
}

/// The compile identity that keys this process's compiled Lisp, made now
/// when nothing has asked it yet (`Configured::identity`): None without a
/// store, or when it cannot be made, which the next load asks again. A
/// zygote asks it before it forks, so its children inherit it.
pub(crate) fn identity() -> Option<&'static str> {
    configured()?.identity()
}

/// Whether this process may compile Lisp: it loads compiled Lisp and runs
/// compile processes.
pub(crate) fn compiles() -> bool {
    config().is_some_and(|c| !c.compiler.is_empty())
}

/// The configured store, in a process that loads compiled Lisp.
#[must_use]
pub fn store_dir() -> Option<&'static Path> {
    config().map(|c| c.store.as_path())
}

fn configured() -> Option<&'static Configured> {
    (host::mode() != host::Mode::Build).then(|| CONFIG.get()).flatten()
}

fn config() -> Option<&'static Config> {
    configured().map(|c| &c.config)
}

/// The compile chain a compile process runs in: the files being compiled
/// by it and the processes that started it, which compile nothing again.
const CHAIN: &str = "ROMACS_COMPILE_CHAIN";
/// The session's `load-path`, for the compile process, one per line.
pub const LOAD_PATH: &str = "ROMACS_COMPILE_LOAD_PATH";

/// In a compile process's environment: the process that started it, which
/// it does not outlive.
const PARENT: &str = "ROMACS_COMPILE_PARENT";

/// In a compile process's environment: run at the idle priority, as a
/// background compile does (`background`).
pub const BACKGROUND: &str = "ROMACS_COMPILE_BACKGROUND";

/// In a compile process's environment, and its nested compiles': publish
/// without pruning the store (`tree`, which prunes once at its end).
const NO_PRUNE: &str = "ROMACS_COMPILE_NO_PRUNE";

/// In a compile process's environment: the file it writes its record to,
/// the one thing the process that started it reads of it. Its standard
/// output, with whatever the file's compile-time code prints, is dropped,
/// and its standard error appended to the compile log (`start_compile`).
const RECORD: &str = "ROMACS_COMPILE_RECORD";

/// The exit status of a compile process whose file failed to compile: its
/// artifact says why (the file loads as source) and its record is written,
/// as for a file that compiled. `--compile-lisp-tree` exits with it when
/// such files are its only faults. A caller can tell a broken file from a
/// good one by it (romacs#406), a held artifact's as a fresh one's.
pub const COMPILE_FAILED_EXIT: i32 = 2;

/// A compile process's record (`write_record`): the artifact it published,
/// whether one holding already was there (so it compiled nothing), and the
/// `load-path` it searched.
#[derive(Debug, PartialEq)]
pub(crate) struct Record {
    pub(crate) artifact: PathBuf,
    pub(crate) held: bool,
    pub(crate) load_path: Vec<String>,
}

impl Record {
    /// The record's text: the artifact by its name in STORE, which the
    /// two processes share (an artifact's name there is ASCII).
    fn text(&self, store: &Path) -> Option<String> {
        let artifact = self.artifact.strip_prefix(store).ok()?.to_str()?;
        Some(json!({"artifact": artifact, "held": self.held, "load_path": self.load_path}).to_string())
    }

    /// The record TEXT says, its artifact in STORE.
    fn read(text: &[u8], store: &Path) -> Option<Record> {
        let json: Json = serde_json::from_slice(text).ok()?;
        Some(Record {
            artifact: store.join(json["artifact"].as_str()?),
            held: json["held"].as_bool()?,
            load_path: serde_json::from_value(json["load_path"].clone()).ok()?,
        })
    }
}

/// In a compile process, write its record for the process that started it:
/// ARTIFACT, HELD when it was there already, and the `LOAD_PATH` searched.
/// Nothing when no process asked for one (a compile run by hand).
///
/// # Errors
///
/// When the artifact is not in the store, or the record cannot be written.
pub fn write_record(artifact: &Path, held: bool, load_path: Vec<String>) -> std::result::Result<(), String> {
    let Some(configured) = configured() else { return Ok(()) };
    let Some(file) = &configured.record else { return Ok(()) };
    let record = Record { artifact: artifact.to_owned(), held, load_path };
    let text = record.text(&configured.config.store)
        .ok_or_else(|| format!("{}: not an artifact of {}", artifact.display(), configured.config.store.display()))?;
    // HOST(thread): the compile process's driver (romacs-vm-gui batch.rs) writes its record after the compile, outside any turn
    host::write(file, text).map_err(|e| format!("{}: {e}", file.display()))
}

/// This process's temporary directory from TMPDIR, else /tmp, absolute:
/// the compile processes it starts work in another directory.
fn scratch_dir(tmpdir: Option<OsString>) -> PathBuf {
    let dir = tmpdir.filter(|dir| !dir.is_empty()).map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    host::absolute(&dir).unwrap_or(dir)
}

/// A compile process's record file, removed however the compile ends.
struct RecordFile(PathBuf);

impl Drop for RecordFile {
    fn drop(&mut self) {
        // This process's own scratch file: the `cache` disposition (`KEPT`).
        let _ = host::remove_file(&self.0);
    }
}

/// A new file in this process's temporary directory for the record of a
/// compile process `start_compile` starts.
fn record_file(configured: &Configured) -> Option<RecordFile> {
    // HOST(via compile_now): the loader's compile starts it, this file with it
    host::temp_file(&configured.scratch.join("romacs-compile-record-XXXXXX")).ok().map(|(path, _)| RecordFile(path))
}

/// Whether PATH is in the installation's Lisp trees: the configured ones,
/// else the runtime root's lisp/.
fn installed_lisp(path: &Path) -> bool {
    config().map_or_else(
        || path.starts_with(host::runtime_root().join("lisp")),
        |config| config.runtime.iter().any(|root| path.starts_with(root)),
    )
}

type Invocation = (OsString, Vec<OsString>, Vec<(OsString, OsString)>);

/// The compile process for the source file PATH on `LOAD_PATH`, as
/// (PROGRAM ARGS ENVIRONMENT): None when this process compiles nothing, or
/// PATH is being compiled already up the chain (its compile-time loads
/// read source, as GNU's would with no `.elc`).
fn compile_command(configured: &Configured, path: &Path, load_path: &[String]) -> Option<Invocation> {
    let name = path.to_string_lossy();
    if configured.chain.lines().any(|file| file == name) {
        return None;
    }
    let (program, args) = configured.config.compiler.split_first()?;
    let mut args = args.to_vec();
    args.push(path.as_os_str().to_owned());
    let mut environment = configured.config.environment.clone();
    environment.extend([
        (CHAIN.into(), format!("{}{name}\n", configured.chain).into()),
        (LOAD_PATH.into(), load_path.join("\n").into()),
        (PARENT.into(), host::pid().to_string().into()),
    ]);
    if configured.no_prune {
        environment.push((NO_PRUNE.into(), "1".into()));
    }
    Some((program.clone(), args, environment))
}

fn compile_log(store: &Path) -> std::process::Stdio {
    let dir = store::generation(store);
    // HOST(via compile_now): the loader's compile starts it
    let _ = host::create_dir_all(&dir);
    // HOST(via compile_now): the loader's compile starts it
    host::open_output(dir.join("compile.log"), host::OpenOptions::new().append(true).create(true))
        .map_or_else(|_| std::process::Stdio::null(), std::process::Stdio::from)
}

/// Start the compile process: its child and the record file it writes,
/// or None when it could not start.
fn start_compile(configured: &Configured, program: OsString, args: Vec<OsString>, mut environment: Vec<(OsString, OsString)>)
    -> Option<(std::process::Child, RecordFile)> {
    let stderr = compile_log(&configured.config.store);
    let record = record_file(configured)?;
    environment.push((RECORD.into(), record.0.clone().into()));
    // HOST(via compile_now): the loader's compile starts it
    let mut command = host::command(program).ok()?;
    command.args(args)
        .env_clear()
        .envs(environment)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(stderr);
    // HOST(acquisition): starts the compile's child
    // HOST(via compile_now): the loader's compile starts it
    let child = command.spawn().ok()?;
    Some((child, record))
}

/// Compile PATH for an immediate load. Another process may have
/// published a matching artifact between our lookup and this compile.
fn compile_now(configured: &Configured, path: &Path, load_path: &[String]) -> Option<(Route, PathBuf, store::Artifact)> {
    let (program, args, environment) = compile_command(configured, path, load_path)?;
    if configured.trace {
        host::event_line("romacs-compiled-lisp", &json!({"compile": path.to_string_lossy()}));
    }
    let Record { artifact, held, .. } = run_compile(configured, program, args, environment)?;
    let data = store::open(&artifact).ok()?;
    if !held {
        say_failure(configured, path, &data.status);
    }
    Some((if held { Route::Taken } else { Route::Compiled }, artifact, data))
}

/// Wait for the child to report its artifact, killing and reaping it
/// if it misses the compile deadline. Its standard error goes to the
/// store's compile log. Nothing needs to read its standard output.
fn run_compile(configured: &Configured, program: OsString, args: Vec<OsString>, environment: Vec<(OsString, OsString)>) -> Option<Record> {
    let (mut child, record) = start_compile(configured, program, args, environment)?;
    let status = await_compile(&mut child);
    if status.is_none() {
        let _ = kill_compile(&mut child);
        reap_compile(&mut child);
    }
    configured.after_compile(status);
    compile_record(status, &record, &configured.config.store)
}

/// CHILD, a compile process, waited for until it ends: its status, or None
/// once its deadline passed with it still running.
fn await_compile(child: &mut std::process::Child) -> Option<std::process::ExitStatus> {
    let deadline = host::monotonic() + std::time::Duration::from_mins(10);
    loop {
        // HOST(take): reaps a finished child without blocking: its exit is consumed
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if host::monotonic() < deadline => std::thread::sleep(std::time::Duration::from_millis(2)),
            _ => return None,
        }
    }
}

/// CHILD, a compile process past its deadline, killed.
fn kill_compile(child: &mut std::process::Child) -> std::io::Result<()> {
    // HOST(escape): kills the child: a signal another process receives
    // HOST(via compile_now): the loader's compile kills it
    child.kill()
}

/// CHILD, a killed compile process, reaped.
fn reap_compile(child: &mut std::process::Child) {
    // HOST(block): waits for the child to end
    // HOST(via compile_now): the loader's compile waits for its end (Vm::wait)
    let _ = child.wait();
}

/// REASON the compile of SOURCE failed, said on standard error.
fn compile_report(source: &Path, reason: &dyn std::fmt::Display) {
    // HOST(escape): stdout and stderr are sends another process reads
    eprintln!("romacs-compile: {}: {reason}", source.display());
}

/// Say on standard error why the compile of PATH this process just
/// started failed (STATUS, its artifact's), as that compile said it in
/// the compile log: unless this process's standard error is that log. A
/// refusal by the file's own word (`no-byte-compile`) is no failure.
fn say_failure(configured: &Configured, path: &Path, status: &store::Status) {
    if let store::Status::Error(reason) = status && !configured.nested {
        compile_report(path, reason);
    }
}

/// The compile's RECORD, read once its STATUS says it succeeded, or that
/// its file failed to compile (`COMPILE_FAILED_EXIT`: the artifact says
/// why, and the file loads as source): None when the process failed.
fn compile_record(status: Option<std::process::ExitStatus>, record: &RecordFile, store: &Path) -> Option<Record> {
    let text = host::read_file(&record.0);
    status.is_some_and(|s| s.success() || s.code() == Some(COMPILE_FAILED_EXIT)).then_some(())?;
    Record::read(&text.ok()?, store)
}

/// The `.el` files under DIR, its subdirectories' after its own, each
/// level sorted; names starting with a dot are skipped.
fn lisp_files(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = host::read_dir(dir).into_iter().flatten().flatten()
        .map(|e| e.path())
        .filter(|p| !p.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(b".")))
        .collect();
    entries.sort();
    let (dirs, files): (Vec<PathBuf>, Vec<PathBuf>) = entries.into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "el") || host::probe(host::Probe::IsDir, p))
        .partition(|p| host::probe(host::Probe::IsDir, p));
    files.into_iter().chain(dirs.iter().flat_map(|d| lisp_files(d))).collect()
}

/// What a compiled load of a file runs.
pub(crate) struct Compiled {
    pub(crate) artifact: PathBuf,
    artifact_data: store::Artifact,
}
// SAFETY: a compiled file's path, bytes and names: it holds no heap Value, and a
// unit's Values come to be only when it is installed.
unsafe impl crate::brand::Plain for Compiled {}

impl Compiled {
    pub(crate) fn unit(&self, index: usize) -> Option<(usize, usize, usize, usize)> {
        self.artifact_data.units.get(index).map(|u| (u.ordinal, u.byte, u.end, u.line))
    }
    /// In a compile process, record what this artifact's own compile
    /// observed: the compile loading it uses what that compile-time code
    /// read (a macro's expansion, say), so it holds only while that does.
    pub(crate) fn inherit_inputs(&self) {
        for range in &self.artifact_data.inputs {
            if let Ok(Json::Object(mut record)) = serde_json::from_str::<Json>(self.artifact_data.text(range))
                && let Some(Json::String(kind)) = record.remove("kind")
            {
                host::record(&kind, Json::Object(record));
            }
        }
    }
}

/// Facts a load found holding already, by the digest of their record's
/// text (`input_memo`): each is asked of the host once per process.
static HOLDING: std::sync::Mutex<Option<rustc_hash::FxHashSet<u128>>> = std::sync::Mutex::new(None);

/// The memo of an input's record TEXT: its digest, seeded for a library
/// resolution by `PATH_SEED`, the `load-path` it is checked on.
fn input_memo(text: &str, path_seed: u64) -> u128 {
    let seed = if text.starts_with("{\"kind\":\"resolved\"") { path_seed } else { 0 };
    twox_hash::XxHash3_128::oneshot_with_seed(seed, text.as_bytes())
}

impl Configured {
    /// Whether every observed input of ARTIFACT holds now. A library
    /// resolution holds on the `load-path` in force, `LOAD_PATH`, which keys
    /// its memo, and RESOLVE finds a library there: None when it cannot tell,
    /// which holds nothing. Records held already are not parsed again.
    fn inputs_hold(&self, artifact: &store::Artifact, load_path: &str,
                   resolve: &mut impl FnMut(&str, bool) -> Option<Option<(PathBuf, bool)>>) -> bool {
        let path_hash = twox_hash::XxHash3_128::oneshot(load_path.as_bytes());
        let path_seed = u64::from_le_bytes(path_hash.to_le_bytes().as_chunks().0[0]);
        // Records name files of the installation's tree relative to it
        // (`store::rooted`): checked against this process's tree.
        let root = self.config.root.as_deref();
        let unknown: Vec<(&str, u128)> = {
            let mut held = HOLDING.lock().unwrap();
            let held = held.get_or_insert_default();
            artifact.inputs.iter()
                .map(|range| artifact.text(range))
                .map(|text| (text, input_memo(text, path_seed)))
                .filter(|(_, memo)| !held.contains(memo))
                .collect()
        };
        unknown.into_iter().all(|(text, memo)| {
            let Ok(record) = serde_json::from_str::<Json>(text) else { return false };
            let record = &store::unrooted(&record, root);
            let holds = match record["kind"].as_str() {
                // Held by this tree only (`store::root_record').
                Some("root") => root.is_some_and(|root| record["path"] == json!(root.display().to_string())),
                Some("loaded") => record["path"].as_str().is_some_and(|path| {
                    store::source_digest(&self.config.store, Path::new(path)).is_ok_and(|d| record["sha256"] == store::hex(&d))
                }),
                Some("resolved") => record["name"].as_str().is_some_and(|name| {
                    let nosuffix = record["nosuffix"].as_bool().unwrap_or(false);
                    resolve(name, nosuffix).is_some_and(|found| {
                        json!(found.map(|(p, _)| p.to_string_lossy().into_owned())) == record["path"]
                    })
                }),
                // A fact asked again validates the derived store, its trace line
                // that check's diagnostic.
                _ => {
                    let now = host::replay(record);
                    let holds = now.as_ref().is_some_and(|now| host::same_fact(record, now));
                    if !holds && self.trace {
                        crate::host::event_line("romacs-compiled-lisp", &json!({"stale": record, "now": now}));
                    }
                    holds
                }
            };
            if holds {
                HOLDING.lock().unwrap().get_or_insert_default().insert(memo);
            }
            holds
        })
    }

    /// Share the store key and the validation order across loads, compile
    /// processes and whole-tree compiles. The latter cannot expand HOME.
    fn stored(&self, path: &Path, load_path: &[String],
              mut resolve: impl FnMut(&str, bool) -> Option<Option<(PathBuf, bool)>>)
        -> std::io::Result<Option<(PathBuf, store::Artifact)>> {
        let config = &self.config;
        let digest = store::source_digest(&config.store, path)?;
        let Some(identity) = self.identity() else { return Ok(None) };
        let key = store::key(identity, config.root.as_deref(), path, &digest);
        let joined = load_path.join("\n");
        Ok(store::lookup(&config.store, &key, |artifact| self.inputs_hold(artifact, &joined, &mut resolve)))
    }

    /// The store controls compilation policy. The caller supplies live Lisp
    /// path resolution, including file name handlers, only for recorded probes.
    fn load(&self, path: &Path, load_path: &[String], resolve: impl FnMut(&str, bool) -> Option<Option<(PathBuf, bool)>>)
        -> (Route, Option<Compiled>) {
        let miss = |reason| (Route::Miss(reason), None);
        let Ok(found) = self.stored(path, load_path, resolve) else { return miss(Miss::Unreadable) };
        let (route, artifact, data) = match found {
            Some((artifact, data)) => (Route::Taken, artifact, data),
            None if self.config.compiler.is_empty() => return miss(Miss::ReadOnly),
            None if self.stopped() => return miss(Miss::NoIdentity),
            None if self.config.defer_misses => {
                background::note_miss(path, load_path);
                return miss(Miss::Deferred);
            }
            None if !self.may_compile() => return miss(Miss::NoIdentity),
            None => match compile_now(self, path, load_path) {
                Some(found) => found,
                None => return miss(Miss::Failed),
            },
        };
        if !matches!(data.status, store::Status::Compiled) {
            return miss(Miss::NotCompiled);
        }
        store::note_use(&self.config.store, &artifact, path);
        (route, Some(Compiled { artifact, artifact_data: data }))
    }
}

/// Any adjacent `.elc` wins unless `load-prefer-newer` asks for a current one.
fn current_elc(path: &Path, prefer_newer: bool) -> bool {
    let Ok(compiled) = host::metadata(path.with_extension("elc")) else { return false };
    let modified = |m: std::fs::Metadata| m.modified().ok();
    !prefer_newer || modified(compiled) >= host::metadata(path).ok().and_then(modified)
}

impl Vm {
    /// GNU reads an explicitly named `.el` as source outside the installation,
    /// even beside a current `.elc`. Keep the metadata probe in the load trace.
    pub(crate) fn gnu_interprets(&self, path: &Path, explicit: bool) -> bool {
        if installed_lisp(path) { return false; }
        let prefer_newer = self.names.get("load-prefer-newer").is_some_and(|&s| self.var(s) != Value::NIL);
        !current_elc(path, prefer_newer) || explicit
    }

    /// The compiled load of the source file PATH (resolved), when this
    /// load is one: a stored artifact whose inputs hold, else one compiled
    /// now. None loads PATH as source: no store, no compile identity to
    /// be had, a compile refused, failed or not ours to run, or PATH being compiled
    /// up this compile's chain (a cycle: gnus-sum's compile requires
    /// gnus-art, which requires gnus-sum), whatever the store holds, so a
    /// compile's result never depends on whether another one published
    /// first. With it, the route the load takes (`stats`), which the
    /// loader counts once the load's input is in hand.
    pub(crate) fn compiled_load(&mut self, path: &Path) -> Result<(Route, Option<Compiled>)> {
        let Some(configured) = configured() else { return Ok((Route::Off, None)) };
        if configured.chain.lines().any(|file| Path::new(file) == path) {
            return Ok((Route::Miss(Miss::Chain), None));
        }
        let load_path = self.compile_load_path()?;
        Ok(configured.load(path, &load_path, |name, nosuffix| self.source_path_with_roots(&load_path, name, nosuffix).ok()))
    }

    /// Install unit INDEX of a compiled load, with SLOTS for its names:
    /// the entry function to run.
    pub(crate) fn install_compiled_unit(&mut self, (compiled, slots, index): (&Compiled, &Arc<Vec<usize>>, usize)) -> Result<usize> {
        let unit = &compiled.artifact_data.units[index];
        let bytes = &compiled.artifact_data.bytes;
        let mut reader = codec::Reader::new(&bytes[unit.range.clone()]);
        // The load's units share their local specials lists (`SpecialsMemo`).
        let memo = match self.loader.specials.take() {
            Some((owner, memo)) if Arc::ptr_eq(&owner, slots) => memo,
            _ => crate::function_codec::SpecialsMemo::default(),
        };
        let memo = std::cell::RefCell::new(memo);
        let entry = unit::Install { bytes, slots, specials: &memo }.unit(self, &mut reader);
        self.loader.specials = Some((slots.clone(), memo.into_inner()));
        let entry = entry?;
        if !reader.done() {
            return Err("compiled Lisp artifact: unit has trailing data".into());
        }
        Ok(entry)
    }

    /// The slots of a compiled load's names, interned.
    pub(crate) fn compiled_slots(&mut self, compiled: &Compiled) -> Arc<Vec<usize>> {
        let artifact = &compiled.artifact_data;
        Arc::new(artifact.names.iter().map(|name| self.slot(artifact.text(name))).collect())
    }
}

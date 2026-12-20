//! Inspecting a busy evaluator (`inspect.rs`) and stall watchdog sampling.
//!
//! A request is a generation: the listener and SIGUSR2 raise REQUESTED, the
//! evaluator's next poll answers with a snapshot and raises SERVED. The bytes
//! are in the slot before any disk work, so a stalled store never delays a
//! reply. Each process has one evaluator, and only a session's own process
//! starts a listener.
use std::cell::Cell;
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use super::blocking;
use super::record::gate;
use super::sys;

static INSPECT_ENABLED: AtomicBool = AtomicBool::new(false);
static INSPECT_REQUESTED: AtomicU64 = AtomicU64::new(0);
static INSPECT_SERVED: AtomicU64 = AtomicU64::new(0);
static INSPECT_SLOT: Mutex<Slot> = Mutex::new(Slot { snapshot: None, first: 0, last: 0 });

/// The most recent uninterrupted run of watchdog request generations.
/// A gap means a client or SIGUSR2 asked for a stored snapshot. The
/// signal handler itself only increments `INSPECT_REQUESTED`.
struct Slot {
    snapshot: Option<InspectSnapshot>,
    first: u64,
    last: u64,
}

impl Slot {
    fn watch(&mut self, generation: u64) {
        if self.last == 0 || generation != self.last + 1 { self.first = generation; }
        self.last = generation;
    }

    fn watchdog_only(&self, served: u64, generation: u64) -> bool {
        served < generation && served + 1 >= self.first && generation <= self.last
    }
}

static INSPECT_LISTENER: Mutex<Option<InspectListener>> = Mutex::new(None);
/// How long a client waits for the evaluator's next safe point.
const INSPECT_WAIT: Duration = Duration::from_secs(2);
/// How long a client has to send its line, and to take the reply. Absolute,
/// as one client at a time is served.
const INSPECT_IO: Duration = Duration::from_millis(500);
/// Snapshots waiting for the store; past it the oldest goes.
const INSPECT_PENDING: usize = 4;
/// The snapshot files kept.
const INSPECT_KEEP: usize = 8;
/// How long a stop waits for the store's writer, well inside the one-second
/// rule: on a sound disk it ends in milliseconds ([`inspect_stop`]).
const INSPECT_STOP_WAIT: Duration = Duration::from_millis(500);

#[derive(Clone)]
struct InspectSnapshot {
    generation: u64,
    at: Instant,
    span: u64,
    cpu: Option<Duration>,
    json: Arc<str>,
}

/// One cooperative inspection reply captured by the evaluator: its JSON, the
/// span stamp active when captured (`0` between spans), the monotonic capture
/// instant, and the evaluator's thread CPU time when watched.
#[derive(Debug, Clone)]
pub struct InspectAnswer {
    pub json: String,
    pub span: u64,
    pub at: Instant,
    pub cpu: Option<Duration>,
}

/// One listener's store queue, so a stopped writer never takes a later
/// listener's snapshots.
#[derive(Default)]
struct InspectStore {
    // CELL(Plain)
    queue: Mutex<InspectQueue>,
    changed: Condvar,
}

#[derive(Default)]
struct InspectQueue {
    pending: VecDeque<InspectSnapshot>,
    stopped: bool,
    /// The writer has ended: it makes no file call any more.
    ended: bool,
}

impl InspectStore {
    fn lock(&self) -> MutexGuard<'_, InspectQueue> {
        self.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn push(&self, snapshot: InspectSnapshot) {
        let mut queue = self.lock();
        if queue.pending.len() >= INSPECT_PENDING { queue.pending.pop_front(); }
        queue.pending.push_back(snapshot);
        self.changed.notify_one();
    }
    fn stopped(&self) -> bool {
        self.lock().stopped
    }
    fn end(&self) {
        self.lock().ended = true;
        self.changed.notify_all();
    }
    /// Stop the writer, and wait up to WAIT for it to end: whether it did.
    fn stop(&self, wait: Duration) -> bool {
        let mut queue = self.lock();
        queue.stopped = true;
        self.changed.notify_all();
        queue = self.changed.wait_timeout_while(queue, wait, |queue| !queue.ended)
            .map_or_else(|poisoned| poisoned.into_inner().0, |(queue, _)| queue);
        queue.ended
    }
    /// The next snapshot to save, or None once stopped.
    fn next(&self) -> Option<InspectSnapshot> {
        let mut queue = self.lock();
        loop {
            if queue.stopped { return None; }
            if let Some(snapshot) = queue.pending.pop_front() { return Some(snapshot); }
            queue = self.changed.wait(queue).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

struct InspectListener {
    path: PathBuf,
    /// The socket's device and inode: a path another process has since
    /// taken is not unlinked.
    identity: (u64, u64),
    stop: Arc<AtomicBool>,
    store: Option<Arc<InspectStore>>,
}

fn inspect_lock<T>(mutex: &'static Mutex<T>) -> MutexGuard<'static, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Which thread answers inspections: the evaluator's, the one that started
/// listening (or, in a test, the one that raised the request).  Every VM in
/// the process polls, worker VMs too, and only that thread's may answer, so
/// a worker's backtrace is never taken for the evaluator's.  A count, not a
/// thread id: each registration takes the next one, and the thread keeps
/// its own copy, so the check is two relaxed loads.
static INSPECT_TARGET: AtomicU64 = AtomicU64::new(0);
thread_local! {
    static INSPECT_HERE: Cell<u64> = const { Cell::new(0) };
}
/// The stall watchdog asks for inspections (`inspect_watch`).
static INSPECT_WATCHED: AtomicBool = AtomicBool::new(false);

/// Whether the calling thread is the watched evaluator thread (`blocking::evaluator_here`).
// HOST(pure): compares an in-process evaluator token with the current thread's token
pub(crate) fn is_watched_evaluator() -> bool {
    let target = INSPECT_TARGET.load(Ordering::Relaxed);
    INSPECT_WATCHED.load(Ordering::Relaxed) && target != 0 && INSPECT_HERE.with(Cell::get) == target
}

/// Async-signal-safe SIGUSR2 snapshot request from `isolate::note_user_signal`.
pub(super) fn note_sigusr2_inspect() {
    if INSPECT_ENABLED.load(Ordering::SeqCst) {
        INSPECT_REQUESTED.fetch_add(1, Ordering::SeqCst);
    }
}

/// Make the current thread the one that answers inspections.
fn inspect_target_here() {
    let token = INSPECT_TARGET.fetch_add(1, Ordering::SeqCst) + 1;
    INSPECT_HERE.with(|here| here.set(token));
}

/// A request this thread's evaluator has not answered. Two relaxed loads per
/// poll; whose thread answers is read only while a request waits.
// HOST(pure): reads the inspection state between this process's threads
#[expect(clippy::inline_always, reason = "polled on every evaluator safepoint")]
#[inline(always)]
pub fn inspect_pending() -> bool {
    INSPECT_SERVED.load(Ordering::Relaxed) != INSPECT_REQUESTED.load(Ordering::Relaxed)
        && INSPECT_HERE.with(Cell::get) == INSPECT_TARGET.load(Ordering::Relaxed)
}

/// Whether a listener runs or the stall watchdog watches, so that a native
/// loop should poll for requests.
// HOST(pure): reads the inspection state between this process's threads
pub fn inspect_enabled() -> bool {
    INSPECT_ENABLED.load(Ordering::Relaxed) || INSPECT_WATCHED.load(Ordering::Relaxed)
}

/// Raise a request, as a client does, for this thread's evaluator to answer.
#[cfg(test)]
pub fn inspect_request() {
    inspect_target_here();
    INSPECT_REQUESTED.fetch_add(1, Ordering::SeqCst);
}

/// Make the calling thread the one that answers inspections, for a request
/// another thread raises (`inspect_raise`).
#[cfg(test)]
pub fn inspect_target() {
    inspect_target_here();
}

/// Whether native loops poll for requests, as a listener makes them.
#[cfg(test)]
pub fn inspect_enable(on: bool) {
    INSPECT_ENABLED.store(on, Ordering::Relaxed);
}

/// The JSON of the newest answer.
#[cfg(test)]
#[must_use]
pub fn inspect_answer() -> Option<String> {
    inspect_lock(&INSPECT_SLOT).snapshot.as_ref().map(|snapshot| snapshot.json.to_string())
}

/// The stall watchdog watches the calling thread, the evaluator's: it
/// answers inspections, unless a listener already named one
/// (`inspect_listen`), and native loops poll for them (`inspect_enabled`),
/// with a listener or without, for as long as the process runs.
// HOST(pure): sets flags shared between this process's threads; the watchdog thread is the GUI's
pub fn inspect_watch() {
    if INSPECT_TARGET.load(Ordering::SeqCst) == 0 { inspect_target_here(); }
    INSPECT_WATCHED.store(true, Ordering::SeqCst);
}

/// In a child just forked: no inspection is pending (one asked of the zygote
/// is the zygote's), and none is listened or watched for, since the threads
/// that did so are not in the child.
pub(super) fn forget_inherited() {
    INSPECT_SERVED.store(INSPECT_REQUESTED.load(Ordering::SeqCst), Ordering::SeqCst);
    INSPECT_ENABLED.store(false, Ordering::SeqCst);
    INSPECT_WATCHED.store(false, Ordering::SeqCst);
    STALL_SAMPLE_THREAD.store(0, Ordering::SeqCst);
    STALL_SAMPLE_CLOCK.keep(None);
    crate::stall_sample::clear();
}

/// The evaluator's thread id, whose `/proc` state the stall watchdog reads
/// (`stall_sample_watch`); 0 for none.
static STALL_SAMPLE_THREAD: AtomicI32 = AtomicI32::new(0);
/// The evaluator's CPU-time clock while watched, read from the watchdog's
/// thread.
static STALL_SAMPLE_CLOCK: sys::WatchedClock = sys::WatchedClock::new();

/// Let the stall watchdog read the calling evaluator thread's `/proc` state
/// and CPU clock (no signal is installed or sent).
///
/// # Errors
/// Returns an error in world-build capture mode or if reading this thread's
/// CPU clock id fails.
// HOST(acquisition): keeps the evaluator thread's id and CPU clock for /proc stall sampling
pub fn stall_sample_watch() -> io::Result<()> {
    gate(|| "stall sampler".into())?;
    STALL_SAMPLE_CLOCK.keep(Some(sys::ThreadCpuClock::of_this_thread()?));
    STALL_SAMPLE_THREAD.store(super::sys::thread_id(), Ordering::SeqCst);
    Ok(())
}

/// Stop watching the evaluator thread at session teardown and clear the
/// active native marker.
// HOST(pure): clears in-process thread-watch and active-native atomics
pub fn stall_sample_unwatch() {
    STALL_SAMPLE_THREAD.store(0, Ordering::SeqCst);
    STALL_SAMPLE_CLOCK.keep(None);
    crate::stall_sample::clear();
}

/// The watched evaluator thread's Linux scheduler state (`R`, `S`, `D`, ...)
/// and, when not running (`!= 'R'`), the kernel function it waits in (`wchan`).
// HOST(pure): reads this process's own /proc/self/task/TID state and wchan
#[must_use]
pub fn stall_sample_state() -> Option<(char, String)> {
    let tid = STALL_SAMPLE_THREAD.load(Ordering::SeqCst);
    if tid == 0 { return None; }
    let stat = std::fs::read(format!("/proc/self/task/{tid}/stat")).ok()?;
    // stat's third field, after the parenthesized command name.
    let state = stat.iter().rposition(|&b| b == b')').and_then(|close| stat.get(close + 2)).map_or('?', |&b| b as char);
    let wchan = if state == 'R' {
        String::new()
    } else {
        std::fs::read_to_string(format!("/proc/self/task/{tid}/wchan")).unwrap_or_default().trim().to_owned()
    };
    Some((state, wchan))
}

/// The evaluator thread's CPU time, read from any thread, once watched.
// HOST(acquisition): reads the evaluator thread's CPU-time clock
#[must_use]
pub fn stall_sample_cpu() -> Option<Duration> {
    if STALL_SAMPLE_THREAD.load(Ordering::Acquire) == 0 { return None; }
    let (seconds, nanos) = STALL_SAMPLE_CLOCK.now()?;
    Some(Duration::new(u64::try_from(seconds).ok()?, u32::try_from(nanos).ok()?))
}

/// Raise a request, as the stall watchdog does from its own thread, for
/// the target's evaluator to answer at its next safe point: its generation.
// HOST(pure): raises a request between this process's threads: no host access
pub fn inspect_raise() -> u64 {
    let mut slot = inspect_lock(&INSPECT_SLOT);
    let generation = INSPECT_REQUESTED.fetch_add(1, Ordering::SeqCst) + 1;
    slot.watch(generation);
    generation
}

/// The newest answer, once it answers GENERATION or a later request.
// HOST(pure): reads the inspection state between this process's threads
#[must_use]
pub fn inspect_answer_since(generation: u64) -> Option<InspectAnswer> {
    inspect_lock(&INSPECT_SLOT).snapshot.as_ref().filter(|s| s.generation >= generation)
        .map(|s| InspectAnswer { json: s.json.to_string(), span: s.span, at: s.at, cpu: s.cpu })
}

/// The main VM's stalls the watchdog recorded, as JSON lines, until the
/// usage log takes them (`romacs--take-stalls`), at most [`STALLS_KEPT`].
static STALLS: Mutex<(Vec<String>, u64)> = Mutex::new((Vec::new(), 0));
/// The record of a stall still going, while one is.
static ONGOING_STALL: Mutex<Option<String>> = Mutex::new(None);
/// Keep LINE as the record of the stall still going, or none.
// HOST(pure): keeps a stall record between this process's threads: no host access
pub fn note_ongoing_stall(line: Option<String>) {
    *inspect_lock(&ONGOING_STALL) = line;
}
const STALLS_KEPT: usize = 256;

/// Keep LINE, a stall's record, for the usage log.
// HOST(pure): keeps a stall record between this process's threads: no host access
pub fn note_stall(line: String) {
    let mut stalls = inspect_lock(&STALLS);
    if stalls.0.len() < STALLS_KEPT { stalls.0.push(line); } else { stalls.1 += 1; }
}

/// What brings the stall records up to date at once (the watchdog's look),
/// for a take while the session ends, and what the evaluator's meters
/// counted since the last take (the watchdog's `main` record).
struct StallHooks { look: fn(), totals: fn() -> String }
static STALL_LOOK: OnceLock<StallHooks> = OnceLock::new();

/// Let LOOK bring the stall records up to date before the session's last
/// take, and TOTALS make each take's `main` record (`take_stalls`).
// HOST(pure): keeps the watchdog's functions: no host access
pub fn on_stall_take(look: fn(), totals: fn() -> String) { let _ = STALL_LOOK.set(StallHooks { look, totals }); }

/// The stalls kept since the last call, oldest first, and, when the
/// session is ENDING, the records brought up to date first and the stall
/// still going last (it ends inside it); then, taken on the evaluator's
/// thread, what its meters counted since the last take; and how many
/// stalls were dropped meanwhile.
// HOST(escape): drains stall records kept between threads; when ENDING, the watchdog's look may
// print a stall to stderr
pub fn take_stalls(ending: bool) -> (Vec<String>, u64) {
    if ending && let Some(hooks) = STALL_LOOK.get() { (hooks.look)(); }
    let (mut lines, dropped) = std::mem::take(&mut *inspect_lock(&STALLS));
    if ending { lines.extend(inspect_lock(&ONGOING_STALL).take()); }
    if blocking::evaluator_here() && let Some(hooks) = STALL_LOOK.get() { lines.push((hooks.totals)()); }
    (lines, dropped)
}

/// The newest request, which a snapshot taken now answers.
// HOST(pure): reads the inspection state between this process's threads
pub fn inspect_generation() -> u64 {
    INSPECT_REQUESTED.load(Ordering::SeqCst)
}

/// Publish JSON as the answer to GENERATION, storing explicit inspections only.
// HOST(pure): in-process: hands a snapshot to this process's own inspect listener, which a client
// reads off the mutator, as a debugger reads memory: an observation of the turn, never its effect
pub fn inspect_publish(generation: u64, json: String) {
    let snapshot = InspectSnapshot {
        generation, at: Instant::now(), span: blocking::current_span(), cpu: stall_sample_cpu(), json: json.into(),
    };
    let mut slot = inspect_lock(&INSPECT_SLOT);
    slot.snapshot = Some(snapshot.clone());
    let previous = INSPECT_SERVED.swap(generation, Ordering::SeqCst);
    if slot.watchdog_only(previous, generation) { return; }
    drop(slot);
    if let Some(store) = inspect_lock(&INSPECT_LISTENER).as_ref().and_then(|listener| listener.store.as_ref()) {
        store.push(snapshot);
    }
}

fn inspect_reply(answered: bool) -> String {
    let status = if answered { r#""status":"ok""# } else { r#""status":"busy","detail":"no safe point""# };
    let current = if answered { String::new() } else {
        let span = blocking::current_span();
        let native = crate::stall_sample::current_native();
        let state = stall_sample_state();
        let call = blocking::blocking_now().filter(|call| call.span == span).map(|call| call.api);
        let observation = serde_json::json!({"native": native, "scheduler": state, "host_call": call, "span": span});
        if blocking::current_span() == span { format!(r#","observed":{observation}"#) } else { String::new() }
    };
    match &inspect_lock(&INSPECT_SLOT).snapshot {
        Some(s) => format!(r#"{{"v":1,{status}{current},"generation":{},"age_ms":{},"snapshot":{}}}"#, s.generation, s.at.elapsed().as_millis(), s.json),
        None => format!(r#"{{"v":1,{status}{current},"snapshot":null}}"#),
    }
}

/// The peer's uid, from the kernel's record of who connected.
fn peer_uid(stream: &std::os::unix::net::UnixStream) -> Option<u32> { super::sys::peer_uid(stream) }

/// The client's line, within DEADLINE however slowly it comes.
fn inspect_line(stream: &mut std::os::unix::net::UnixStream, deadline: Instant) -> Option<([u8; 16], usize)> {
    use std::io::Read;
    let mut line = [0u8; 16];
    let mut length = 0;
    while length < line.len() && !line[..length].contains(&b'\n') {
        let left = deadline.checked_duration_since(Instant::now()).filter(|left| !left.is_zero())?;
        stream.set_read_timeout(Some(left)).ok()?;
        match stream.read(&mut line[length..]) {
            Ok(n) if n > 0 => length += n,
            _ => return None,
        }
    }
    Some((line, length))
}

/// BYTES to the client, within DEADLINE however slowly it reads.
fn inspect_write(stream: &mut std::os::unix::net::UnixStream, mut bytes: &[u8], deadline: Instant) {
    use std::io::Write;
    while !bytes.is_empty() {
        let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|left| !left.is_zero()) else { return };
        if stream.set_write_timeout(Some(left)).is_err() { return; }
        match stream.write(bytes) {
            Ok(n) if n > 0 => bytes = &bytes[n..],
            _ => return,
        }
    }
}

/// One client: the line `inspect`, answered once. STOP ends the wait.
fn inspect_serve(mut stream: std::os::unix::net::UnixStream, stop: &AtomicBool) {
    if peer_uid(&stream) != Some(rustix::process::geteuid().as_raw()) { return; }
    let Some((line, length)) = inspect_line(&mut stream, Instant::now() + INSPECT_IO) else { return };
    if &line[..length] != b"inspect\n" { return; }
    let generation = INSPECT_REQUESTED.fetch_add(1, Ordering::SeqCst) + 1;
    // A watched evaluator between spans is waiting for input. The
    // inspector does not deliver input and cannot make it reach a poll.
    let deadline = Instant::now() + INSPECT_WAIT;
    while INSPECT_SERVED.load(Ordering::SeqCst) < generation && Instant::now() < deadline && !stop.load(Ordering::SeqCst) {
        if INSPECT_WATCHED.load(Ordering::SeqCst) && blocking::current_span() == 0 { break; }
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut reply = inspect_reply(INSPECT_SERVED.load(Ordering::SeqCst) >= generation);
    reply.push('\n');
    inspect_write(&mut stream, reply.as_bytes(), Instant::now() + INSPECT_IO);
}

/// A store directory is used only if it is a real directory of ours that
/// no one else may read.
fn inspect_store_ready(store: &Path) -> bool {
    use rustix::fs::Mode;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    if std::fs::DirBuilder::new().recursive(true).mode(0o700).create(store).is_err() { return false; }
    std::fs::symlink_metadata(store).is_ok_and(|meta| {
        // std gives the mode as a u32, rustix takes `mode_t`: 16 bits on macOS.
        meta.is_dir() && meta.uid() == rustix::process::geteuid().as_raw()
            && rustix::fs::RawMode::try_from(meta.mode())
                .is_ok_and(|mode| !Mode::from_raw_mode(mode).intersects(Mode::RWXG | Mode::RWXO))
    })
}

/// Save SNAPSHOT in STORE, then keep the newest [`INSPECT_KEEP`]. Each file
/// call after the first looks at LIVE first: stopped, none follows, and an
/// unfinished snapshot's temporary file goes.
fn inspect_save(store: &Path, snapshot: &InspectSnapshot, live: &InspectStore) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let pid = std::process::id();
    let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let name = format!("inspect-{pid}-{}.json", snapshot.generation);
    let temporary = store.join(format!(".{name}.tmp"));
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
    write!(file, r#"{{"v":1,"pid":{pid},"time":{time},"generation":{},"snapshot":{}}}"#, snapshot.generation, snapshot.json)?;
    file.sync_all()?;
    if live.stopped() { return std::fs::remove_file(&temporary); }
    std::fs::rename(&temporary, store.join(name))?;
    let mut saved: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(store)?.filter_map(Result::ok)
        .take_while(|_| !live.stopped())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("inspect-"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    saved.sort();
    let surplus = saved.len().saturating_sub(INSPECT_KEEP);
    for (_, path) in &saved[..surplus] {
        if live.stopped() { break; }
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

fn inspect_store_thread(directory: &Path, store: &InspectStore) {
    if !store.stopped() && inspect_store_ready(directory) {
        while let Some(snapshot) = store.next() {
            let _ = inspect_save(directory, &snapshot, store);
        }
    }
    store.end();
}

/// Listen for inspect requests at DIRECTORY/inspect.sock, and keep snapshots
/// in STORE when given. DIRECTORY is private to this user (`romacs-mcp-start`
/// checks it). A socket no one answers on is a dead session's and is replaced.
///
/// # Errors
/// A world build returns `EPERM`. A live listener gives `AddrInUse`. Socket
/// setup and thread creation errors propagate. Later store writes are best
/// effort.
// HOST(acquisition): a listening socket and its store
pub fn inspect_listen(directory: &str, store: Option<&str>) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    gate(|| "inspect listener".into())?;
    inspect_stop();
    let path = Path::new(directory).join("inspect.sock");
    match UnixStream::connect(&path) {
        Ok(_) => return Err(io::Error::from(io::ErrorKind::AddrInUse)),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => std::fs::remove_file(&path)?,
        Err(_) => {}
    }
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let meta = std::fs::symlink_metadata(&path)?;
    let stop = Arc::new(AtomicBool::new(false));
    let accepting = stop.clone();
    std::thread::Builder::new().name("romacs-inspect".into()).spawn(move || {
        for stream in listener.incoming() {
            if accepting.load(Ordering::SeqCst) { return; }
            if let Ok(stream) = stream { inspect_serve(stream, &accepting); }
        }
    })?;
    let store = match store.map(PathBuf::from) {
        Some(directory) => {
            let store = Arc::<InspectStore>::default();
            let storing = store.clone();
            std::thread::Builder::new().name("romacs-inspect-store".into())
                .spawn(move || inspect_store_thread(&directory, &storing))?;
            Some(store)
        }
        None => None,
    };
    *inspect_lock(&INSPECT_LISTENER) = Some(InspectListener { path, identity: (meta.dev(), meta.ino()), stop, store });
    inspect_target_here();
    INSPECT_ENABLED.store(true, Ordering::SeqCst);
    Ok(())
}

/// Stop listening: the threads end and the socket goes, if it is still ours.
/// The store's writer has ended when this returns, so its directory can be
/// removed (a test's private state is, at once): it looks at its stop before
/// each file call, and this waits for it at most [`INSPECT_STOP_WAIT`]. Past
/// that, a file system stalled in the one call under way, this returns anyway;
/// that call may still complete, and the writer then ends making nothing more
/// (it removes its own unfinished temporary file).
// HOST(acquisition): connects to the listener to wake it (a socket, rule 1: acquisition first),
// then removes its file
pub fn inspect_stop() {
    use std::os::unix::fs::MetadataExt;
    let Some(listener) = inspect_lock(&INSPECT_LISTENER).take() else { return };
    INSPECT_ENABLED.store(false, Ordering::SeqCst);
    listener.stop.store(true, Ordering::SeqCst);
    if let Some(store) = &listener.store { store.stop(INSPECT_STOP_WAIT); }
    // The accept loop looks at its flag once a connection wakes it.
    let _ = std::os::unix::net::UnixStream::connect(&listener.path);
    let ours = std::fs::symlink_metadata(&listener.path).is_ok_and(|meta| (meta.dev(), meta.ino()) == listener.identity);
    if ours { let _ = std::fs::remove_file(&listener.path); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_reply_separates_the_current_phase_from_the_last_snapshot() {
        use crate::stall_sample::{Phase, current_native};
        if !crate::alone_tests::in_child() { return; }
        inspect_watch();
        blocking::set_span(1);
        let generation = inspect_raise();
        inspect_publish(generation, r#"{"frames":[]}"#.into());
        blocking::set_span(2);
        for (phase, name) in [(Phase::Layout, "<layout>"), (Phase::Compile, "<compile>"), (Phase::LiveImage, "<live-image>")] {
            let _guard = phase.enter();
            let reply: serde_json::Value = serde_json::from_str(&inspect_reply(false)).unwrap();
            assert_eq!(reply["status"], "busy");
            assert_eq!(reply["observed"]["native"], name);
            assert_eq!(reply["observed"]["span"], 2);
            assert_eq!(reply["generation"], generation);
            assert_eq!(reply["snapshot"]["frames"], serde_json::json!([]));
        }
        assert!(current_native().is_none());
        let reply: serde_json::Value = serde_json::from_str(&inspect_reply(true)).unwrap();
        assert!(reply.get("observed").is_none());
    }

    #[test]
    fn only_a_contiguous_watchdog_batch_skips_the_store() {
        use std::io::{Read, Write};
        if !crate::alone_tests::in_child() { return; }
        let store = Arc::<InspectStore>::default();
        *inspect_lock(&INSPECT_LISTENER) = Some(InspectListener {
            path: PathBuf::new(), identity: (0, 0), stop: Arc::default(), store: Some(store.clone()),
        });
        inspect_watch();
        let first = inspect_raise();
        let second = inspect_raise();
        inspect_publish(second, "{}".into());
        assert_eq!(inspect_answer_since(first).unwrap().json, "{}");
        assert!(store.lock().pending.is_empty());

        let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
        client.write_all(b"inspect\n").unwrap();
        inspect_serve(server, &AtomicBool::new(false));
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        let reply: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(reply["status"], "busy");
        assert_eq!(reply["observed"]["span"], 0);

        let mixed = inspect_raise();
        inspect_publish(mixed, "{}".into());
        assert_eq!(store.lock().pending.pop_front().unwrap().generation, mixed);
        inspect_publish(inspect_raise(), "{}".into());
        assert!(store.lock().pending.is_empty());
    }

    /// A writer that never ends holds a stop for its bound, and no longer:
    /// not for ever, though a loaded machine wakes it late.
    #[test]
    fn a_stop_waits_for_the_store_writer_at_most_its_bound() {
        let store = InspectStore::default();
        let started = Instant::now();
        assert!(!store.stop(INSPECT_STOP_WAIT), "no writer said it ended");
        let waited = started.elapsed();
        eprintln!("a stop past its bound took {waited:?}");
        assert!(waited >= INSPECT_STOP_WAIT && waited < Duration::from_secs(10), "{waited:?}");
        store.end();
        assert!(store.stop(INSPECT_STOP_WAIT), "an ended writer is seen at once");
    }
}

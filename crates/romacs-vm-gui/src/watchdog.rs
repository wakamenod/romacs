//! The main VM's one-second rule, watched.  The evaluator says when it
//! leaves its wait for input and when it goes back to it
//! (`host_wait::wait` calls [`working`] and [`waiting`]), and where its
//! loop takes input between passes without waiting ([`input_taken`]):
//! whatever it runs in between (a command, a timer, process output, a server's
//! request, startup itself) is one span of work.  A span past the
//! threshold (`ROMACS_STALL_MS`, one second) is a stall: [`waiting`] keeps
//! its start and end, so none is missed however short its excess.  A thread
//! of its own looks ten times a second: while a stall lasts it takes a
//! sample four times a second. It reads the evaluator's `/proc` scheduler
//! state (`romacs_vm::host::stall_sample_state`) and the static active-native
//! atomic (`romacs_vm::stall_sample::current_native`) directly with no signal,
//! so a non-polling native stretch or GC is blamed immediately without waiting
//! for a poll; when running Lisp it asks cooperative inspection
//! (`romacs_vm::host::inspect_*`) for a full backtrace without blocking later
//! samples; once the stall ends, its
//! record is one JSON line, on stderr at once (a server's journal) and kept
//! for the usage log, which takes it with its counts (`romacs--take-stalls`).
//! A stall still going is kept as an `ongoing` record the usage log takes
//! too (so a session that ends inside one still says it), and is said on
//! stderr at [`ONGOING`], at 30 s and then each minute ([`said_due`]), so a
//! wedged session leaves a trace however long it lasts.  An evaluator at
//! work nearly all the time, each span short of a stall (a loop that goes
//! round without waiting, or a prompt's read in one), is a busy stretch
//! (`busy.rs`), said and kept the same way.
//!
//! ```text
//! {"kind":"stall","ms":MS,"cpu_ms":CPU,"run_delay_ms":D,"gc_ms":GC,
//!  "t":T,"met_ms":WAIT,"met":"key"|"command",
//!  "instructions":N,"blocked_calls":BN,"blocked_ms":BMS,"major_faults":F,
//!  "blocked_by":[[API,CLASS,CALLS,MS],...],"host_calls":[[API,CLASS,MS]|null,...],
//!  "during":"startup"|"session","buffer":B,"samples":[[FUNCTION...],...],
//!  "sample_info":[{"at_ms":AT,"in":IN,"cpu_ms":C,"state":S,"wchan":W},...]}
//! ```
//!
//! MS is how long the span ran; CPU the evaluator thread's CPU time in it;
//! D the time it was ready to run and kept from the processors (this
//! machine's other work had them); GC the wall time its collections took,
//! marks given up for a key included; N the instructions it retired (absent
//! where the kernel gives no counter).  MS well above CPU is a span that
//! waited (on the disk, a process, a starved host), CPU near MS one that
//! computed.  Of what it waited, D is the wait for a processor: the rest is
//! other waiting.  A collection's time may hold some of D.  GC is a share
//! of MS, not of CPU: a collection waiting on its marking threads or
//! descheduled counts in it.  An `ongoing` record has no D, GC or N: the
//! watchdog's thread cannot read those of the evaluator's meters; its CPU
//! is read off the evaluator's CPU clock, where that can be read.
//! T is epoch seconds at the span's end. WAIT is the longest time in
//! milliseconds from a key press to that end, or 0 when none was met.
//! A `key` was pressed during the span and read before the record was
//! written. A `command` was pressed before the span and read in it.
//! One press can be a `key` of one stall and a `command` of the next.
//! Those waits overlap, so adding them counts part of the wait twice.
//! Later reads count until the first look at least 500 ms after the end,
//! or until the session takes its last records or exits. WAIT of 0 has
//! no `met`. An `ongoing` record has no T, WAIT or `met`. Mouse and
//! wheel events, keys without an ingress (including IME commits and busy
//! C-g), redisplay without a key, and input discarded during startup do
//! not count.
//! Each sample is the stack's functions, innermost first, a quarter second
//! apart from the first second; once [`SAMPLES`] are kept, the last place
//! holds the latest, taken each second. Its info, at the same index: AT ms into the
//! span; IN `native` (the active primitive or `<gc>` read directly from
//! `ACTIVE_NATIVE`), `lisp` (cooperative inspection answered while running
//! Lisp), `waiting` (blocked in a call, with S its scheduler state and W its
//! kernel `wchan`), or `polled` (cooperative inspection fallback); C the
//! evaluator's CPU ms since the sample before.
//! BN and BMS are the blocking host calls the evaluator made in the span
//! and the milliseconds they took (`romacs_vm::host::blocking`: the
//! process waits, file reads and name lookups host.rs names `block`); F
//! the pages it waited for the disk to bring in (`majflt`).  `blocked_by`
//! splits BN and BMS by API and class (given when any call ended), its
//! milliseconds to the microsecond.  An `ongoing` record has none of these.
//! At each sample, the watchdog notes the blocking call in progress, if any:
//! its API, its class and how long it had run (`host_calls`, given when one
//! was).
//!
//! Each take of the records (`romacs--take-stalls`, on the evaluator's
//! thread) ends with what the evaluator's meters counted since the last
//! take (since the watchdog started, the first time):
//!
//!   {"kind":"main","t":T,"ms":MS,"busy_ms":BUSY,"cpu_ms":CPU,"gc_ms":GC,
//!    "run_delay_ms":D,"instructions":N,"blocked_calls":BN,"blocked_ms":BMS,
//!    "major_faults":F,"blocked_by":[[API,CLASS,CALLS,MS],...]}
//!
//! MS is the time since that take, BUSY the part of it the evaluator spent
//! in spans of work (any length), the rest as in a stall's record.
use romacs_display_protocol::frame_time::EventTime;
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
mod busy;
mod span;
/// How often a stall's stack is sampled.
const SAMPLE: Duration = Duration::from_millis(250);
/// The samples a stall keeps.
const SAMPLES: usize = 32;
/// The functions a sample keeps, innermost first.
const FRAMES: usize = 24;
/// A stall, or a busy stretch, this long is said on stderr while it goes
/// on, and again at [`said_due`]'s times.
const ONGOING: Duration = Duration::from_secs(10);
/// How often a stall past its [`SAMPLES`] takes its latest sample, and a
/// busy stretch takes one.
const LATEST: Duration = Duration::from_secs(1);
/// The samples a busy stretch keeps, the newest.
const BUSY_SAMPLES: usize = 8;

/// When a stall or busy stretch still going, said SAID times so far, is
/// said next: at [`ONGOING`], at 30 s, then each minute.
fn said_due(said: u32) -> Duration {
    if said == 0 { ONGOING } else { Duration::from_secs(30 + 60 * u64::from(said - 1)) }
}

/// Whether a stall or busy stretch RAN ns long, said SAID times, is due to
/// be said again: SAID then counts every due time it passed, so one looked
/// at late is said once.
fn said(said: &mut u32, ran: u64) -> bool {
    let before = *said;
    while Duration::from_nanos(ran) >= said_due(*said) { *said += 1; }
    *said != before
}

/// When the evaluator's span of work began, in nanoseconds past [`epoch`]
/// plus one; 0 while it waits for input.
static SINCE: AtomicU64 = AtomicU64::new(0);
/// What the evaluator's loop did since the watchdog started: the passes it
/// took input in without waiting ([`input_taken`]), the idle rounds it ran
/// ([`idle_round`]), and its waits, a prompt's included ([`waiting`]).
static PASSES: AtomicU64 = AtomicU64::new(0);
static IDLE_ROUNDS: AtomicU64 = AtomicU64::new(0);
static WAITS: AtomicU64 = AtomicU64::new(0);
/// The evaluator thread's meters when its span began ([`Meters::now`]):
/// CPU time and collection time in nanoseconds, the run delay
/// ([`NO_COUNT`] where the kernel gives none), instructions retired (the
/// same without a counter).
static CPU_SINCE: AtomicU64 = AtomicU64::new(0);
static GC_SINCE: AtomicU64 = AtomicU64::new(0);
static RUN_DELAY_SINCE: AtomicU64 = AtomicU64::new(NO_COUNT);
static INSTRUCTIONS_SINCE: AtomicU64 = AtomicU64::new(NO_COUNT);
static BLOCKED_CALLS_SINCE: AtomicU64 = AtomicU64::new(0);
static BLOCKED_SINCE: AtomicU64 = AtomicU64::new(0);
static MAJOR_FAULTS_SINCE: AtomicU64 = AtomicU64::new(NO_COUNT);
/// The nanoseconds the spans of work that ended took, together.
static BUSY: AtomicU64 = AtomicU64::new(0);
/// The stalls that ended, counted as they end.  [`SINCE`], [`BUSY`],
/// [`CPU_SINCE`] and this are written together (`span.rs`).
static STALLS_ENDED: AtomicU64 = AtomicU64::new(0);
/// The meters, the busy time and the tick at the last take of the
/// records (`totals`).
static TAKEN: Mutex<Option<(Meters, u64, u64)>> = Mutex::new(None);
/// An instruction count the kernel did not give.
const NO_COUNT: u64 = u64::MAX;
/// The threshold in nanoseconds, once the watchdog runs.
static THRESHOLD: AtomicU64 = AtomicU64::new(u64::MAX);
/// How often the watchdog looks, and how long an ended stall stays open
/// to keys pressed during it.
const LOOK: Duration = Duration::from_millis(100);
const KEY_WAIT_HOLD_NS: u64 = 500_000_000;
/// The earliest ingress among keys read during this span, 0 for none.
static FIRST_KEY: AtomicU64 = AtomicU64::new(0);
/// Whether ENDED has stalls a later read can add a key to.
static HELD: AtomicBool = AtomicBool::new(false);
/// Stalls held until the watchdog records them, oldest first.
static ENDED: Mutex<VecDeque<Ended>> = Mutex::new(VecDeque::new());

/// A stall that ended: its span's start and end, and what the evaluator's
/// meters counted over it.
#[derive(Debug)]
struct Ended {
    since: u64,
    end: u64,
    time: f64,
    spent: Meters,
    /// Its blocking calls by API and class.
    blocked_by: Vec<romacs_vm::host::Tally>,
    first_key: u64,
    watched: Option<Stall>,
}

impl Ended {
    fn key_taken(&mut self, ingress: u64) {
        if self.since <= ingress && ingress < self.end && earlier(self.first_key, ingress) {
            self.first_key = ingress;
        }
    }
}

fn earlier(first: u64, ingress: u64) -> bool {
    first == 0 || ingress < first
}

/// The earliest eligible press has the longest wait to END.
fn met(since: u64, end: u64, first_key: u64) -> (u64, Option<&'static str>) {
    let ms = if first_key == 0 { 0 } else { end.saturating_sub(first_key) / 1_000_000 };
    (ms, (ms > 0).then_some(if first_key < since { "command" } else { "key" }))
}

/// What the calling thread's meters read, or what they counted between two
/// readings: CPU time, collection time and run delay in nanoseconds,
/// instructions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Meters {
    cpu: u64,
    gc: u64,
    run_delay: Option<u64>,
    instructions: Option<u64>,
    /// The evaluator's blocking host calls and their nanoseconds.
    blocked_calls: u64,
    blocked: u64,
    major_faults: Option<u64>,
}

impl Meters {
    fn now() -> Self {
        let (blocked_calls, blocked) = romacs_vm::host::blocked();
        Self {
            cpu: u64::try_from(romacs_vm::host::thread_cpu_time().as_nanos()).unwrap_or(u64::MAX),
            gc: u64::try_from(romacs_vm::host::collection_time().as_nanos()).unwrap_or(u64::MAX),
            run_delay: romacs_vm::host::thread_run_delay().and_then(|d| u64::try_from(d.as_nanos()).ok()),
            instructions: romacs_vm::host::instruction_count(),
            blocked_calls,
            blocked: u64::try_from(blocked.as_nanos()).unwrap_or(u64::MAX),
            major_faults: romacs_vm::host::thread_major_faults(),
        }
    }

    /// The meters at the span's start, as [`working`] kept them.
    fn at_start() -> Self {
        let counted = |n: u64| Some(n).filter(|&n| n != NO_COUNT);
        Self {
            cpu: CPU_SINCE.load(Ordering::Relaxed),
            gc: GC_SINCE.load(Ordering::Relaxed),
            run_delay: counted(RUN_DELAY_SINCE.load(Ordering::Relaxed)),
            instructions: counted(INSTRUCTIONS_SINCE.load(Ordering::Relaxed)),
            blocked_calls: BLOCKED_CALLS_SINCE.load(Ordering::Relaxed),
            blocked: BLOCKED_SINCE.load(Ordering::Relaxed),
            major_faults: counted(MAJOR_FAULTS_SINCE.load(Ordering::Relaxed)),
        }
    }

    /// Keep these as the span's start.
    fn keep_as_start(self) {
        CPU_SINCE.store(self.cpu, Ordering::Relaxed);
        GC_SINCE.store(self.gc, Ordering::Relaxed);
        RUN_DELAY_SINCE.store(self.run_delay.unwrap_or(NO_COUNT), Ordering::Relaxed);
        INSTRUCTIONS_SINCE.store(self.instructions.unwrap_or(NO_COUNT), Ordering::Relaxed);
        BLOCKED_CALLS_SINCE.store(self.blocked_calls, Ordering::Relaxed);
        BLOCKED_SINCE.store(self.blocked, Ordering::Relaxed);
        MAJOR_FAULTS_SINCE.store(self.major_faults.unwrap_or(NO_COUNT), Ordering::Relaxed);
    }

    /// What was counted from START to self.
    fn since(self, start: Self) -> Self {
        Self {
            cpu: self.cpu.saturating_sub(start.cpu),
            gc: self.gc.saturating_sub(start.gc),
            run_delay: self.run_delay.zip(start.run_delay).map(|(end, start)| end.saturating_sub(start)),
            instructions: self.instructions.zip(start.instructions).map(|(end, start)| end.saturating_sub(start)),
            blocked_calls: self.blocked_calls.saturating_sub(start.blocked_calls),
            blocked: self.blocked.saturating_sub(start.blocked),
            major_faults: self.major_faults.zip(start.major_faults).map(|(end, start)| end.saturating_sub(start)),
        }
    }

    /// The figures a record gives of what these meters counted.
    fn put(self, line: &mut serde_json::Value) {
        line["cpu_ms"] = (self.cpu / 1_000_000).into();
        if let Some(delay) = self.run_delay { line["run_delay_ms"] = (delay / 1_000_000).into(); }
        line["gc_ms"] = (self.gc / 1_000_000).into();
        if let Some(n) = self.instructions { line["instructions"] = n.into(); }
        line["blocked_calls"] = self.blocked_calls.into();
        line["blocked_ms"] = (self.blocked / 1_000_000).into();
        if let Some(n) = self.major_faults { line["major_faults"] = n.into(); }
    }
}
/// The stall being watched, and startup's span's start: the watchdog's
/// thread looks at them, and so does the session's last take of the
/// records (`look_now`).
static WATCHED: Mutex<Watched> = Mutex::new(Watched { stall: None, busy: busy::Watch::NONE, startup: 0 });

/// What the watchdog watches: the stall going on, the busy stretch going
/// on, and startup's span's start.
struct Watched {
    stall: Option<Stall>,
    busy: busy::Watch,
    startup: u64,
}

static EPOCH: OnceLock<Instant> = OnceLock::new();

fn tick(at: Instant, start: Instant) -> u64 {
    u64::try_from(at.saturating_duration_since(start).as_nanos()).unwrap_or(u64::MAX - 1) + 1
}

fn now() -> u64 {
    let at = Instant::now();
    tick(at, *EPOCH.get_or_init(|| at))
}

/// A native key has left the input queue for good.
pub fn key_taken(ingress: EventTime) {
    let Some(&epoch) = EPOCH.get() else { return };
    let ingress = tick(ingress.into_instant(), epoch);
    if earlier(FIRST_KEY.load(Ordering::Relaxed), ingress) {
        FIRST_KEY.store(ingress, Ordering::Relaxed);
    }
    if HELD.load(Ordering::Relaxed) {
        for stall in &mut *ENDED.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
            stall.key_taken(ingress);
        }
    }
}

/// The evaluator left its wait: its span of work begins.  Its meters are
/// read now, on its thread, and again only if the span turns out a stall;
/// with no watchdog (no threshold), never.
pub fn working() {
    span_begun();
}

/// A span of work begins, when the watchdog watches: whether it does.
fn span_begun() -> bool {
    if THRESHOLD.load(Ordering::Relaxed) == u64::MAX { return false; }
    let meters = Meters::now();
    drop(romacs_vm::host::take_blocked_by(romacs_vm::host::Since::Span));
    FIRST_KEY.store(0, Ordering::Relaxed);
    let stamp = now();
    romacs_vm::host::set_span(stamp);
    span::publish(|| {
        meters.keep_as_start();
        SINCE.store(stamp, Ordering::Relaxed);
    });
    true
}

/// The evaluator's loop takes input between its passes without waiting
/// (`main.rs`, a pass that ran a timer or output goes straight on): a span
/// ends there and the next begins, so a stall is time no input was taken.
pub fn input_taken() {
    if SINCE.load(Ordering::Relaxed) == 0 { return; }
    span_ended();
    span_begun();
    PASSES.fetch_add(1, Ordering::Relaxed);
}

/// The evaluator's loop ran an idle round (timers and process output,
/// `timers::idle`).
pub fn idle_round() {
    if THRESHOLD.load(Ordering::Relaxed) == u64::MAX { return; }
    IDLE_ROUNDS.fetch_add(1, Ordering::Relaxed);
}

/// The evaluator waits for input: its span of work ended, a stall kept when
/// it ran past the threshold.
pub fn waiting() {
    if THRESHOLD.load(Ordering::Relaxed) == u64::MAX { return; }
    WAITS.fetch_add(1, Ordering::Relaxed);
    span_ended();
}

/// The span of work ended: a stall kept when it ran past the threshold.
fn span_ended() {
    romacs_vm::host::set_span(0);
    let threshold = THRESHOLD.load(Ordering::Relaxed);
    // Its end is read inside the write: a reader never sees it open past it.
    let (since, end) = span::publish(|| {
        let since = SINCE.swap(0, Ordering::Relaxed);
        let end = now();
        if since == 0 { return (0, end); }
        BUSY.fetch_add(end - since, Ordering::Relaxed);
        if end - since >= threshold { STALLS_ENDED.fetch_add(1, Ordering::Relaxed); }
        (since, end)
    });
    if since == 0 { return; }
    if end - since >= threshold {
        let time = epoch_seconds();
        let spent = Meters::now().since(Meters::at_start());
        let first_key = FIRST_KEY.load(Ordering::Relaxed);
        let mut ended = ENDED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let blocked_by = romacs_vm::host::take_blocked_by(romacs_vm::host::Since::Span);
        ended.push_back(Ended { since, end, time, spent, blocked_by, first_key, watched: None });
        HELD.store(true, Ordering::Relaxed);
    }
}

/// Seconds since the epoch now, as `float-time` reads them.
fn epoch_seconds() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or_else(|error| -error.duration().as_secs_f64(), |elapsed| elapsed.as_secs_f64())
}

/// The `main` record of what the evaluator's meters counted since the last
/// take, made on its thread at a take (`romacs_vm::host::take_stalls`).
fn totals() -> String {
    let (meters, at) = (Meters::now(), now());
    let busy = span::read().worked(at);
    let mut taken = TAKEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (start, busy_then, then) = taken.replace((meters, busy, at)).unwrap_or((meters, busy, at));
    let mut line = serde_json::json!({
        "kind": "main", "t": epoch_seconds(), "ms": at.saturating_sub(then) / 1_000_000,
        "busy_ms": busy.saturating_sub(busy_then) / 1_000_000,
    });
    meters.since(start).put(&mut line);
    put_blocked_by(&romacs_vm::host::take_blocked_by(romacs_vm::host::Since::Take), &mut line);
    line.to_string()
}

/// TALLIES, the blocking calls by API and class, put in a record LINE as
/// `blocked_by`: [API, CLASS, CALLS, MS] each, none when there were none.
fn put_blocked_by(tallies: &[romacs_vm::host::Tally], line: &mut serde_json::Value) {
    if tallies.is_empty() { return; }
    line["blocked_by"] = tallies.iter().map(|t| {
        let ms = (Duration::from_nanos(t.nanos).as_secs_f64() * 1e6).round() / 1e3;
        serde_json::json!([t.api, t.class, t.calls, ms])
    }).collect();
}

/// The span past which work is a stall: `ROMACS_STALL_MS` milliseconds, by
/// default one second; none with `off`, which leaves the main VM unwatched
/// and unmetered (the scoreboard's A/B of the watchdog's own cost).
pub fn threshold() -> Option<Duration> {
    match std::env::var("ROMACS_STALL_MS").ok().as_deref() {
        Some("off") => None,
        ms => Some(Duration::from_millis(ms.and_then(|ms| ms.parse().ok()).unwrap_or(1000))),
    }
}

/// A stall as it is watched: its span's start, the stacks taken so far and
/// the buffer they were taken in, the inspection asked and not yet
/// answered, and when the last was asked.
#[derive(Debug, Default)]
struct Stall {
    since: u64,
    samples: Vec<Vec<String>>,
    /// Per sample, parallel to `samples`: offset in span, where the evaluator
    /// was (`lisp`, `native`, `waiting`, `polled`), and CPU ms since previous.
    sample_info: Vec<serde_json::Value>,
    /// `"in"` label for an in-flight cooperative inspection (`"lisp"` or `"polled"`).
    asked_in: Option<&'static str>,
    /// Evaluator CPU time at the last committed sample.
    cpu_last: Option<Duration>,
    buffer: Option<String>,
    asked: Option<u64>,
    last: Option<Instant>,
    /// How many times it was said while it went on ([`said_due`]).
    said: u32,
    /// The evaluator's CPU ms in the span so far, for its `ongoing` record.
    cpu_ms: Option<u64>,
    /// Each second, the blocking host call in progress: its API, its
    /// class and the milliseconds it had run.
    calls: Vec<Option<(&'static str, &'static str, u128)>>,
}

impl Stall {
    /// Commit one sample, advancing the CPU baseline only on commit.  Past
    /// [`SAMPLES`], the latest takes the last place.
    fn commit(&mut self, frames: Vec<String>, mut info: serde_json::Value, cpu: Option<Duration>) {
        if let (Some(now), Some(last)) = (cpu, self.cpu_last) {
            info["cpu_ms"] = u64::try_from(now.saturating_sub(last).as_millis()).unwrap_or(u64::MAX).into();
        }
        self.cpu_last = cpu.or(self.cpu_last);
        if self.samples.len() >= SAMPLES {
            self.samples.pop();
            self.sample_info.pop();
        }
        self.samples.push(frames);
        self.sample_info.push(info);
    }

    /// How long after the last sample the next is due: [`SAMPLE`] until
    /// [`SAMPLES`] are kept, then [`LATEST`].
    fn every(&self) -> Duration {
        if self.samples.len() < SAMPLES { SAMPLE } else { LATEST }
    }

    /// Take the answer to the inspection asked, if it came and was captured
    /// inside this stall's own span.
    fn collect(&mut self) {
        let Some(generation) = self.asked else { return; };
        let Some(answer) = romacs_vm::host::inspect_answer_since(generation) else { return; };
        self.asked = None;
        let label = self.asked_in.take().unwrap_or("polled");
        if answer.span != self.since { return; }
        let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&answer.json) else { return; };
        let (frames, buffer) = stack(&parsed);
        let at_ms = EPOCH.get().map_or(0, |epoch| tick(answer.at, *epoch).saturating_sub(self.since) / 1_000_000);
        self.commit(frames, serde_json::json!({"at_ms": at_ms, "in": label}), answer.cpu);
        self.buffer = self.buffer.take().or(buffer);
    }

    /// Take a sample RAN ns into the span using `/proc` state, the static
    /// `ACTIVE_NATIVE` atomic, and cooperative inspection for Lisp loops.
    fn sample(&mut self, ran: u64) {
        let since = self.since;
        let cpu = romacs_vm::host::stall_sample_cpu();
        let glance = busy::glance(ran / 1_000_000);
        if SINCE.load(Ordering::Relaxed) != since { return; }
        self.take(glance, cpu);
    }

    /// Keep GLANCE, taken when the evaluator's CPU time was CPU: a sample
    /// at once, else an inspection asked for its Lisp stack, unless one is
    /// asked already.
    fn take(&mut self, glance: busy::Glance, cpu: Option<Duration>) {
        match glance {
            busy::Glance::Now(frames, info) => {
                self.commit(frames, info, cpu);
                self.asked = None;
                self.asked_in = None;
            }
            busy::Glance::Ask(label) => if self.asked.is_none() {
                self.asked = Some(romacs_vm::host::inspect_raise());
                self.asked_in = Some(label);
            },
        }
    }
}

/// The functions of an inspection's JSON SNAPSHOT, innermost first, and its
/// buffer's name.
fn stack(snapshot: &serde_json::Value) -> (Vec<String>, Option<String>) {
    let frames = snapshot.get("frames").and_then(serde_json::Value::as_array).map(|frames| {
        frames.iter().take(FRAMES).map(|frame| match frame.get("fn") {
            Some(serde_json::Value::String(name)) => name.clone(),
            Some(other) => other.get("type").and_then(serde_json::Value::as_str).map_or_else(|| "?".to_owned(), |kind| format!("<{kind}>")),
            None => "?".to_owned(),
        }).collect()
    }).unwrap_or_default();
    let buffer = snapshot.get("buffer").and_then(|buffer| buffer.get("str").or(Some(buffer))).and_then(serde_json::Value::as_str).map(str::to_owned);
    (frames, buffer)
}

/// STALL's record, NS long, during startup when STARTUP, with what the
/// meters counted over it when it ended (ENDED); none while it still runs
/// (`ongoing`).
fn record(stall: &Stall, ns: u64, startup: bool, ended: Option<&Ended>) -> String {
    let mut line = serde_json::json!({
        "kind": "stall", "ms": Duration::from_nanos(ns).as_millis(), "during": if startup { "startup" } else { "session" },
        "buffer": stall.buffer, "samples": stall.samples, "sample_info": stall.sample_info,
    });
    if stall.calls.iter().any(Option::is_some) {
        line["host_calls"] = stall.calls.iter().map(|call| call.map_or(serde_json::Value::Null, |(api, class, ms)| {
            serde_json::json!([api, class, ms])
        })).collect();
    }
    if let Some(ended) = ended {
        let (ms, kind) = met(ended.since, ended.end, ended.first_key);
        line["t"] = ended.time.into();
        line["met_ms"] = ms.into();
        if let Some(kind) = kind { line["met"] = kind.into(); }
        ended.spent.put(&mut line);
        put_blocked_by(&ended.blocked_by, &mut line);
    } else {
        line["ongoing"] = serde_json::Value::Bool(true);
        if let Some(cpu) = stall.cpu_ms { line["cpu_ms"] = cpu.into(); }
    }
    line.to_string()
}

/// Keep any stack already sampled with its span, and take stalls whose
/// hold has passed at NOW. A missing tick forces the hold to end.
fn take_ended(watched: &mut Option<Stall>, now: impl FnOnce() -> Option<u64>) -> Vec<Ended> {
    let mut held = ENDED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if held.is_empty() { return Vec::new(); }
    if let Some(stall) = watched.as_ref()
        && let Some(ended) = held.iter_mut().find(|ended| ended.since == stall.since) {
        ended.watched = watched.take();
    }
    let through = now().map_or(u64::MAX, |tick| tick.saturating_sub(KEY_WAIT_HOLD_NS));
    let mut ready = Vec::new();
    while held.front().is_some_and(|ended| ended.end <= through) {
        ready.push(held.pop_front().expect("a ready stall is at the front"));
    }
    if held.is_empty() { HELD.store(false, Ordering::Relaxed); }
    ready
}

/// One look: record the ready stalls, then watch the span running.
/// STALL is the one being watched, STARTUP startup's span's start.
fn look(stall: &mut Option<Stall>, busy: &mut busy::Watch, startup: u64, flush: bool) {
    // An answer asked during a span that has ended belongs to that span.
    if let Some(watched) = stall.as_mut() { watched.collect(); }
    for mut ended in take_ended(stall, || (!flush).then(now)) {
        let done = ended.watched.take().unwrap_or_default();
        let line = record(&done, ended.end - ended.since, ended.since == startup, Some(&ended));
        crate::stderr::line(&format!("romacs-stall: {line}"));
        romacs_vm::host::note_stall(line);
    }
    romacs_vm::host::note_ongoing_stall(running(stall, busy, startup, span::read()));
}

/// The record of what runs in SPAN, read whole at its tick: the stall
/// going on, watched in STALL, or else the busy stretch BUSY watches.
/// STARTUP is startup's span's start.
fn running(stall: &mut Option<Stall>, busy: &mut busy::Watch, startup: u64, span: span::Span) -> Option<String> {
    let (since, ran) = (span.since, span.ran());
    if since == 0 || ran < THRESHOLD.load(Ordering::Relaxed) {
        stall.take();
        return busy::look(busy, span);
    }
    // A stall is no window of a busy stretch: the next is judged afresh.
    *busy = busy::Watch::NONE;
    if stall.as_ref().is_some_and(|s| s.since != since) { stall.take(); }
    let watched = stall.get_or_insert_with(|| Stall { since, ..Stall::default() });
    watch(watched, span, ran);
    let line = record(watched, ran, since == startup, None);
    if said(&mut watched.said, ran) { crate::stderr::line(&format!("romacs-stall: {line}")); }
    Some(line)
}

/// Sample STALL, RAN ns into SPAN, when a sample is due, and read the
/// evaluator's CPU time in it so far.
fn watch(stall: &mut Stall, span: span::Span, ran: u64) {
    stall.cpu_ms = span_cpu_ms(span).or(stall.cpu_ms);
    if stall.last.is_some_and(|last| last.elapsed() < stall.every()) { return; }
    stall.last = Some(Instant::now());
    if stall.calls.len() < SAMPLES {
        stall.calls.push(own_call(romacs_vm::host::blocking_now(), stall.since));
    }
    stall.sample(ran);
}

/// The evaluator's CPU ms in SPAN so far, read off its clock against the
/// span's own baseline: none without a clock, or once SPAN has ended (its
/// clock then holds the next span's time too).
fn span_cpu_ms(span: span::Span) -> Option<u64> {
    let cpu = u64::try_from(romacs_vm::host::stall_sample_cpu()?.as_nanos()).unwrap_or(u64::MAX);
    (span::read().since == span.since).then(|| cpu.saturating_sub(span.cpu) / 1_000_000)
}

/// CALL, the evaluator's blocking call in progress, as a sample of the
/// stall of span SPAN: its API, class and milliseconds so far, when it
/// began in that span.  A call of the next span is not this stall's.
fn own_call(call: Option<romacs_vm::host::Blocking>, span: u64) -> Option<(&'static str, &'static str, u128)> {
    call.filter(|call| call.span == span).map(|call| (call.api, call.class, call.since.elapsed().as_millis()))
}

/// One look from whichever thread, forcing the hold only when FLUSH.
fn look_held(flush: bool) {
    let mut watched = WATCHED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Watched { stall, busy, startup } = &mut *watched;
    look(stall, busy, *startup, flush);
}

fn look_now() { look_held(true); }

/// Flush any held stalls as the GUI host exits, even with usage logging off.
pub fn flush() {
    romacs_vm::host::stall_sample_unwatch();
    // A periodic look can already have taken a ready record without writing
    // it yet. Wait for that look as well as for any records still held.
    if THRESHOLD.load(Ordering::Relaxed) != u64::MAX { look_now(); }
}

/// Watch the evaluator, whose thread this is called on: it answers the
/// watchdog's inspections, and its span of work begins now (startup).
/// Stalls past THRESHOLD are recorded. INPUT_EPOCH precedes native input.
pub fn start(threshold: Duration, input_epoch: Instant) {
    let _ = EPOCH.set(input_epoch);
    // Its thread first: with none, nothing is watched or metered.  Its
    // first look comes after LOOK, the watching below begun.
    let started = std::thread::Builder::new().name("romacs-watchdog".into()).spawn(|| loop {
        std::thread::sleep(LOOK);
        look_held(false);
    });
    if let Err(error) = started {
        crate::stderr::line(&format!("romacs: stall watchdog: {error}"));
        return;
    }
    THRESHOLD.store(u64::try_from(threshold.as_nanos()).unwrap_or(u64::MAX), Ordering::Relaxed);
    romacs_vm::host::inspect_watch();
    if let Err(error) = romacs_vm::host::stall_sample_watch() { crate::stderr::line(&format!("romacs: stall sampler: {error}")); }
    working();
    WATCHED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).startup = SINCE.load(Ordering::Relaxed);
    *TAKEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((Meters::now(), 0, now()));
    romacs_vm::host::on_stall_take(look_now, totals);
}

#[cfg(test)]
pub(crate) fn lock_tests() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended_at(since: u64, end: u64, first_key: u64) -> Ended {
        Ended { since, end, first_key, time: 1_800_000_000.25, spent: Meters::default(), blocked_by: Vec::new(), watched: None }
    }

    /// Sol's interleaving: the sampler has picked span A's stall; A ends,
    /// B begins and waits in a metered poll; the sample is taken then.  A
    /// never names B's poll, and names a call of its own.
    #[test]
    fn a_stall_names_only_a_call_its_own_span_began() {
        let (a, b) = (1_000, 2_000);
        let call = |span| Some(romacs_vm::host::Blocking { api: "poll", class: "block", since: Instant::now(), span });
        let mut stall = Stall { since: a, ..Stall::default() };
        stall.calls.push(own_call(call(b), stall.since));
        assert_eq!(stall.calls, [None], "the next span's call is not A's");
        assert_eq!(own_call(call(a), a).map(|(api, class, _)| (api, class)), Some(("poll", "block")));
        assert_eq!(own_call(call(0), a), None, "a call begun between spans is no span's");
    }

    #[test]
    fn a_stall_reports_the_longest_key_wait() {
        let ms = 1_000_000;
        let cases = [
            ("pressed before, taken during", 80, &[][..], 1220, Some("command")),
            ("pressed and taken during", 200, &[][..], 1100, Some("key")),
            ("pressed during, taken after", 0, &[300][..], 1000, Some("key")),
            ("old key taken after", 0, &[80][..], 0, None),
            ("pressed at the end", 0, &[1300][..], 0, None),
            ("pressed at the start", 100, &[][..], 1200, Some("key")),
            ("earlier of two waits", 300, &[200][..], 1100, Some("key")),
            ("same wait from both observations", 200, &[200][..], 1100, Some("key")),
            ("command has the longer wait", 80, &[200][..], 1220, Some("command")),
            ("no keys", 0, &[][..], 0, None),
        ];
        for (case, first, later, wait, kind) in cases {
            let mut ended = ended_at(100 * ms, 1300 * ms, first * ms);
            for &ingress in later { ended.key_taken(ingress * ms); }
            assert_eq!(met(ended.since, ended.end, ended.first_key), (wait, kind), "{case}");
        }
    }

    #[test]
    fn an_ended_stall_says_when_it_ended_even_with_no_key() {
        let ended = ended_at(1, 1_200_000_001, 0);
        let line: serde_json::Value = serde_json::from_str(&record(&Stall::default(), ended.end - ended.since, false, Some(&ended))).unwrap();
        assert_eq!(line["t"].as_f64(), Some(1_800_000_000.25), "{line}");
        assert_eq!(line["met_ms"].as_u64(), Some(0), "{line}");
        assert!(line.get("met").is_none(), "{line}");
    }

    #[test]
    fn a_snapshot_names_its_stack_and_buffer() {
        let snapshot = serde_json::json!({"frames": [{"fn": "romacs-agent--read-journal", "argc": 2},
                                                     {"fn": {"type": "function"}}, {"fn": "romacs-server-start"}],
                                          "buffer": {"str": " *temp*", "len": 7}});
        let (frames, buffer) = stack(&snapshot);
        assert_eq!(frames, ["romacs-agent--read-journal", "<function>", "romacs-server-start"]);
        assert_eq!(buffer.as_deref(), Some(" *temp*"));
    }

    #[test]
    fn a_record_says_how_long_and_where() {
        let stall = Stall { samples: vec![vec!["notmuch-hello".into()]], buffer: Some("*notmuch-hello*".into()), ..Stall::default() };
        let spent = Meters { cpu: 1_204_000_000, gc: 300_000_000, run_delay: Some(3_700_000_000), instructions: Some(9_000_000_000),
                             blocked_calls: 3, blocked: 4_100_000_000, major_faults: Some(12) };
        let waits = romacs_vm::host::Tally { api: "waitpid", class: "block", calls: 2, nanos: 4_000_123_456 };
        let ended = Ended { spent, blocked_by: vec![waits], ..ended_at(60_000_000, 5_219_000_000, 50_000_000) };
        let line: serde_json::Value = serde_json::from_str(&record(&stall, 5_159_000_000, false, Some(&ended))).unwrap();
        assert_eq!(line["kind"], "stall");
        assert_eq!(line["ms"], 5159);
        assert_eq!(line["cpu_ms"], 1204);
        assert_eq!(line["gc_ms"], 300);
        assert_eq!(line["run_delay_ms"], 3700);
        assert_eq!(line["instructions"], 9_000_000_000_u64);
        assert_eq!((line["blocked_calls"].as_u64(), line["blocked_ms"].as_u64(), line["major_faults"].as_u64()), (Some(3), Some(4100), Some(12)));
        assert!(line.get("host_calls").is_none(), "no call seen, none said");
        assert_eq!(line["blocked_by"], serde_json::json!([["waitpid", "block", 2, 4000.123]]));
        assert_eq!(line["during"], "session");
        assert_eq!(line["met"], "command");
        assert_eq!(line["met_ms"], 5169);
        assert_eq!(line["samples"][0][0], "notmuch-hello");
        assert!(line.get("ongoing").is_none());
        let going: serde_json::Value = serde_json::from_str(&record(&stall, 5_159_000_000, false, None)).unwrap();
        assert_eq!(going["ongoing"], true);
        for meter in ["cpu_ms", "run_delay_ms", "gc_ms", "instructions", "blocked_calls", "blocked_ms", "major_faults", "t", "met_ms", "met"] {
            assert!(going.get(meter).is_none(), "an ongoing record without a CPU clock has none of the meters: {meter}");
        }
        let clocked = Stall { cpu_ms: Some(4_900), ..Stall::default() };
        let going: serde_json::Value = serde_json::from_str(&record(&clocked, 5_159_000_000, false, None)).unwrap();
        assert_eq!(going["cpu_ms"], 4_900, "the evaluator's CPU clock is read off its thread: {going}");
        assert!(going.get("instructions").is_none() && going.get("run_delay_ms").is_none(), "{going}");
        let waited = Stall { calls: vec![None, Some(("waitpid", "block", 1800))], ..Stall::default() };
        let line: serde_json::Value = serde_json::from_str(&record(&waited, 5_159_000_000, false, Some(&ended))).unwrap();
        assert_eq!(line["host_calls"], serde_json::json!([null, ["waitpid", "block", 1800]]));
        let uncounted = Ended { spent: Meters { instructions: None, run_delay: None, major_faults: None, ..spent }, ..ended };
        let line: serde_json::Value = serde_json::from_str(&record(&stall, 5_159_000_000, false, Some(&uncounted))).unwrap();
        assert_eq!(line["cpu_ms"], 1204);
        assert!(line.get("instructions").is_none(), "no counter, no count");
        assert!(line.get("run_delay_ms").is_none(), "no statistics, no delay");
        assert!(line.get("major_faults").is_none(), "no stat file, no faults");
    }

    /// A span's run delay is what it grew by; unread at either end, none.
    #[test]
    fn a_spans_run_delay_is_the_difference() {
        let at = |delay| Meters { run_delay: delay, ..Meters::default() };
        assert_eq!(at(Some(900)).since(at(Some(600))).run_delay, Some(300));
        assert_eq!(at(None).since(at(Some(600))).run_delay, None);
        assert_eq!(at(Some(900)).since(at(None)).run_delay, None);
    }

    /// The meters count the calling thread's own CPU time: 20 ms computed
    /// and 40 ms asleep count about 20 ms of the 60.  Read as the watchdog
    /// reads them, without its shared wait hooks, which other tests drive.
    #[test]
    fn the_meters_count_computing_not_waiting() {
        let (start, wall) = (Meters::now(), Instant::now());
        let cpu = romacs_vm::host::thread_cpu_time();
        while romacs_vm::host::thread_cpu_time() - cpu < Duration::from_millis(20) { std::hint::spin_loop(); }
        std::thread::sleep(Duration::from_millis(40));
        let (spent, wall) = (Meters::now().since(start), wall.elapsed());
        assert!(spent.cpu >= 20_000_000, "{spent:?}");
        let wall = u64::try_from(wall.as_nanos()).unwrap();
        assert!(spent.cpu + 30_000_000 <= wall, "the sleep is waiting, not CPU: {spent:?} of {wall}");
        assert_eq!(spent.gc, 0, "no collection ran on this thread");
    }

    /// A span past the threshold that ends between two looks is kept by
    /// its wait, exactly as long as it ran; a shorter one is not.
    #[test]
    fn a_wait_keeps_a_stall_however_briefly_it_overran() {
        let _guard = lock_tests();
        THRESHOLD.store(1_000_000, Ordering::Relaxed);
        working();
        key_taken(EventTime::from_observed_instant(Instant::now()));
        std::thread::sleep(Duration::from_millis(2));
        let before = SystemTime::now();
        waiting();
        let after = SystemTime::now();
        working();
        waiting();
        let ended = std::mem::take(&mut *ENDED.lock().unwrap());
        HELD.store(false, Ordering::Relaxed);
        THRESHOLD.store(u64::MAX, Ordering::Relaxed);
        assert_eq!(ended.len(), 1);
        assert!(ended[0].end - ended[0].since >= 2_000_000);
        let seconds = |time: SystemTime| time.duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
        assert!((seconds(before)..=seconds(after)).contains(&ended[0].time));
        let span = &ended[0];
        let line: serde_json::Value = serde_json::from_str(&record(&Stall::default(), span.end - span.since, false, Some(span))).unwrap();
        assert_eq!(line["met"], "key", "{line}");
        assert!(line["met_ms"].as_u64().unwrap() >= 2, "{line}");
    }

    #[test]
    fn a_periodic_look_respects_the_hold() {
        let _guard = lock_tests();
        THRESHOLD.store(0, Ordering::Relaxed);
        working();
        waiting();
        THRESHOLD.store(u64::MAX, Ordering::Relaxed);
        let end = ENDED.lock().unwrap().front().unwrap().end;
        let mut watched = None;
        let early = take_ended(&mut watched, || Some(end + 499_999_999));
        let ready = take_ended(&mut watched, || Some(end + 500_000_000));
        assert!(early.is_empty(), "an ended stall is still held: {early:?}");
        assert_eq!(ready.len(), 1, "{ready:?}");
    }

    #[test]
    fn a_key_updates_a_held_stall_until_the_watcher_takes_it() {
        let _guard = lock_tests();
        let at = Instant::now();
        let epoch = *EPOCH.get_or_init(|| at);
        let since = tick(at, epoch);
        let end = tick(at + Duration::from_secs(2), epoch);
        let key = |ms| EventTime::from_observed_instant(at + Duration::from_millis(ms));
        {
            let mut held = ENDED.lock().unwrap();
            assert!(held.is_empty());
            held.push_back(ended_at(since, end, 0));
            HELD.store(true, Ordering::Relaxed);
        }
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let watch = scope.spawn(|| {
                let mut watched = Some(Stall { since, samples: vec![vec!["blocked".into()]], ..Stall::default() });
                let early = take_ended(&mut watched, || Some(end + 499_999_999));
                barrier.wait();
                barrier.wait();
                let ready = take_ended(&mut watched, || Some(end + 500_000_000));
                barrier.wait();
                barrier.wait();
                let repeated = take_ended(&mut watched, || None);
                (early, ready, repeated)
            });
            barrier.wait();
            key_taken(key(400));
            barrier.wait();
            barrier.wait();
            key_taken(key(200));
            barrier.wait();
            let (early, ready, repeated) = watch.join().unwrap();
            assert!(early.is_empty());
            assert!(repeated.is_empty());
            assert_eq!(ready.len(), 1);
            let kept = &ready[0];
            assert_eq!(met(kept.since, kept.end, kept.first_key), (1600, Some("key")));
            assert_eq!(kept.watched.as_ref().unwrap().samples[0], ["blocked"]);
            assert!(!HELD.load(Ordering::Relaxed));
        });
    }

    /// A stall that ended just before the session does, with no look since
    /// and the last look's record of it still kept as going: the last take
    /// records it as it ended, and says nothing is going.
    #[test]
    fn the_last_take_records_a_stall_that_ended_since_the_last_look() {
        let _guard = lock_tests();
        THRESHOLD.store(1_000_000, Ordering::Relaxed);
        romacs_vm::host::on_stall_take(look_now, totals);
        working();
        std::thread::sleep(Duration::from_millis(2));
        look_now();
        assert!(romacs_vm::host::take_stalls(false).0.is_empty(), "nothing ended yet");
        waiting();
        let (lines, _) = romacs_vm::host::take_stalls(true);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(!lines[0].contains("ongoing"), "{}", lines[0]);
        assert!(romacs_vm::host::take_stalls(true).0.is_empty(), "the last take cannot repeat it");
        THRESHOLD.store(u64::MAX, Ordering::Relaxed);
    }

    /// A late cooperative inspection answered after the stall ended (or in a
    /// later span) is dropped and never blames another command.
    #[test]
    fn a_late_cooperative_answer_for_another_span_is_dropped() {
        let _guard = lock_tests();
        let g1 = romacs_vm::host::inspect_raise();
        let mut stall = Stall { since: 1_000, asked: Some(g1), asked_in: Some("lisp"), ..Stall::default() };
        romacs_vm::host::set_span(2_000);
        romacs_vm::host::inspect_publish(g1, r#"{"frames":[{"fn":"next-cmd"}]}"#.into());
        stall.collect();
        assert!(stall.samples.is_empty(), "reply from span 2000 must not blame span 1000");
        assert!(stall.asked.is_none());

        let g2 = romacs_vm::host::inspect_raise();
        stall.asked = Some(g2);
        stall.asked_in = Some("lisp");
        romacs_vm::host::set_span(1_000);
        romacs_vm::host::inspect_publish(g2, r#"{"frames":[{"fn":"own-cmd"}]}"#.into());
        stall.collect();
        romacs_vm::host::set_span(0);
        assert_eq!(stall.samples, vec![vec!["own-cmd".to_owned()]]);
        assert_eq!(stall.sample_info[0]["in"], "lisp");
    }

    /// A stall going on is said at 10 s, 30 s, then each minute.
    #[test]
    fn an_ongoing_stall_is_said_again_and_again() {
        let due: Vec<u64> = (0..5).map(|said| said_due(said).as_secs()).collect();
        assert_eq!(due, [10, 30, 90, 150, 210]);
        let mut times = 0;
        let second = 1_000_000_000;
        assert!(!said(&mut times, 9 * second));
        assert!(said(&mut times, 10 * second) && !said(&mut times, 11 * second));
        assert!(said(&mut times, 100 * second), "looked at late: said once");
        assert_eq!(times, 3, "past 10, 30 and 90 s");
    }

    /// A stall's time is the stall's: once it ends, the window after it is
    /// judged afresh, no busy stretch dated from before it.
    #[test]
    fn a_stall_is_not_said_busy_after_it_ends() {
        let _guard = lock_tests();
        let second = 1_000_000_000;
        let (mut stall, mut busy) = (None, busy::Watch::NONE);
        SINCE.store(0, Ordering::Relaxed);
        let start = now();
        assert!(busy::look(&mut busy, span::read_at(start)).is_none());
        THRESHOLD.store(1, Ordering::Relaxed);
        SINCE.store(start, Ordering::Relaxed);
        look(&mut stall, &mut busy, 0, false);
        assert!(stall.is_some(), "a stall is watched");
        SINCE.store(0, Ordering::Relaxed);
        BUSY.fetch_add(20 * second, Ordering::Relaxed);
        assert!(busy::look(&mut busy, span::read_at(start + 21 * second)).is_none(), "the stall's 20 s are not a stretch");
        assert!(busy::look(&mut busy, span::read_at(start + 22 * second)).is_none(), "nor the idle second after");
        THRESHOLD.store(u64::MAX, Ordering::Relaxed);
    }

    /// A stall that began and ended between two looks, never seen running
    /// past the threshold, is no busy stretch either: its end alone
    /// discards the window it fell in.
    #[test]
    fn a_stall_ended_unseen_between_looks_is_not_said_busy() {
        let _guard = lock_tests();
        let second = 1_000_000_000;
        let mut busy = busy::Watch::NONE;
        SINCE.store(0, Ordering::Relaxed);
        let start = now();
        assert!(busy::look(&mut busy, span::read_at(start)).is_none());
        THRESHOLD.store(1, Ordering::Relaxed);
        working();
        waiting();
        THRESHOLD.store(u64::MAX, Ordering::Relaxed);
        ENDED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        HELD.store(false, Ordering::Relaxed);
        // The stall's 10 s, as its end counted them.
        BUSY.fetch_add(10 * second, Ordering::Relaxed);
        assert!(busy::look(&mut busy, span::read_at(start + 10 * second)).is_none(), "the stall's time is not a stretch");
        assert!(busy::look(&mut busy, span::read_at(start + 11 * second)).is_none(), "nor the idle second after");
    }

    /// One look judges a stall and a busy window at the one tick its span
    /// was read at.  A span begun 9 s into a busy stretch, read at 9.995 s,
    /// is short of a stall then, and the stretch short of being said.  It
    /// ends a stall at 10.010 s; the look at 10.020 s drops the stretch.
    /// Neither is said as a busy stretch.
    #[test]
    fn one_look_judges_a_stall_and_a_busy_window_at_one_tick() {
        let _guard = lock_tests();
        let (second, ms) = (1_000_000_000, 1_000_000);
        THRESHOLD.store(second, Ordering::Relaxed);
        let (mut stall, mut busy) = (None, busy::Watch::NONE);
        let start = 1_000;
        SINCE.store(0, Ordering::Relaxed);
        assert!(running(&mut stall, &mut busy, 0, span::read_at(start)).is_none());
        for n in 1..=9 {
            BUSY.fetch_add(second, Ordering::Relaxed);
            assert!(running(&mut stall, &mut busy, 0, span::read_at(start + n * second)).is_none(), "{n} s: not yet said");
        }
        SINCE.store(start + 9 * second, Ordering::Relaxed);
        assert!(running(&mut stall, &mut busy, 0, span::read_at(start + 9_995 * ms)).is_none(), "9.995 s: neither a stall nor said");
        assert!(stall.is_none());
        SINCE.store(0, Ordering::Relaxed);
        BUSY.fetch_add(1_010 * ms, Ordering::Relaxed);
        STALLS_ENDED.fetch_add(1, Ordering::Relaxed);
        assert!(running(&mut stall, &mut busy, 0, span::read_at(start + 10_020 * ms)).is_none(), "the stall's end drops the stretch");
        THRESHOLD.store(u64::MAX, Ordering::Relaxed);
    }

    /// Past its SAMPLES, a stall keeps its first ones and its latest last.
    #[test]
    fn a_long_stall_keeps_its_latest_sample_last() {
        let mut stall = Stall::default();
        for n in 0..SAMPLES + 5 {
            stall.commit(vec![format!("f{n}")], serde_json::json!({"at_ms": n}), None);
        }
        assert_eq!(stall.samples.len(), SAMPLES);
        assert_eq!(stall.samples[0], ["f0"]);
        assert_eq!(stall.samples[SAMPLES - 2], [format!("f{}", SAMPLES - 2)]);
        assert_eq!(stall.samples[SAMPLES - 1], [format!("f{}", SAMPLES + 4)]);
        assert_eq!(stall.sample_info.len(), SAMPLES);
        assert_eq!(stall.every(), LATEST);
    }

    /// A pass that takes input without waiting ends a span and counts; a
    /// wait ends it and counts; the time worked holds the span running.
    #[test]
    fn passes_and_waits_end_spans_and_count() {
        let _guard = lock_tests();
        THRESHOLD.store(u64::MAX - 1, Ordering::Relaxed);
        let counted = || [&PASSES, &IDLE_ROUNDS, &WAITS].map(|count| count.load(Ordering::Relaxed));
        let before = counted();
        working();
        let span = SINCE.load(Ordering::Relaxed);
        assert_ne!(span, 0);
        assert_eq!(span::read().worked(span + 5), BUSY.load(Ordering::Relaxed) + 5, "the span running counts");
        input_taken();
        input_taken();
        idle_round();
        assert_ne!(SINCE.load(Ordering::Relaxed), span, "a pass ends a span");
        waiting();
        assert_eq!(SINCE.load(Ordering::Relaxed), 0);
        let after = counted();
        assert_eq!([after[0] - before[0], after[1] - before[1], after[2] - before[2]], [2, 1, 1]);
        THRESHOLD.store(u64::MAX, Ordering::Relaxed);
    }

    /// Raising an unanswered cooperative inspection leaves `cpu_last` intact;
    /// only committing a sample advances the CPU baseline.
    #[test]
    fn cpu_last_advances_only_when_a_sample_is_committed() {
        let _guard = lock_tests();
        let base = Duration::from_millis(100);
        let mut stall = Stall { since: 1_000, cpu_last: Some(base), ..Stall::default() };
        // The evaluator runs Lisp, so an inspection is asked. The glance is
        // given: one read off this process would see the primitives other
        // tests run (`stall_sample::current_native`).
        stall.take(busy::Glance::Ask("lisp"), Some(Duration::from_millis(300)));
        assert!(stall.asked.is_some());
        assert!(stall.samples.is_empty());
        assert_eq!(stall.cpu_last, Some(base), "uncommitted tick must not advance cpu_last");
        stall.commit(vec!["fn".into()], serde_json::json!({"at_ms": 500, "in": "lisp"}), Some(Duration::from_millis(350)));
        assert_eq!(stall.cpu_last, Some(Duration::from_millis(350)));
        assert_eq!(stall.sample_info[0]["cpu_ms"], 250);
    }
}

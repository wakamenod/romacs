//! `romacs --restart-supervise PLAN`: a restart's supervisor, run outside
//! the session it restarts (lisp/session/warm-restart.el `romacs-restart`).
//! The old session wrote its image and the PLAN, a JSON file, and is
//! ending. The supervisor waits for it to end, starts the target build
//! as the same server, through that build's own client, restoring the
//! image, then asks the new session, over its socket, until it is the
//! target (its executable), shows a window, has run its init, its restore
//! has not failed, and it answers within a second twice in a row (its
//! restore goes on behind the progress bar), or a deadline passes. A
//! target that fails is asked what it is running (its inspect endpoint, the
//! reply kept beside the record), stopped, and the old build started again
//! with the image kept for it, judged the same way. Every phase is written to the plan's record,
//! each change in what a starting session still lacks among them (`-waiting`), a
//! JSON file the session that serves reads back (`romacs_restart_status`),
//! and the serving session is told the verdict (`romacs-restart-verdict`).
use serde_json::{Value as Json, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The form a session answers about itself: what the checks read. Plain
/// Lisp every build has, so an older build being rolled back to answers it.
const HEALTH: &str = r#"(json-serialize
  (list :pid (emacs-pid)
        :exe (expand-file-name invocation-name invocation-directory)
        :init (if after-init-time t :false)
        :window (if (seq-some (lambda (f) (and (frame-visible-p f) (display-graphic-p f))) (frame-list)) t :false)
        :restore (let ((step (and (boundp 'romacs-progress-state) (alist-get 'restore romacs-progress-state))))
                   (cond (step (symbol-name (plist-get step :status)))
                         ((bound-and-true-p warm-restart-last-report)
                          (if (plist-get warm-restart-last-report :error) "failed" "done"))
                         (t "pending")))
        :restoreError (or (plist-get (bound-and-true-p warm-restart-last-report) :error) :null)
        :agents (let ((step (and (boundp 'romacs-progress-state) (alist-get 'agents romacs-progress-state))))
                  (if step (symbol-name (plist-get step :status)) :null))))"#;

/// One side of a restart: the build that starts, and how.
#[derive(Clone, Debug, PartialEq)]
struct Side {
    exe: PathBuf,
    flags: Vec<String>,
    set: Vec<(String, String)>,
    unset: Vec<String>,
}

#[derive(Debug, PartialEq)]
struct Plan {
    server: String,
    image: PathBuf,
    keep: PathBuf,
    record: PathBuf,
    old_pid: u32,
    target: Side,
    old: Side,
    exit: Duration,
    start: Duration,
    ready: Duration,
}

fn side(json: &Json) -> Option<Side> {
    let strings = |key: &str| -> Vec<String> {
        json[key].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default()
    };
    Some(Side {
        exe: PathBuf::from(json["exe"].as_str()?),
        flags: strings("flags"),
        set: json["set"].as_object().map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect())
            .unwrap_or_default(),
        unset: strings("unset"),
    })
}

fn plan(json: &Json) -> Result<Plan, String> {
    let path = |key: &str| json[key].as_str().map(PathBuf::from).ok_or(format!("the plan has no {key}"));
    let seconds = |key: &str, default: u64| Duration::from_secs(json["deadlines"][key].as_u64().unwrap_or(default));
    Ok(Plan {
        server: json["server"].as_str().ok_or("the plan names no server")?.to_owned(),
        image: path("image")?,
        keep: path("keep")?,
        record: path("record")?,
        old_pid: json["old"]["pid"].as_u64().and_then(|p| u32::try_from(p).ok()).ok_or("the plan has no old pid")?,
        target: side(&json["target"]).ok_or("the plan has no target")?,
        old: side(&json["old"]).ok_or("the plan has no old build")?,
        exit: seconds("exit", 60),
        start: seconds("start", 180),
        ready: seconds("ready", 300),
    })
}

/// What a session's HEALTH answer says is missing for it to count as up,
/// as SIDE's: None when nothing is.
fn missing(health: &Json, side: &Side) -> Option<String> {
    let exe = health["exe"].as_str().map(PathBuf::from);
    let same = |a: &Path, b: &Path| a.canonicalize().ok().zip(b.canonicalize().ok()).is_some_and(|(a, b)| a == b);
    if !exe.as_deref().is_some_and(|exe| same(exe, &side.exe)) {
        return Some(format!("identity: it runs {}, not {}", exe.map_or("?".into(), |e| e.display().to_string()), side.exe.display()));
    }
    if health["window"] != json!(true) { return Some("window: no window shown".into()); }
    if health["init"] != json!(true) { return Some("init: not done".into()); }
    // A restore still going on is no obstacle: it goes on behind the
    // progress bar while the session answers.
    match health["restore"].as_str() {
        Some("failed") => Some(format!("restore: failed: {}", health["restoreError"].as_str().unwrap_or("?"))),
        _ => None,
    }
}

/// How fast a session must answer to be up, and how many answers in a row.
const ANSWER: Duration = Duration::from_secs(1);
const ANSWERS: u32 = 2;

/// The record: the plan's phases, checks and verdict, rewritten whole at
/// each change so a reader never sees half of it.
struct Record { path: PathBuf, json: Json, begun: Instant }

impl Record {
    /// The record of PLAN, written to PATH, begun now: `begun` in epoch
    /// seconds, of which a phase's `at` is seconds past, beside the clocks
    /// the new session's own records keep (its usage log's `t`).
    fn begin(path: PathBuf, plan: Json) -> Self {
        // HOST(SystemTime::now, pure): the record's start as wall time, for a reader to line it up with other logs
        let begun = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        // HOST(Instant::now, pure): the monotonic start each phase's `at' is measured from
        let start = Instant::now();
        Record { path, json: json!({"plan": plan, "phases": [], "state": "begun", "begun": begun}), begun: start }
    }

    fn note(&mut self, phase: &str, detail: Json) {
        let at = (self.begun.elapsed().as_secs_f64() * 100.0).round() / 100.0;
        if let Some(phases) = self.json["phases"].as_array_mut() { phases.push(json!({"phase": phase, "at": at, "detail": detail})); }
        self.json["state"] = json!(phase);
        let temporary = self.path.with_extension("json.tmp");
        if std::fs::write(&temporary, format!("{}\n", self.json)).is_ok() { let _ = std::fs::rename(&temporary, &self.path); }
    }
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().next()) != Some("Z"))
}

fn wait_until(deadline: Instant, mut done: impl FnMut() -> bool) -> bool {
    while Instant::now() < deadline {
        if done() { return true; }
        std::thread::sleep(Duration::from_millis(200));
    }
    done()
}

fn unit(server: &str) -> String { format!("romacs-server-{server}") }

/// The server unit's state, or None without a user manager.
fn unit_state(server: &str) -> Option<String> {
    let out = romacs_vm::host::child("systemctl").args(["--user", "show", "-p", "ActiveState", "--value", &unit(server)])
        .stdin(std::process::Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn signal(pid: u32, signal: rustix::process::Signal) {
    // A stale number is ESRCH: nothing to end.
    if let Some(pid) = i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw) {
        let _ = rustix::process::kill_process(pid, signal);
    }
}

/// SIDE's command for server NAME, with ARGS after its launch flags.
fn command(side: &Side, server: &str, args: &[&str]) -> std::process::Command {
    let mut command = romacs_vm::host::child(&side.exe);
    command.args(["--server", server]).args(args);
    for name in &side.unset { command.env_remove(name); }
    for (name, value) in &side.set { command.env(name, value); }
    command.stdin(std::process::Stdio::null());
    command
}

/// The most of a child's stream kept; the rest is read and dropped.
const OUTPUT_KEPT: usize = 8 << 20;
/// The most of a child's stream one turn reads: a default pipe's worth.
const TURN: usize = 64 << 10;
/// How long a wait for a child sleeps at most without a process descriptor
/// to wake it at its exit.
const EXIT_POLL: Duration = Duration::from_millis(20);

/// A child's stream, read without blocking on this thread: what it kept,
/// and whether it is still open.
struct Stream {
    file: std::fs::File,
    kept: Vec<u8>,
    open: bool,
}

impl Stream {
    fn new(fd: impl Into<std::os::fd::OwnedFd>) -> std::io::Result<Self> {
        let fd = fd.into();
        rustix::io::ioctl_fionbio(&fd, true)?;
        Ok(Self { file: fd.into(), kept: Vec::new(), open: true })
    }

    /// One turn's read of what the stream holds now, LIMIT bytes and a
    /// [`TURN`] at most, never waiting for more: a writer that never stops
    /// cannot keep the other stream, the child's end or the deadline from
    /// their turn.  Its first [`OUTPUT_KEPT`] bytes are kept; how many it
    /// read.
    fn take(&mut self, limit: usize) -> usize {
        if !self.open || limit == 0 { return 0; }
        let mut buffer = vec![0; limit.min(TURN)];
        match std::io::Read::read(&mut self.file, &mut buffer) {
            Ok(0) => { self.open = false; 0 }
            Ok(read) => {
                let room = OUTPUT_KEPT.saturating_sub(self.kept.len());
                self.kept.extend_from_slice(&buffer[..read.min(room)]);
                read
            }
            Err(error) if matches!(error.kind(), std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock) => 0,
            Err(_) => { self.open = false; 0 }
        }
    }

    /// Once the child ended: what the stream holds then, all of it (a pipe
    /// it enlarged holds more than a turn), and none written after by a
    /// descendant writing on.  Where the count cannot be read, a turn.
    fn finish(&mut self) {
        let queued = rustix::io::ioctl_fionread(&self.file).ok().and_then(|n| usize::try_from(n).ok()).unwrap_or(TURN);
        self.finish_to(queued);
    }

    /// Read QUEUED bytes, the stream's count when its child ended, and no
    /// more: fewer at its end, or once nothing more is there.
    fn finish_to(&mut self, queued: usize) {
        let mut left = queued;
        while self.open && left > 0 {
            let read = self.take(left);
            if read == 0 { break; }
            left = left.saturating_sub(read);
        }
    }
}

/// Wait until one of STREAMS holds more, the child's EXITED descriptor
/// says it ended, or DEADLINE ([`EXIT_POLL`] at most without one).
fn ready(streams: &[Stream], exited: Option<&std::os::fd::OwnedFd>, deadline: Instant) {
    use rustix::event::{PollFd, PollFlags};
    let mut fds: Vec<PollFd<'_>> = streams.iter().filter(|stream| stream.open)
        .map(|stream| PollFd::new(&stream.file, PollFlags::IN)).collect();
    fds.extend(exited.map(|fd| PollFd::new(fd, PollFlags::IN)));
    let mut left = deadline.saturating_duration_since(Instant::now());
    if exited.is_none() { left = left.min(EXIT_POLL); }
    let timeout = rustix::event::Timespec::try_from(left).ok();
    let _ = rustix::event::poll(&mut fds, timeout.as_ref());
}

/// A command's exit status and output, or why it gave none.
type Answer = Result<(i32, String), String>;

/// Run COMMAND for at most LIMIT, its output read meanwhile on this thread:
/// its status and its output, or why not.  Once it ends, what its streams
/// hold then is its output (`Stream::finish`): a descendant holding them
/// open or writing on is not waited for.  Past LIMIT it is killed and
/// reaped.
fn run(mut command: std::process::Command, limit: Duration) -> Answer {
    let mut child = command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .spawn().map_err(|e| e.to_string())?;
    let streams = [child.stdout.take().map(Stream::new), child.stderr.take().map(Stream::new)];
    let exited = i32::try_from(child.id()).ok()
        .and_then(|pid| romacs_keeper::spawn::Pidfd::open(pid).ok()).map(std::os::fd::OwnedFd::from);
    let deadline = Instant::now() + limit;
    let mut streams: Vec<Stream> = match streams.into_iter().flatten().collect() {
        Ok(streams) => streams,
        Err(error) => { let _ = child.kill(); let _ = child.wait(); return Err(error.to_string()); }
    };
    loop {
        for stream in &mut streams { stream.take(TURN); }
        match child.try_wait() {
            Ok(Some(status)) => {
                for stream in &mut streams { stream.finish(); }
                let text: String = streams.iter().map(|stream| String::from_utf8_lossy(&stream.kept).into_owned()).collect();
                return Ok((status.code().unwrap_or(-1), text));
            }
            Ok(None) if Instant::now() < deadline => ready(&streams, exited.as_ref(), deadline),
            ended => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ended.err().map_or_else(|| format!("no answer within {}s", limit.as_secs()), |e| e.to_string()));
            }
        }
    }
}

/// A Lisp string as the client prints it, read back.
fn lisp_string(printed: &str) -> Option<String> {
    let inner = printed.trim().strip_prefix('"')?.strip_suffix('"')?;
    let mut text = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' { text.push(match chars.next()? { 'n' => '\n', 't' => '\t', other => other }); } else { text.push(c); }
    }
    Some(text)
}

/// The process serving SERVER that was started restoring IMAGE, as its
/// command line says: the server an attempt started, found whether or not
/// it answers (a restart's image path names one restart alone).
fn server_pid(server: &str, image: &str) -> Option<u32> {
    std::fs::read_dir("/proc").ok()?.flatten().find_map(|entry| {
        let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
        let cmdline = std::fs::read(entry.path().join("cmdline")).ok()?;
        let args: Vec<&[u8]> = cmdline.split(|b| *b == 0).collect();
        let serves = args.windows(2).any(|pair| pair[0] == b"--serve" && pair[1] == server.as_bytes());
        (serves && args.contains(&image.as_bytes())).then_some(pid)
    })
}

/// Start SIDE as the server, restoring IMAGE, and judge it: None when it
/// is up, else what failed. The pid of the server it started, when one
/// runs, answering or not.
fn attempt(plan: &Plan, side: &Side, image: &Path, label: &str, record: &mut Record) -> (Option<String>, Option<u32>) {
    let (failed, pid) = judge(plan, side, image, label, record);
    (failed, pid.or_else(|| server_pid(&plan.server, &image.display().to_string())))
}

fn judge(plan: &Plan, side: &Side, image: &Path, label: &str, record: &mut Record) -> (Option<String>, Option<u32>) {
    let image = image.display().to_string();
    let mut args: Vec<&str> = vec!["-n"];
    args.extend(side.flags.iter().map(String::as_str));
    args.extend(["--restore", image.as_str()]);
    let mut start = command(side, &plan.server, &args);
    start.env("ROMACS_SERVER_START_TIMEOUT", plan.start.as_secs().to_string());
    record.note(&format!("{label}-starting"), json!({"exe": side.exe, "image": image}));
    match run(start, plan.start + Duration::from_secs(10)) {
        Ok((0, _)) => record.note(&format!("{label}-serving"), json!({})),
        Ok((code, out)) => return (Some(format!("start: the client ended with {code}: {}", tail(&out))), None),
        Err(why) => return (Some(format!("start: {why}")), None),
    }
    let deadline = Instant::now() + plan.ready;
    let mut last = String::from("no answer");
    let mut noted: Option<String> = None;
    let mut pid = None;
    // Up: the target's build, its window and init, answering within
    // ANSWER that many times in a row (its restore may go on).
    let mut answered = 0;
    while Instant::now() < deadline {
        let asked = Instant::now();
        let answer = run(command(side, &plan.server, &["--no-start", "-e", HEALTH]), Duration::from_secs(30));
        let took = asked.elapsed();
        let (health, why) = assess(answer, took, side);
        pid = health.as_ref().and_then(|h| h["pid"].as_u64()).and_then(|p| u32::try_from(p).ok()).or(pid);
        match why {
            None => {
                answered += 1;
                if answered >= ANSWERS {
                    let mut health = health.unwrap_or_default();
                    health["answered"] = json!(took.as_secs_f64());
                    record.note(&format!("{label}-up"), health);
                    return (None, pid);
                }
            }
            Some(why) => {
                answered = 0;
                last = why;
                // What up waits for, each time it changes.
                if new_reason(noted.as_deref(), &last) {
                    record.note(&format!("{label}-waiting"), waiting(&last, took, health));
                    noted = Some(last.clone());
                }
            }
        }
        std::thread::sleep(Duration::from_millis(if answered > 0 { 500 } else { 1000 }));
    }
    (Some(last), pid)
}

/// One health ANSWER that took TOOK, read as SIDE's: the session's answer
/// when it gave one, and what keeps it from counting as up (None: nothing).
fn assess(answer: Answer, took: Duration, side: &Side) -> (Option<Json>, Option<String>) {
    match answer {
        Ok((0, out)) => match lisp_string(&out).and_then(|text| serde_json::from_str::<Json>(&text).ok()) {
            Some(health) => {
                let slow = (took > ANSWER).then(|| format!("answer: slower than {} s: {:.1} s", ANSWER.as_secs(), took.as_secs_f64()));
                let why = missing(&health, side).or(slow);
                (Some(health), why)
            }
            None => (None, Some(format!("unreadable: {}", tail(&out)))),
        },
        Ok((code, out)) => (None, Some(format!("client: the client ended with {code}: {}", tail(&out)))),
        Err(why) => (None, Some(format!("no answer: {why}"))),
    }
}

/// A `-waiting` phase's detail: WHY the session is not up yet, how long
/// its answer TOOK, and the answer, HEALTH, when it gave one.
fn waiting(why: &str, took: Duration, health: Option<Json>) -> Json {
    let mut detail = json!({"reason": why, "took": took.as_secs_f64()});
    if let Some(health) = health { detail["health"] = health; }
    detail
}

/// Whether WHY, a reason a session is not up yet, is a new one after
/// NOTED, the one noted last: its kind (the words before its first colon:
/// `window`, `init`, `answer`, ...) changed.
fn new_reason(noted: Option<&str>, why: &str) -> bool {
    fn kind(why: &str) -> &str { why.split_once(':').map_or(why, |(kind, _)| kind) }
    noted.map(kind) != Some(kind(why))
}

fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(5)..].join(" | ")
}

/// End the server a failed attempt left: its unit stopped (TERM: a stop,
/// not a crash), and its process ended either way, so the next client
/// finds no server answering and starts its own.
fn stop(server: &str, pid: Option<u32>) {
    if unit_state(server).is_some_and(|state| state == "active" || state == "activating") {
        let _ = romacs_vm::host::child("systemctl").args(["--user", "stop", &unit(server)]).status();
    }
    if let Some(pid) = pid.filter(|&pid| alive(pid)) {
        signal(pid, rustix::process::Signal::TERM);
        if !wait_until(Instant::now() + Duration::from_secs(15), || !alive(pid)) { signal(pid, rustix::process::Signal::KILL); }
    }
}

/// The unit of the server is gone or inactive: a new one can start.
fn settled(server: &str) -> bool {
    unit_state(server).is_none_or(|state| matches!(state.as_str(), "inactive" | "failed" | ""))
}

/// How long the supervisor waits for a session's inspect endpoint: its own
/// waits for a safe point and for its client, and a margin.
const INSPECT: Duration = Duration::from_secs(10);

/// What the session serving SERVER is running, asked over its inspect
/// endpoint, off its evaluator, by the client of the supervisor's own build
/// (`romacs-mcp --inspect`, beside it): the reply kept whole at KEEP, and
/// what it says (`inspection`), or why there is none.
fn inspect(server: &str, keep: &Path) -> Json {
    let client = match std::env::current_exe() {
        Ok(exe) => exe.with_file_name("romacs-mcp"),
        Err(error) => return json!({"error": format!("no client: {error}")}),
    };
    let mut command = romacs_vm::host::child(&client);
    command.args(["--inspect", "--server", server]).stdin(std::process::Stdio::null());
    match run(command, INSPECT) {
        Ok((0, out)) => {
            let mut said = inspection(&out);
            match keep_private(keep, &out) {
                Ok(()) => said["file"] = json!(keep),
                Err(error) => said["file_error"] = json!(format!("{}: {error}", keep.display())),
            }
            said
        }
        Ok((code, out)) => json!({"error": format!("the client ended with {code}: {}", tail(&out))}),
        Err(why) => json!({"error": why}),
    }
}

/// Write TEXT to PATH whole and private (it holds a session's stack, its
/// arguments too): a new temporary file only this user reads, never
/// through a link, then renamed over PATH.
fn keep_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let temporary = path.with_extension("json.tmp");
    // A temporary file a crashed supervisor left, or a link: removed, never followed.
    let _ = std::fs::remove_file(&temporary);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
        .custom_flags(libc::O_NOFOLLOW).open(&temporary)?;
    let written = file.write_all(text.as_bytes()).and_then(|()| file.sync_all());
    drop(file);
    written.and_then(|()| std::fs::rename(&temporary, path)).inspect_err(|_| { let _ = std::fs::remove_file(&temporary); })
}

/// The frames an inspect REPLY shows, innermost first, at most this many.
const INSPECT_FRAMES: usize = 16;

/// What an inspect REPLY says: its status (`ok`, or `busy` when the session
/// reached no safe point, its snapshot then an older one), generation and
/// age, and its stack's functions, innermost first.
fn inspection(reply: &str) -> Json {
    let Some(answer) = reply.lines().find_map(|line| serde_json::from_str::<Json>(line).ok()) else {
        return json!({"error": format!("unreadable: {}", tail(reply))});
    };
    let frames: Vec<Json> = answer["snapshot"]["frames"].as_array().map(|frames| {
        frames.iter().take(INSPECT_FRAMES).map(|frame| match &frame["fn"] {
            Json::String(name) => json!(name),
            other => json!(format!("<{}>", other["type"].as_str().unwrap_or("?"))),
        }).collect()
    }).unwrap_or_default();
    json!({"status": answer["status"], "generation": answer["generation"], "age_ms": answer["age_ms"],
           "depth": answer["snapshot"]["depth"], "frames": frames})
}

fn tell(side: &Side, server: &str, record: &Path) {
    let form = format!("(when (fboundp 'romacs-restart-verdict) (romacs-restart-verdict {}) t)",
                       romacs_vm_gui::startup::lisp_string(&record.display().to_string()));
    let _ = run(command(side, server, &["--no-start", "-e", &form]), Duration::from_secs(30));
}

fn notify(title: &str, body: &str) {
    let _ = romacs_vm::host::child("notify-send").env_remove("LD_LIBRARY_PATH")
        .args(["-u", "critical", "-a", "Romacs", title, body]).status();
}

/// The target, PID, failed for WHY: noted, asked what it was running
/// before it is stopped, then stopped and its server gone.
fn give_up(plan: &Plan, record: &mut Record, why: &str, pid: Option<u32>) {
    record.json["failed"] = json!(why);
    record.note("target-failed", json!({"why": why}));
    record.note("target-inspected", inspect(&plan.server, &plan.record.with_extension("inspect.json")));
    stop(&plan.server, pid);
    wait_until(Instant::now() + Duration::from_secs(30), || settled(&plan.server));
}

pub fn supervise(argv: &[String]) -> i32 {
    let Some(path) = argv.get(1) else {
        eprintln!("usage: romacs --restart-supervise PLAN");
        return 2;
    };
    let json: Json = match std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string())) {
        Ok(json) => json,
        Err(error) => { eprintln!("romacs: restart plan {path}: {error}"); return 2; }
    };
    let plan = match plan(&json) {
        Ok(plan) => plan,
        Err(error) => { eprintln!("romacs: restart plan {path}: {error}"); return 2; }
    };
    let mut record = Record::begin(plan.record.clone(), json);
    // The old session ends: its hooks may take a while; past the deadline
    // its image is already written, and it is ended.
    if !wait_until(Instant::now() + plan.exit, || !alive(plan.old_pid)) {
        record.note("old-killed", json!({"after": plan.exit.as_secs()}));
        signal(plan.old_pid, rustix::process::Signal::TERM);
        if !wait_until(Instant::now() + Duration::from_secs(10), || !alive(plan.old_pid)) { signal(plan.old_pid, rustix::process::Signal::KILL); }
    }
    wait_until(Instant::now() + Duration::from_secs(30), || settled(&plan.server));
    record.note("old-gone", json!({}));
    let (failed, pid) = attempt(&plan, &plan.target, &plan.image, "target", &mut record);
    let Some(why) = failed else {
        record.json["verdict"] = json!("verified");
        record.note("verified", json!({"seconds": record.begun.elapsed().as_secs_f64()}));
        tell(&plan.target, &plan.server, &plan.record);
        return 0;
    };
    give_up(&plan, &mut record, &why, pid);
    let (failed, _) = attempt(&plan, &plan.old, &plan.keep, "rollback", &mut record);
    match failed {
        None => {
            record.json["verdict"] = json!("rolled-back");
            record.note("rolled-back", json!({"seconds": record.begun.elapsed().as_secs_f64()}));
            tell(&plan.old, &plan.server, &plan.record);
            notify("Romacs restart rolled back", &format!("{why}\nRecord: {}", plan.record.display()));
            0
        }
        Some(again) => {
            record.json["verdict"] = json!("rollback-failed");
            record.note("rollback-failed", json!({"why": again}));
            notify("Romacs restart failed", &format!("{why}; the rollback too: {again}\nImage: {}\nRecord: {}",
                                                     plan.keep.display(), plan.record.display()));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Json {
        json!({"server": "s", "image": "/i/a.image", "keep": "/r/a.image", "record": "/r/a.json",
               "old": {"pid": 7, "exe": "/old/romacs-vm-gui", "flags": ["--loadup"]},
               "target": {"exe": "/new/romacs-vm-gui", "flags": ["--loadup"], "set": {"ROMACS_RUNTIME_ROOT": "/new"},
                          "unset": ["ROMACS_LISP_DIR"]},
               "deadlines": {"ready": 5}})
    }

    #[test]
    fn a_plan_reads_its_sides_and_deadlines() {
        let plan = plan(&example()).unwrap();
        assert_eq!(plan.old_pid, 7);
        assert_eq!(plan.target.set, [("ROMACS_RUNTIME_ROOT".to_owned(), "/new".to_owned())]);
        assert_eq!(plan.target.unset, ["ROMACS_LISP_DIR"]);
        assert_eq!(plan.old.exe, Path::new("/old/romacs-vm-gui"));
        assert_eq!((plan.ready, plan.start), (Duration::from_secs(5), Duration::from_secs(180)));
        let mut bad = example();
        bad["old"]["pid"] = json!(null);
        assert!(super::plan(&bad).is_err());
    }

    #[test]
    fn a_session_is_up_when_it_is_the_build_with_a_window_and_its_init_and_no_failed_restore() {
        let exe = std::env::current_exe().unwrap();
        let side = Side { exe: exe.clone(), flags: vec![], set: vec![], unset: vec![] };
        let up = json!({"exe": exe, "window": true, "init": true, "restore": "done"});
        assert_eq!(missing(&up, &side), None);
        let other = Side { exe: PathBuf::from("/nonexistent/romacs-vm-gui"), ..side.clone() };
        assert!(missing(&up, &other).unwrap().starts_with("identity"));
        let mut no_window = up.clone();
        no_window["window"] = json!(false);
        assert!(missing(&no_window, &side).unwrap().starts_with("window"));
        let mut pending = up.clone();
        // A restore going on: up, it goes on behind the progress bar.
        pending["restore"] = json!("running");
        assert_eq!(missing(&pending, &side), None);
        let mut failed = up;
        failed["restore"] = json!("failed");
        failed["restoreError"] = json!("Not a usable session image");
        assert_eq!(missing(&failed, &side).unwrap(), "restore: failed: Not a usable session image");
    }

    #[test]
    fn what_up_waits_for_is_noted_each_time_it_changes() {
        let exe = std::env::current_exe().unwrap();
        let side = Side { exe: exe.clone(), flags: vec![], set: vec![], unset: vec![] };
        let answer = |health: Json| Ok((0, format!("{:?}", health.to_string())));
        let up = json!({"pid": 9, "exe": exe, "window": true, "init": true, "restore": "running"});
        let quick = Duration::from_millis(50);
        let mut no_init = up.clone();
        no_init["init"] = json!(false);
        let answers: Vec<(Answer, Duration)> = vec![
            (Err("no answer within 30s".into()), Duration::from_secs(30)),
            (Ok((1, "no server listens".into())), quick),
            (Ok((1, "no server listens".into())), quick),
            (answer(json!({"pid": 9, "exe": exe, "window": false})), quick),
            (answer(no_init.clone()), quick),
            (answer(no_init), Duration::from_millis(1500)),
            (answer(up.clone()), Duration::from_millis(1500)),
            (answer(up.clone()), Duration::from_millis(2500)),
            (answer(up.clone()), quick),
        ];
        let mut noted: Option<String> = None;
        let mut notes = vec![];
        for (answer, took) in answers {
            let (health, why) = assess(answer, took, &side);
            match why {
                Some(why) if new_reason(noted.as_deref(), &why) => { notes.push(why.clone()); noted = Some(why); }
                Some(_) => {}
                None => assert_eq!(health.unwrap()["pid"], json!(9), "an up answer is the session's"),
            }
        }
        let kinds: Vec<&str> = notes.iter().map(|n| n.split_once(':').unwrap().0).collect();
        assert_eq!(kinds, ["no answer", "client", "window", "init", "answer"]);
        assert_eq!(notes[4], "answer: slower than 1 s: 1.5 s");
        let slow = waiting(&notes[4], Duration::from_millis(1500), Some(up.clone()));
        assert_eq!((slow["health"]["restore"].as_str(), slow["took"].as_f64()), (Some("running"), Some(1.5)), "a slow answer says what it answered");
        assert!(waiting("no answer: no answer within 30s", Duration::from_secs(30), None).get("health").is_none());
    }

    /// A failed target's inspect reply, read: a fresh one names its stack;
    /// a busy one says its snapshot is older; none says why.
    #[test]
    fn an_inspection_says_what_the_target_ran() {
        let fresh = r#"{"v":1,"status":"ok","generation":7,"age_ms":3,"snapshot":{"frames":[{"fn":"romacs-agent--drain","args":"x"},{"fn":{"type":"function"}},{"fn":"timer-event-handler"}],"depth":3}}"#;
        let said = inspection(&format!("{fresh}\n"));
        assert_eq!(said["status"], "ok");
        assert_eq!((said["generation"].as_u64(), said["age_ms"].as_u64(), said["depth"].as_u64()), (Some(7), Some(3), Some(3)));
        assert_eq!(said["frames"], json!(["romacs-agent--drain", "<function>", "timer-event-handler"]));
        let busy = r#"{"v":1,"status":"busy","detail":"no safe point","generation":2,"age_ms":290000,"snapshot":{"frames":[{"fn":"string-match"}],"depth":1}}"#;
        let said = inspection(busy);
        assert_eq!((said["status"].as_str(), said["age_ms"].as_u64()), (Some("busy"), Some(290_000)), "a busy reply's snapshot is an older one");
        let deep = json!({"status": "ok", "snapshot": {"frames": vec![json!({"fn": "f"}); 40]}}).to_string();
        assert_eq!(inspection(&deep)["frames"].as_array().unwrap().len(), INSPECT_FRAMES);
        assert!(inspection("romacs-mcp: Connection refused").get("error").is_some());
    }

    /// A reply past a pipe's 64 KiB comes back whole and at once: the
    /// child's output is read while it runs, not once it ends.
    #[test]
    fn a_large_reply_is_read_while_the_client_writes_it() {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", r#"printf '{"v":1,"status":"ok","generation":1,"age_ms":0,"snapshot":{"depth":0,"frames":[],"pad":"'
                               head -c 72000 /dev/zero | tr '\0' a; printf '"}}\n'"#]);
        let begun = Instant::now();
        let (code, out) = run(command, Duration::from_secs(10)).unwrap();
        assert!(begun.elapsed() < Duration::from_secs(5), "took {:?}", begun.elapsed());
        assert_eq!(code, 0);
        assert!(out.len() > 72_000, "{} bytes", out.len());
        assert_eq!(inspection(&out)["status"], "ok");
    }

    /// A client that never answers is killed and reaped at its limit; one
    /// whose descendant holds its streams open is done when it ends, its
    /// output what it wrote by then.
    #[test]
    fn a_hung_client_is_killed_at_its_limit() {
        let mut hung = std::process::Command::new("sh");
        hung.args(["-c", "echo started; exec sleep 30"]);
        let begun = Instant::now();
        assert_eq!(run(hung, Duration::from_millis(300)), Err("no answer within 0s".into()));
        assert!(begun.elapsed() < Duration::from_secs(3), "took {:?}", begun.elapsed());
        let mut held = std::process::Command::new("sh");
        held.args(["-c", "sleep 3 & echo done"]);
        let begun = Instant::now();
        assert_eq!(run(held, Duration::from_secs(10)), Ok((0, "done\n".into())), "what it wrote, kept");
        assert!(begun.elapsed() < Duration::from_millis(200), "took {:?}", begun.elapsed());
    }

    /// Linux's socket WRITER holds more than a pipe's worth as it is.
    #[cfg(target_os = "linux")]
    fn roomy(_writer: &std::os::unix::net::UnixStream) {}

    /// Let the socket WRITER hold more than a pipe's worth, as Linux's
    /// does: macOS's own send buffer is smaller.
    #[cfg(target_os = "macos")]
    fn roomy(writer: &std::os::unix::net::UnixStream) { rustix::net::sockopt::set_socket_send_buffer_size(writer, 256 << 10).unwrap(); }

    /// One turn reads a pipe's worth at most, however much more is there:
    /// the other stream, the child's end and the deadline come round.
    #[test]
    fn a_turn_reads_a_pipes_worth_at_most() {
        use std::io::Write;
        let (mut writer, reader) = std::os::unix::net::UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap(); roomy(&writer);
        let mut written = 0;
        while let Ok(n) = writer.write(&[b'y'; 4096]) { written += n; }
        assert!(written > 64 << 10, "only {written} bytes fit");
        let mut stream = Stream::new(reader).unwrap();
        assert_eq!(stream.take(TURN), TURN, "one turn");
        assert_eq!(stream.kept.len(), TURN);
        stream.take(TURN);
        assert_eq!(stream.kept.len(), (128 << 10).min(written));
        assert!(stream.open);
    }

    /// Once the child ended, all its stream holds is read, past a turn,
    /// and nothing written after: a writer going on is not read to its end.
    #[test]
    fn an_ended_childs_stream_is_read_to_what_it_held() {
        use std::io::Write;
        let (mut writer, reader) = std::os::unix::net::UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap(); roomy(&writer);
        let mut written = 0;
        while let Ok(n) = writer.write(&[b'y'; 4096]) { written += n; }
        assert!(written > 2 * TURN, "only {written} bytes fit");
        let mut stream = Stream::new(reader).unwrap();
        stream.finish();
        assert_eq!(stream.kept.len(), written, "all it held, past a turn");
        writer.write_all(b"after").unwrap();
        stream.kept.clear();
        stream.finish();
        assert_eq!(stream.kept, b"after");
    }

    /// The bytes a descendant writes after the count was read stay unread,
    /// however soon after they come.
    #[test]
    fn an_ended_childs_stream_is_read_to_its_count_and_no_further() {
        use std::io::Write;
        let (mut writer, reader) = std::os::unix::net::UnixStream::pair().unwrap();
        writer.write_all(b"the reply").unwrap();
        writer.write_all(b"and more!").unwrap();
        let mut stream = Stream::new(reader).unwrap();
        stream.finish_to(9);
        assert_eq!(stream.kept, b"the reply");
        assert_eq!(stream.take(TURN), 9, "the later bytes left unread");
        assert_eq!(&stream.kept[9..], b"and more!");
    }

    /// A client's >3*TURN reply is read whole (enlarging the pipe where permitted and Linux's).
    #[test]
    fn a_reply_queued_in_an_enlarged_pipe_is_read_whole() {
        let mut command = std::process::Command::new("python3");
        command.args(["-I", "-c", concat!(
            "import errno, fcntl, sys\n",
            "try:\n    fcntl.fcntl(1, 1031, 262144)\n",
            "except OSError as e:\n    if e.errno != errno.EPERM and sys.platform == 'linux': raise\n",
            "sys.stdout.buffer.write(b'a' * 196608 + b'END'); sys.stdout.buffer.flush()",
        )]);
        let (code, out) = run(command, Duration::from_secs(10)).unwrap();
        assert_eq!((code, out.len(), out.ends_with("aEND")), (0, 196_611, true));
    }

    /// A client writing without end meets its deadline all the same; a
    /// descendant writing without end after the client ended is not read
    /// to its end.
    #[test]
    fn endless_output_keeps_no_deadline_or_end_waiting() {
        let mut endless = std::process::Command::new("sh");
        endless.args(["-c", "exec yes"]);
        let begun = Instant::now();
        assert_eq!(run(endless, Duration::from_millis(150)), Err("no answer within 0s".into()));
        assert!(begun.elapsed() < Duration::from_millis(500), "took {:?}", begun.elapsed());
        let mut writing = std::process::Command::new("sh");
        writing.args(["-c", "yes >&2 & echo done"]);
        let begun = Instant::now();
        let (code, out) = run(writing, Duration::from_secs(10)).unwrap();
        assert!(begun.elapsed() < Duration::from_millis(200), "took {:?}", begun.elapsed());
        assert_eq!(code, 0);
        assert!(out.starts_with("done\n"), "{:?}", &out[..out.len().min(20)]);
    }

    /// A reply is kept whole and private, over a link without following it.
    #[test]
    fn a_reply_is_kept_private_and_whole() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("romacs-restart-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (keep, target) = (dir.join("r1.inspect.json"), dir.join("elsewhere"));
        std::fs::write(&target, "untouched").unwrap();
        std::os::unix::fs::symlink(&target, &keep).unwrap();
        std::os::unix::fs::symlink(&target, keep.with_extension("json.tmp")).unwrap();
        keep_private(&keep, "{\"v\":1}\n").unwrap();
        assert_eq!(std::fs::read_to_string(&keep).unwrap(), "{\"v\":1}\n");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched", "no link followed");
        assert_eq!(std::fs::symlink_metadata(&keep).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!keep.with_extension("json.tmp").exists());
        assert!(keep_private(&dir.join("no/such/dir.json"), "x").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_server_is_found_by_its_name_and_image_alone() {
        assert_eq!(server_pid("no-such-server", "/no/such.image"), None);
    }

    #[test]
    fn a_printed_lisp_string_reads_back() {
        assert_eq!(lisp_string(r#""{\"pid\":1,\"a\\\\b\":true}""#).as_deref(), Some(r#"{"pid":1,"a\\b":true}"#));
        assert_eq!(lisp_string("nil"), None);
    }
}

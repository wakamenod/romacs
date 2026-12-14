//! Starting the browser helper (`romacs-browser`): for each CEF runtime the
//! session's `romacs-browser-cef-path` names, stage the helper beside it
//! (`romacs_browser_proto::stage`), start it, exchange hellos and wait for
//! its `Ready`. A start with a display starts it framed: a second socket's
//! end is its `--frames-fd`, it is told the display (`Request::Display`)
//! before it starts CEF, and once ready the other end goes to the display,
//! which reads its paints; without one it starts headless. A runtime whose helper exits before it is ready
//! is noted with the reason the helper gave, and the next is tried; when
//! none starts, the error names each directory with its reason and says
//! what to do. A profile another session holds is replaced once by a
//! temporary one, and the session is told so.

use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use romacs_browser_proto::{self as proto, Push, stage};
use romacs_keeper::spawn::{self, End, Spec, Status};
use romacs_record::{Decoder, Hello, Record, channel};

use crate::browser_log::{self, BrowserLog};

/// How long a helper has to say it is ready.
const READY_WITHIN: Duration = Duration::from_secs(20);
/// What the user does when no runtime starts.
#[cfg(not(target_os = "macos"))]
const ADVICE: &str = "Install your distribution's cef package (Arch: pacman -S cef), or add its directory to `romacs-browser-cef-path'.";
/// What the user does when no runtime starts.
#[cfg(target_os = "macos")]
const ADVICE: &str = "Unpack a CEF binary distribution for macOS, and add its directory to `romacs-browser-cef-path'.";
/// What a runtime directory holds.
#[cfg(not(target_os = "macos"))]
const RUNTIME: &str = "libcef.so beside icudtl.dat";
/// What a runtime directory holds.
#[cfg(target_os = "macos")]
const RUNTIME: &str = "Chromium Embedded Framework.framework";
/// How the helper's stderr line begins when the profile is locked.
const LOCKED: &str = "profile-locked: ";
/// The most of the helper's stderr kept.
const TAIL: usize = 4096;
/// Maximum bytes buffered for one incomplete stderr line before flushing.
const STDERR_LINE_CAP: usize = 8192;

/// A running helper, ready.
pub(crate) struct Helper {
    pub(crate) child: spawn::Child,
    pub(crate) stream: UnixStream,
    /// What the helper sent after its `Ready`, not yet applied.
    pub(crate) decoder: Decoder,
    pub(crate) cef_dir: PathBuf,
    pub(crate) cef_version: String,
    /// A note for `romacs-browser-status`: a temporary profile in place of
    /// a locked one.
    pub(crate) note: Option<String>,
    /// Why a window's helper runs headless, for `romacs-browser-status`.
    pub(crate) headless: Option<String>,
    /// The profile it runs on.
    pub(crate) profile: PathBuf,
    /// Signals once the helper's stderr reader thread has reached EOF.
    pub(crate) stderr_done: crossbeam_channel::Receiver<()>,
    /// Diagnostic log sink shared across launch, stderr and exit.
    pub(crate) log: BrowserLog,
}

/// Why one runtime's helper did not start.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The profile is another session's.
    Locked(String),
    Other(String),
}

/// The display a framed helper paints for: the renderer's DRM render node
/// and the (fourcc, modifier) pairs it imports, and what takes the frame
/// socket's display end once the helper is ready.
pub(crate) struct Framed<'a> {
    pub(crate) render_node: u64,
    pub(crate) formats: Vec<(u32, u64)>,
    pub(crate) attach: &'a dyn Fn(UnixStream) -> Result<(), String>,
}

/// What a start asks for: the runtimes' directories, the helper program,
/// the profile, the staging root, where a temporary profile goes, who is
/// told of each helper while it is not ready yet (Some), and once it no
/// longer waits on it (None), so that a shutdown can end it, whether
/// the session still wants the start, asked before each runtime, and the
/// display it paints for, None for a headless helper.
pub(crate) struct Start<'a> {
    pub(crate) cef_path: &'a [PathBuf],
    pub(crate) helper: &'a Path,
    pub(crate) profile: &'a Path,
    pub(crate) temporary_profile: bool,
    /// Chromium switches the helper starts with.
    pub(crate) switches: &'a [String],
    pub(crate) stage_root: &'a Path,
    pub(crate) temporary: &'a dyn Fn() -> std::io::Result<PathBuf>,
    pub(crate) waiting: &'a dyn Fn(Option<&spawn::Child>),
    pub(crate) wanted: &'a dyn Fn() -> bool,
    pub(crate) framed: Option<Framed<'a>>,
    pub(crate) log: &'a BrowserLog,
}

/// A ready helper, from the first runtime in START's path that gives one.
///
/// # Errors
/// None started: the plain message says where it looked, why each failed,
/// and what to do.
pub(crate) fn start(start: &Start<'_>) -> Result<Helper, String> {
    if !start.helper.is_file() {
        return Err(format!("The browser helper {} is not installed.", start.helper.display()));
    }
    let uid = rustix::process::getuid().as_raw();
    for root in endpoint_roots(&helper_env(romacs_vm::host::inherited_env()), uid) {
        proto::endpoint::remove_stale(&root, uid);
    }
    let runtimes = stage::find(start.cef_path);
    let mut tried = Vec::new();
    for runtime in &runtimes {
        if !(start.wanted)() { return Err("The session gave up the browser's start.".into()); }
        let dir = runtime.library_dir().to_path_buf();
        match try_runtime(start, runtime) {
            Ok(helper) => return Ok(helper),
            Err(why) => tried.push((dir, why)),
        }
    }
    Err(start_error(start.cef_path, &tried))
}

/// RUNTIME's helper, ready: with START's profile, or once with a temporary
/// one when that is locked.
fn try_runtime(start: &Start<'_>, runtime: &stage::Runtime) -> Result<Helper, String> {
    let staged = stage::stage(runtime, start.helper, start.stage_root).map_err(|e| format!("cannot stage the helper: {e}"))?;
    let program = stage::program(&staged);
    match attempt(start, &program, start.profile, start.temporary_profile, runtime.library_dir()) {
        Ok(helper) => Ok(helper),
        Err(Failure::Locked(why)) => {
            let profile = (start.temporary)().map_err(|e| format!("{why}; no temporary profile: {e}"))?;
            let mut helper = attempt(start, &program, &profile, true, runtime.library_dir()).map_err(|f| match f { Failure::Locked(w) | Failure::Other(w) => w })?;
            helper.note = Some(format!("The profile {} is in use by another session: this one uses a temporary profile.", start.profile.display()));
            Ok(helper)
        }
        Err(Failure::Other(why)) => Err(why),
    }
}

/// The message when no helper started: TRIED, each runtime's directory and
/// why, or that SEARCHED held none.
pub(crate) fn start_error(searched: &[PathBuf], tried: &[(PathBuf, String)]) -> String {
    let lines: Vec<String> = if tried.is_empty() {
        let dirs: Vec<String> = searched.iter().map(|dir| dir.display().to_string()).collect();
        let dirs = if dirs.is_empty() { "no directory (romacs-browser-cef-path is empty)".to_owned() } else { dirs.join(", ") };
        vec![format!("No CEF runtime ({RUNTIME}) in {dirs}.")]
    } else {
        tried.iter().map(|(dir, why)| format!("{}: {why}", dir.display())).collect()
    };
    format!("The browser could not start.\n{}\n{ADVICE}", lines.join("\n"))
}

/// What the helper's exit STATUS and STDERR say of why it did not start.
pub(crate) fn classify(status: Option<Status>, stderr: &str) -> Failure {
    let said = stderr.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("").trim();
    let reason = |what: &str| if said.is_empty() { what.to_owned() } else { format!("{what}: {said}") };
    match status {
        Some(Status::Exited(proto::exit::INIT)) if said.starts_with(LOCKED) => Failure::Locked(said.to_owned()),
        Some(Status::Exited(proto::exit::INIT)) => Failure::Other(reason("CEF did not initialise")),
        Some(Status::Exited(proto::exit::ABI)) => Failure::Other(reason("this libcef does not serve the API the helper was built for")),
        Some(Status::Exited(proto::exit::LOADER)) => Failure::Other(reason("libcef or a library it needs could not be loaded")),
        Some(Status::Exited(proto::exit::USAGE)) => Failure::Other(reason("the helper refused how it was started")),
        Some(Status::Exited(code)) => Failure::Other(reason(&format!("the helper exited with status {code}"))),
        Some(Status::Signaled(signal)) => Failure::Other(reason(&format!("the helper was killed by signal {signal}"))),
        _ => Failure::Other(reason("the helper did not become ready")),
    }
}

/// The helper PROGRAM started with PROFILE, framed when START has a
/// display, ready; a framed one's frame socket is the display's.
fn attempt(start: &Start<'_>, program: &Path, profile: &Path, is_temporary: bool, cef_dir: &Path) -> Result<Helper, Failure> {
    let framed = start.framed.as_ref();
    let mut child = spawn_helper(program, profile, framed.is_some(), start.switches).map_err(|e| {
        start.log.write("start", &format!("spawn-failed helper={} cef={} error={e}", start.helper.display(), cef_dir.display()));
        Failure::Other(format!("cannot start {}: {e}", program.display()))
    })?;
    (start.waiting)(Some(&child));
    // Kept ends in the spec's order: stderr, control, frames.
    let frame_end = framed.map(|_| UnixStream::from(child.fds.remove(2)));
    let stream = UnixStream::from(child.fds.remove(1));
    let (stderr_kept, stderr_done) = drain(std::fs::File::from(child.fds.remove(0)), child.pid, start.log.clone());
    let mode = if framed.is_some() { "framed" } else { "headless" };
    let temp_tag = if is_temporary { " (temporary)" } else { "" };
    start.log.write(
        "start",
        &format!("launch pid={} mode={mode} helper={} cef={} profile={}{temp_tag}",
                 child.pid, start.helper.display(), cef_dir.display(), profile.display()),
    );
    let display = framed.map(|framed| proto::Request::Display { render_node: framed.render_node, formats: framed.formats.clone() });
    let ready = handshake(&stream, display.as_ref()).and_then(|ready| match (framed, frame_end) {
        (Some(framed), Some(end)) => (framed.attach)(end).map(|()| ready),
        _ => Ok(ready),
    });
    match ready {
        // Keep `waiting` populated across the handoff until `connect` moves
        // the child into `Link::Running` (or `ending`) under `lock(owned)`.
        Ok((decoder, cef_version)) => Ok(Helper {
            child, stream, decoder, cef_dir: cef_dir.to_path_buf(), cef_version, note: None,
            headless: None, profile: profile.to_path_buf(), stderr_done, log: start.log.clone(),
        }),
        Err(why) => {
            // Its own exit says why; one it would not make, the wait's error.
            let on_its_own = exited_within(&child, Duration::from_secs(2));
            let status = end(&child, Duration::ZERO).filter(|_| on_its_own);
            (start.waiting)(None);
            // Its last words are in the pipe once it has exited.
            let _ = stderr_done.recv_timeout(Duration::from_millis(500));
            start.log.write("start", &format!("start-failed pid={} {} error={why}", child.pid, browser_log::format_status(status)));
            Err(match classify(status, &tail(&stderr_kept)) {
                Failure::Other(text) if status.is_none() => Failure::Other(format!("{text} ({why})")),
                failure => failure,
            })
        }
    }
}

/// PROGRAM spawned on PROFILE with its control socket at 3, and framed
/// with its frame socket at 4, else headless; given SWITCHES.
fn spawn_helper(program: &Path, profile: &Path, framed: bool, switches: &[String]) -> std::io::Result<spawn::Child> {
    use std::os::unix::ffi::OsStringExt;
    let env = helper_env(romacs_vm::host::inherited_env()).into_iter().map(|(name, value)| [name.into_vec(), b"=".to_vec(), value.into_vec()].concat()).collect();
    let cwd = program.parent().unwrap_or(Path::new("/")).as_os_str().as_bytes().to_vec();
    let (argv, fds) = helper_argv(program, profile, framed, switches);
    let spec = Spec { argv, env, cwd, umask: 0o022, setsid: true, fds, ..Spec::default() };
    // A child another thread forked while the staged copy was open for
    // writing holds it until it execs: the first exec of a fresh stage can
    // find the file busy for a moment.
    let mut tries = 0;
    loop {
        match spawn::spawn(&spec) {
            Err(error) if error.raw_os_error() == Some(libc::ETXTBSY) && tries < 5 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            spawned => return spawned,
        }
    }
}

/// The most bytes of a `TMPDIR` the helper can use: Chromium binds its
/// singleton socket at `TMPDIR/org.chromium.Chromium.XXXXXX/SingletonSocket`
/// (45 bytes more), which a socket address holds only below 108.
const TMPDIR_MAX: usize = 62;

/// The session's environment ENV as the helper gets it: a `TMPDIR` too
/// long for Chromium's singleton socket, which would end it at start, is
/// `/tmp`.
pub(crate) fn helper_env(env: Vec<(std::ffi::OsString, std::ffi::OsString)>) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    env.into_iter().map(|(name, value)| {
        if name == "TMPDIR" && value.len() > TMPDIR_MAX { (name, "/tmp".into()) } else { (name, value) }
    }).collect()
}

/// The dedicated endpoint roots a helper given ENV for UID could use: under
/// its runtime directory and under its temporary directory.
fn endpoint_roots(env: &[(std::ffi::OsString, std::ffi::OsString)], uid: u32) -> Vec<PathBuf> {
    let get = |key: &str| env.iter().find(|(name, _)| name == key).map(|(_, value)| PathBuf::from(value));
    let runtime = get("XDG_RUNTIME_DIR");
    let tmp = get("TMPDIR").unwrap_or_else(|| PathBuf::from("/tmp"));
    proto::endpoint::roots(runtime.as_deref(), &tmp, uid)
}

/// The helper's arguments and descriptors: its control socket at 3, and
/// framed its frame socket at 4, else `--headless`; SWITCHES, Chromium's,
/// last.
pub(crate) fn helper_argv(program: &Path, profile: &Path, framed: bool, switches: &[String]) -> (Vec<Vec<u8>>, Vec<(u32, End)>) {
    let mut argv: Vec<Vec<u8>> = [program.as_os_str().as_bytes(), b"--control-fd", b"3", b"--profile", profile.as_os_str().as_bytes()].iter().map(|a| a.to_vec()).collect();
    let mut fds = vec![(0, End::Null), (1, End::Null), (2, End::Writes), (3, End::Socket)];
    if framed {
        argv.extend([b"--frames-fd".to_vec(), b"4".to_vec()]);
        fds.push((4, End::Socket));
    } else {
        argv.push(b"--headless".to_vec());
    }
    argv.extend(switches.iter().map(|switch| switch.as_bytes().to_vec()));
    (argv, fds)
}

/// Append CHUNK to PENDING, logging every complete non-empty line to LOG.
fn log_stderr_chunk(pending: &mut Vec<u8>, chunk: &[u8], component: &str, log: &BrowserLog) {
    for &byte in chunk {
        if byte == b'\n' {
            flush_stderr_line(pending, component, log);
        } else {
            pending.push(byte);
            if pending.len() >= STDERR_LINE_CAP {
                flush_stderr_line(pending, component, log);
            }
        }
    }
}

fn flush_stderr_line(pending: &mut Vec<u8>, component: &str, log: &BrowserLog) {
    let text = String::from_utf8_lossy(pending);
    let trimmed = text.trim();
    if !trimmed.is_empty() {
        log.write(component, trimmed);
    }
    pending.clear();
}

/// Read the helper's stderr into a bounded tail and append each non-empty line
/// to LOG until the pipe closes, which the channel then says.
fn drain(mut pipe: std::fs::File, pid: i32, log: BrowserLog) -> (Arc<Mutex<Vec<u8>>>, crossbeam_channel::Receiver<()>) {
    let (kept, (done, closed)) = (Arc::new(Mutex::new(Vec::new())), crossbeam_channel::bounded(1));
    let writer = kept.clone();
    let component = format!("helper:{pid}");
    let _ = std::thread::Builder::new().name("browser-stderr".into()).spawn(move || {
        let mut buffer = [0_u8; 4096];
        let mut pending = Vec::new();
        while let Ok(n @ 1..) = pipe.read(&mut buffer) {
            {
                let mut kept = writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                kept.extend_from_slice(&buffer[..n]);
                let excess = kept.len().saturating_sub(TAIL);
                kept.drain(..excess);
            }
            log_stderr_chunk(&mut pending, &buffer[..n], &component, &log);
        }
        flush_stderr_line(&mut pending, &component, &log);
        let _ = done.send(());
    });
    (kept, closed)
}

fn tail(kept: &Mutex<Vec<u8>>) -> String {
    String::from_utf8_lossy(&kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner)).into_owned()
}

/// Hellos exchanged on STREAM, then DISPLAY sent, for a framed helper,
/// which reads it before it starts CEF, then the helper's `Ready`: what it
/// sent after, and its CEF version.
fn handshake(stream: &UnixStream, display: Option<&proto::Request>) -> Result<(Decoder, String), String> {
    let mut wire = Vec::new();
    Hello { epoch: 0, pid: std::process::id(), classes: vec![proto::class()] }.record().encode_into(&mut wire);
    (&*stream).write_all(&wire).map_err(|e| format!("cannot greet the helper: {e}"))?;
    let until = Instant::now() + READY_WITHIN;
    let mut decoder = Decoder::default();
    let hello = next_record(stream, &mut decoder, until)?;
    let theirs = Hello::read(&hello).map_err(|e| format!("the helper's hello: {e}"))?;
    romacs_record::hello::agree(&proto::class(), &theirs.classes).version().map_err(|why| format!("the helper speaks another version: {why}"))?;
    if let Some(display) = display {
        let wire = crate::browser_link::wire(display)?;
        (&*stream).write_all(&wire).map_err(|e| format!("cannot tell the helper its display: {e}"))?;
    }
    loop {
        let record = next_record(stream, &mut decoder, until)?;
        if let Ok(Some(Push::Ready { cef, chromium, .. })) = Push::decode(record.kind, &record.payload) {
            stream.set_read_timeout(None).map_err(|e| e.to_string())?;
            return Ok((decoder, format!("{cef} (Chromium {chromium})")));
        }
    }
}

/// STREAM's next record, read by UNTIL.
fn next_record(stream: &UnixStream, decoder: &mut Decoder, until: Instant) -> Result<Record, String> {
    let mut buffer = [0_u8; 4096];
    loop {
        if let Some(record) = decoder.pop().map_err(|e| e.to_string())? { return Ok(record); }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() { return Err("no answer within 20 s".into()); }
        stream.set_read_timeout(Some(left)).map_err(|e| e.to_string())?;
        match channel::receive(stream, &mut buffer, &mut Vec::new()) {
            Ok(count @ 1..) => decoder.push(&buffer[..count]),
            Ok(_) => return Err("it closed the socket".into()),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Wait up to GRACE for CHILD to exit, then kill its process group (its
/// CEF subprocesses with it) and reap it: its status, None if it would not
/// end. The leader is reaped last, so its group id names only its group.
pub(crate) fn end(child: &spawn::Child, grace: Duration) -> Option<Status> {
    exited_within(child, grace);
    let _ = spawn::signal(&child.pidfd, Some(child.pid), libc::SIGKILL);
    let _ = spawn::signal(&child.pidfd, None, libc::SIGKILL);
    exited_within(child, Duration::from_secs(1));
    spawn::wait(&child.pidfd)
}

/// Whether CHILD has exited within LIMIT, reaping nothing.
fn exited_within(child: &spawn::Child, limit: Duration) -> bool { exits_within(&child.pidfd, limit) }

/// Whether the process PIDFD names has exited within LIMIT, reaping nothing.
pub(crate) fn exits_within(pidfd: &spawn::Pidfd, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    let mut fds = [rustix::event::PollFd::new(pidfd, rustix::event::PollFlags::IN)];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let timeout = rustix::event::Timespec::try_from(left).ok();
        match rustix::event::poll(&mut fds, timeout.as_ref()) {
            Ok(n) => return n > 0,
            Err(rustix::io::Errno::INTR) if Instant::now() < deadline => {}
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A TMPDIR too long for Chromium's singleton socket is /tmp for the
    /// helper; a short one, and the rest of the environment, stay.
    #[test]
    fn the_helper_gets_a_tmpdir_its_socket_fits_in() {
        let long = format!("/{}", "d".repeat(TMPDIR_MAX));
        let env = |tmp: &str| vec![("HOME".into(), "/h".into()), ("TMPDIR".into(), tmp.into())];
        assert_eq!(helper_env(env(&long)), env("/tmp"));
        assert_eq!(helper_env(env("/run/user/1000/t")), env("/run/user/1000/t"));
        assert_eq!(helper_env(env(&long[..TMPDIR_MAX])), env(&long[..TMPDIR_MAX]));
    }

    /// A dead helper's unlocked endpoint directory goes; a live locked one, a
    /// foreign directory without a lock, and matching names outside the
    /// dedicated root all stay.
    #[test]
    fn a_dead_helpers_endpoint_directory_goes() {
        let uid = rustix::process::getuid().as_raw();
        let base = std::env::temp_dir().join(format!("romacs-endpoints-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join(format!("romacs-browser-ep-{uid}"));
        let foreign_outside = base.join("romacs-browser-999999");
        let foreign_inside = root.join("romacs-browser-999999");
        std::fs::create_dir_all(&foreign_outside).expect("outside");
        std::fs::create_dir_all(&foreign_inside).expect("inside");
        let (live, _live_lock) = proto::endpoint::create(&root, uid, std::process::id()).expect("live");
        let (stale, stale_lock) = proto::endpoint::create(&root, uid, std::process::id()).expect("stale");
        drop(stale_lock);
        proto::endpoint::remove_stale(&root, uid);
        assert!(foreign_outside.exists(), "outside dir untouched");
        assert!(foreign_inside.exists(), "foreign dir without lock untouched");
        assert!(live.exists(), "live locked endpoint untouched");
        assert!(!stale.exists(), "stale unlocked endpoint removed");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn the_start_error_names_each_directory_and_what_to_do() {
        let searched = [PathBuf::from("/usr/lib/cef"), PathBuf::from("/opt/cef")];
        let none = start_error(&searched, &[]);
        assert_eq!(none, format!("The browser could not start.\nNo CEF runtime ({RUNTIME}) in /usr/lib/cef, /opt/cef.\n{ADVICE}"));
        #[cfg(not(target_os = "macos"))]
        assert_eq!(none, "The browser could not start.\nNo CEF runtime (libcef.so beside icudtl.dat) in /usr/lib/cef, /opt/cef.\n\
                          Install your distribution's cef package (Arch: pacman -S cef), or add its directory to `romacs-browser-cef-path'.");
        let tried = [(PathBuf::from("/usr/lib/cef"), "this libcef does not serve the API the helper was built for: hash abc".to_owned()),
                     (PathBuf::from("/opt/cef/Release"), "libcef or a library it needs could not be loaded".to_owned())];
        let message = start_error(&searched, &tried);
        assert!(message.contains("\n/usr/lib/cef: this libcef does not serve the API the helper was built for: hash abc\n/opt/cef/Release: libcef"), "{message}");
        assert!(message.ends_with(ADVICE));
    }

    #[test]
    fn exits_before_ready_say_why() {
        assert_eq!(classify(Some(Status::Exited(proto::exit::INIT)), "noise\nprofile-locked: /p\n"), Failure::Locked("profile-locked: /p".into()));
        assert_eq!(classify(Some(Status::Exited(proto::exit::INIT)), "init-failed: 3"), Failure::Other("CEF did not initialise: init-failed: 3".into()));
        assert_eq!(classify(Some(Status::Exited(127)), "error while loading shared libraries: libcef.so"),
                   Failure::Other("libcef or a library it needs could not be loaded: error while loading shared libraries: libcef.so".into()));
        assert_eq!(classify(Some(Status::Exited(proto::exit::ABI)), ""), Failure::Other("this libcef does not serve the API the helper was built for".into()));
    }
}

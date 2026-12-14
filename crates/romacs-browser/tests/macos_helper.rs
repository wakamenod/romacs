//! macOS: the helper binary, run as a session runs it: staged as a bundle
//! beside a CEF framework (`romacs_browser_proto::stage`), with a control
//! socket.
//!
//! The loader's refusal runs everywhere: a helper alone has no framework
//! beside it. What needs a real CEF runs when `ROMACS_TEST_CEF` names a
//! directory holding one (a distribution, or its `Release/`) and says
//! `skipped:` otherwise.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use romacs_browser_proto::stage::{self, Runtime};
use romacs_browser_proto::{PageEvent, Push, Request, Viewport, exit};
use romacs_record::{Decoder, Hello};

/// Bound on any one wait: CEF starts in about a second, and much later on a
/// loaded host.
const BOUND: Duration = Duration::from_mins(1);

fn helper() -> &'static Path { Path::new(env!("CARGO_BIN_EXE_romacs-browser")) }

fn scratch(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("romacs-browser-macos").join(test);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch directory");
    dir
}

fn cef() -> Option<Runtime> {
    let runtime = std::env::var_os("ROMACS_TEST_CEF").and_then(|dir| Runtime::at(Path::new(&dir)));
    if runtime.is_none() {
        let _ = writeln!(std::io::stderr(), "skipped: ROMACS_TEST_CEF names no CEF framework");
    }
    runtime
}

/// One spawn at a time: the helper's end of a socket pair is inheritable
/// only while it is being spawned.
static SPAWN: Mutex<()> = Mutex::new(());

/// PROGRAM run headless on PROFILE with a control socket, in a process
/// group of its own.
fn spawn(program: &Path, profile: &Path) -> (Child, Session) {
    let guard = SPAWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (ours, theirs) = UnixStream::pair().expect("socket pair");
    rustix::io::fcntl_setfd(theirs.as_fd(), rustix::io::FdFlags::empty()).expect("inheritable");
    let fd = std::os::fd::AsRawFd::as_raw_fd(&theirs).to_string();
    let child = Command::new(program)
        .args(["--control-fd", &fd, "--profile"])
        .arg(profile)
        .arg("--headless")
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the helper");
    drop((theirs, guard));
    (child, Session::new(ours))
}

/// The test's side of the control socket.
struct Session {
    stream: UnixStream,
    decoder: Decoder,
    seq: u64,
}

impl Session {
    fn new(mut stream: UnixStream) -> Self {
        let mut bytes = Vec::new();
        Hello { epoch: 0, pid: std::process::id(), classes: vec![romacs_browser_proto::class()] }.record().encode_into(&mut bytes);
        stream.write_all(&bytes).expect("send the hello");
        Self { stream, decoder: Decoder::default(), seq: 0 }
    }

    fn send(&mut self, request: &Request) {
        let (kind, payload) = request.encode();
        self.seq += 1;
        let mut bytes = Vec::new();
        romacs_record::record::encode(self.seq, romacs_browser_proto::CLASS, kind, &payload, &mut bytes);
        self.stream.write_all(&bytes).expect("send a request");
    }

    /// Pushes until one that FOUND accepts, which is returned.
    fn until(&mut self, what: &str, mut found: impl FnMut(&Push) -> bool) -> Push {
        let deadline = Instant::now() + BOUND;
        let mut buffer = [0u8; 16 << 10];
        loop {
            while let Some(record) = self.decoder.pop().expect("well-formed records") {
                if record.class != romacs_browser_proto::CLASS {
                    continue;
                }
                let push = Push::decode(record.kind, &record.payload).expect("a push").expect("a known push");
                if found(&push) {
                    return push;
                }
            }
            let left = deadline.checked_duration_since(Instant::now()).unwrap_or_else(|| panic!("no {what} within the bound"));
            self.stream.set_read_timeout(Some(left)).expect("timeout");
            match self.stream.read(&mut buffer) {
                Ok(0) => panic!("the helper closed the socket waiting for {what}"),
                Ok(count) => self.decoder.push(&buffer[..count]),
                Err(error) => panic!("reading the control socket: {error}"),
            }
        }
    }
}

/// CHILD's status, within the bound, and its stderr.
fn wait(child: &mut Child) -> (Option<i32>, String) {
    let deadline = Instant::now() + BOUND;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        assert!(Instant::now() < deadline, "the helper did not end within {BOUND:?}");
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stderr = String::new();
    child.stderr.take().map(|mut pipe| pipe.read_to_string(&mut stderr));
    (status.code(), stderr)
}

/// The processes of process group GROUP still alive, as `pgrep` sees them.
fn group(group: u32) -> Vec<String> {
    let output = Command::new("/usr/bin/pgrep").args(["-g", &group.to_string()]).output().expect("pgrep");
    String::from_utf8_lossy(&output.stdout).lines().map(str::to_owned).collect()
}

#[test]
fn no_framework_stops_the_loader() {
    let dir = scratch("loader");
    let alone = dir.join(stage::HELPER);
    std::fs::copy(helper(), &alone).expect("the helper alone");
    let (mut child, _session) = spawn(&alone, &dir.join("profile"));
    let (code, stderr) = wait(&mut child);
    assert_eq!(code, Some(exit::LOADER), "{stderr}");
    assert!(stderr.contains("Chromium Embedded Framework"), "{stderr}");
}

#[test]
fn a_staged_bundle_opens_a_page_and_ends_whole() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("page");
    let staged = {
        let _guard = SPAWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        stage::stage(&runtime, helper(), &dir.join("staged")).expect("staged")
    };
    let (mut child, mut session) = spawn(&stage::program(&staged), &dir.join("profile"));
    let ready = session.until("Ready", |push| matches!(push, Push::Ready { .. }));
    assert!(matches!(&ready, Push::Ready { api: 15100, .. }), "{ready:?}");
    let page = dir.join("page.html");
    std::fs::write(&page, "<!doctype html><title>Fixture</title><p>Fixture").expect("fixture");
    let viewport = Viewport { width: 800, height: 600, scale: 1.0 };
    session.send(&Request::Open { page: 1, url: format!("file://{}", page.display()), viewport, hidden: false, load: 1 });
    session.until("the load", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished, load: 1, .. }));
    session.send(&Request::Call { page: 1, request: 7, method: "Runtime.evaluate".into(), params: r#"{"expression":"document.title","returnByValue":true}"#.into() });
    let Push::Reply { ok, result, .. } = session.until("the reply", |push| matches!(push, Push::Reply { request: 7, .. })) else { unreachable!() };
    assert!(ok && result.contains("Fixture"), "{result}");
    session.send(&Request::Shutdown);
    let pid = child.id();
    let (code, stderr) = wait(&mut child);
    assert_eq!(code, Some(0), "{stderr}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !group(pid).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(group(pid), Vec::<String>::new(), "processes left in the helper's group");
}

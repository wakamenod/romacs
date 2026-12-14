//! The helper binary, run as a session runs it: staged beside a CEF
//! runtime, with a control socket.
//!
//! What needs a real CEF runs when `/usr/lib/cef/libcef.so` exists and says
//! `skipped:` otherwise; a framed helper needs a GPU Vulkan samples
//! DMA-BUFs on as well, and its X11 run the private Xvfb of
//! `romacs_infra::display` (its tools from `ROMACS_DISPLAY_TOOLS` or `PATH`).
//! The ABI and loader refusals need no CEF: their libcef is the build's
//! stub, or none. The file is Linux's alone: its runtime is Linux's layout
//! and its framed helper Linux's (macOS's: `crates/romacs-browser/tests/macos_helper.rs`).
#![cfg(target_os = "linux")]

#[path = "support/formats.rs"]
mod formats;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use romacs_browser_proto::stage::{self, Runtime};
use romacs_browser_proto::{Ask, Dialog, DownloadStatus, FRAME_CLASS, FileMode, Go, POPUP_BASE, PageEvent, PageState, PopupDisposition, Push, Request, Viewport, exit, frame};
use romacs_infra::display::DisplaySession;
use romacs_record::{Decoder, Hello};

const CEF: &str = "/usr/lib/cef";
/// Bound on any one wait: CEF starts in about a second, and much later on a
/// loaded host.
const BOUND: Duration = Duration::from_mins(1);

fn helper() -> &'static Path { Path::new(env!("CARGO_BIN_EXE_romacs-browser")) }

/// A fresh directory for TEST under the target's scratch space, emptied of
/// the last run's.
fn scratch(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("romacs-browser").join(test);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch directory");
    dir
}

fn cef() -> Option<Runtime> {
    let runtime = Runtime::at(Path::new(CEF));
    if runtime.is_none() {
        // Straight to stderr, which the test harness does not capture: a
        // skip must never read as a pass of the body.
        let _ = writeln!(std::io::stderr(), "skipped: no CEF at {CEF}");
    }
    runtime
}

/// Children spawned, and helpers staged, one at a time. The session's end
/// of a socket pair is inheritable only while its helper is being spawned,
/// so no other child keeps it open; and a helper being copied into its
/// staged directory is open for writing, so a child forked meanwhile holds
/// it open and its exec fails with ETXTBSY.
static SPAWN: Mutex<()> = Mutex::new(());

fn staged(runtime: &Runtime, root: &Path) -> PathBuf {
    let _guard = SPAWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    stage::stage(runtime, helper(), root).expect("staged")
}

/// How a test starts the helper: headless by default.
#[derive(Default)]
struct Launch<'a> {
    /// Framed, with a frame socket the test plays the display on.
    frames: bool,
    /// An X server to leave it beside, as an X11 session would.
    x: Option<&'a DisplaySession>,
}

/// The helper staged in DIR, run on PROFILE with a control socket, headless,
/// in a process group of its own, away from any display.
fn spawn(dir: &Path, profile: &Path) -> (Child, Session) {
    let (child, session, _) = spawn_with(dir, profile, &Launch::default());
    (child, session)
}

/// The session's end of a new socket pair, and the helper's, inheritable
/// as a number. Call it holding [`SPAWN`].
fn inheritable_pair() -> (UnixStream, UnixStream, String) {
    let (ours, theirs) = UnixStream::pair().expect("socket pair");
    rustix::io::fcntl_setfd(theirs.as_fd(), rustix::io::FdFlags::empty()).expect("inheritable");
    let fd = std::os::fd::AsRawFd::as_raw_fd(&theirs).to_string();
    (ours, theirs, fd)
}

/// As [`spawn`], as LAUNCH says; and the test's end of the frame socket.
fn spawn_with(dir: &Path, profile: &Path, launch: &Launch<'_>) -> (Child, Session, Option<UnixStream>) {
    let guard = SPAWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (ours, theirs, fd) = inheritable_pair();
    let mut command = Command::new(dir.join(stage::HELPER));
    command.args(["--control-fd", &fd, "--profile"]).arg(profile);
    for name in ["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "XDG_SESSION_TYPE"] {
        command.env_remove(name);
    }
    if let Some(x) = launch.x {
        for (name, value) in x.env() {
            if value.is_empty() {
                command.env_remove(name);
            } else {
                command.env(name, value);
            }
        }
        command.env("XDG_SESSION_TYPE", "x11");
    }
    let frames = launch.frames.then(inheritable_pair);
    match &frames {
        Some((_, _, frames_fd)) => command.args(["--frames-fd", frames_fd]),
        None => command.arg("--headless"),
    };
    let child = command.process_group(0).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().expect("spawn the helper");
    // The helper's ends close here, before another child can inherit them.
    let display = frames.map(|(display, _, _)| display);
    drop((theirs, guard));
    (child, Session::new(ours), display)
}

/// The test's side of the control socket.
struct Session {
    stream: UnixStream,
    decoder: Decoder,
    seq: u64,
}

impl Session {
    fn new(stream: UnixStream) -> Self {
        let mut bytes = Vec::new();
        Hello { epoch: 0, pid: std::process::id(), classes: vec![romacs_browser_proto::class()] }.record().encode_into(&mut bytes);
        let mut session = Self { stream, decoder: Decoder::default(), seq: 0 };
        session.stream.write_all(&bytes).expect("send the hello");
        session
    }

    fn send(&mut self, request: &Request) {
        let (kind, payload) = request.encode();
        self.seq += 1;
        let mut bytes = Vec::new();
        romacs_record::record::encode(self.seq, romacs_browser_proto::CLASS, kind, &payload, &mut bytes);
        self.stream.write_all(&bytes).expect("send a request");
    }

    /// The next record, the helper's hello included; `None` at EOF.
    fn record(&mut self, deadline: Instant) -> Option<romacs_record::Record> {
        let mut buffer = [0u8; 16 << 10];
        loop {
            if let Some(record) = self.decoder.pop().expect("well-formed records") {
                return Some(record);
            }
            let left = deadline.checked_duration_since(Instant::now()).expect("the helper answered within the bound");
            self.stream.set_read_timeout(Some(left)).expect("timeout");
            match self.stream.read(&mut buffer) {
                Ok(0) => return None,
                Ok(count) => self.decoder.push(&buffer[..count]),
                Err(error) => panic!("reading the control socket: {error}"),
            }
        }
    }

    /// The value of EXPRESSION, evaluated in page 1 as call REQUEST; `None`
    /// if it failed (a page between documents, say) or the helper is gone.
    fn evaluate(&mut self, request: u64, expression: &str) -> Option<serde_json::Value> {
        let params = serde_json::json!({ "expression": expression, "returnByValue": true, "userGesture": true }).to_string();
        self.send(&Request::Call { page: 1, request, method: "Runtime.evaluate".into(), params });
        let deadline = Instant::now() + BOUND;
        loop {
            let record = self.record(deadline)?;
            let Ok(Some(Push::Reply { request: answered, ok, result })) = Push::decode(record.kind, &record.payload) else { continue };
            if answered == request {
                if !ok {
                    return None;
                }
                return serde_json::from_str::<serde_json::Value>(&result).ok().map(|value| value["result"]["value"].clone());
            }
        }
    }

    /// Pushes until one that FOUND accepts, which is returned.
    fn until(&mut self, what: &str, mut found: impl FnMut(&Push) -> bool) -> Push {
        let deadline = Instant::now() + BOUND;
        loop {
            let record = self.record(deadline).unwrap_or_else(|| panic!("the helper closed the socket waiting for {what}"));
            if record.class != romacs_browser_proto::CLASS {
                assert!(Hello::read(&record).is_ok(), "a record of another class: {record:?}");
                continue;
            }
            let push = Push::decode(record.kind, &record.payload).expect("a push").expect("a known push");
            println!("push {push:?}");
            if found(&push) {
                return push;
            }
        }
    }
}

/// CHILD's status, within the bound; its stderr when it ends.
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

/// The processes of process group GROUP still alive.
fn group(group: u32) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|stat| {
                // pid (comm) state ppid pgrp ...: comm may hold spaces.
                let rest = &stat[stat.rfind(')')? + 2..];
                rest.split(' ').nth(2)?.parse::<u32>().ok()
            }) == Some(group)
        })
        .collect()
}

/// The sandboxed processes of process group GROUP, whose browser process is
/// BROWSER: each forked inside the sandbox's user namespace (not the
/// browser's) into a pid namespace of its own, as the sandboxed zygote forks
/// each renderer; the zygote itself, which made the namespace, is not one. Sandboxed means seccomp's filter mode, no new
/// privileges, and a network namespace of its own.
fn sandbox_report(group_id: u32, browser: u32) -> Vec<(u32, bool, String)> {
    let ns = |pid: u32, name: &str| std::fs::read_link(format!("/proc/{pid}/ns/{name}")).map(|link| link.display().to_string()).unwrap_or_default();
    let field = |status: &str, name: &str| status.lines().find_map(|line| line.strip_prefix(name)).map_or("?", str::trim).to_owned();
    group(group_id)
        .into_iter()
        .filter_map(|pid| {
            let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
            let parent = field(&status, "PPid:").parse::<u32>().ok()?;
            let renderer = ns(pid, "user") != ns(browser, "user") && ns(pid, "user") == ns(parent, "user") && ns(pid, "pid") != ns(parent, "pid");
            renderer.then(|| {
                let (seccomp, no_new_privs) = (field(&status, "Seccomp:"), field(&status, "NoNewPrivs:"));
                let own_net = ns(pid, "net") != ns(browser, "net");
                let sandboxed = seccomp == "2" && no_new_privs == "1" && own_net;
                (pid, sandboxed, format!("Seccomp {seccomp}, NoNewPrivs {no_new_privs}, own user and pid namespaces, own net namespace: {own_net}"))
            })
        })
        .collect()
}

fn fixture(dir: &Path, name: &str, title: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, format!("<!doctype html><title>{title}</title><p>{title}</p>")).expect("fixture");
    format!("file://{}", path.display())
}

fn viewport() -> Viewport { Viewport { width: 800, height: 600, scale: 1.0 } }

#[test]
fn a_stub_libcef_is_refused_by_its_abi() {
    let dir = scratch("abi");
    let runtime = dir.join("runtime");
    std::fs::create_dir_all(&runtime).expect("runtime");
    std::fs::copy(env!("ROMACS_BROWSER_STUB_LIBCEF"), runtime.join("libcef.so")).expect("the stub");
    std::fs::write(runtime.join("icudtl.dat"), b"").expect("icu data");
    let staged = staged(&Runtime::at(&runtime).expect("a runtime"), &dir.join("staged"));
    let mut child = spawn(&staged, &dir.join("profile")).0;
    let (code, stderr) = wait(&mut child);
    println!("exit {code:?}: {stderr}");
    assert_eq!(code, Some(exit::ABI), "{stderr}");
    assert!(stderr.contains("does not serve CEF API 15100"), "{stderr}");
}

#[test]
fn no_libcef_stops_the_loader() {
    let dir = scratch("loader");
    {
        let _guard = SPAWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        std::fs::copy(helper(), dir.join(stage::HELPER)).expect("the helper alone");
    }
    let mut child = spawn(&dir, &dir.join("profile")).0;
    let (code, stderr) = wait(&mut child);
    println!("exit {code:?}: {stderr}");
    assert_eq!(code, Some(exit::LOADER), "{stderr}");
    assert!(stderr.contains("libcef.so"), "{stderr}");
}

#[test]
fn a_page_opens_answers_navigates_and_closes() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("page");
    let staged = staged(&runtime, &dir.join("staged"));
    let (mut child, mut session) = spawn(&staged, &dir.join("profile"));
    let ready = session.until("Ready", |push| matches!(push, Push::Ready { .. }));
    assert!(matches!(&ready, Push::Ready { api: 15100, .. }), "{ready:?}");

    let first = fixture(&dir, "first.html", "First fixture");
    session.send(&Request::Open { page: 1, url: first, viewport: viewport(), hidden: false, load: 1 });
    session.until("the first title", |push| matches!(push, Push::State { page: 1, state: PageState { title, .. } } if title == "First fixture"));
    session.until("the first load", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished, load: 1, .. }));

    session.send(&Request::Call { page: 1, request: 41, method: "Runtime.evaluate".into(), params: r#"{"expression":"1+1","returnByValue":true}"#.into() });
    let Push::Reply { ok, result, .. } = session.until("the reply", |push| matches!(push, Push::Reply { request: 41, .. })) else { unreachable!() };
    let value: serde_json::Value = serde_json::from_str(&result).expect("a JSON result");
    assert!(ok, "{result}");
    assert_eq!(value["result"]["value"], 2, "{result}");

    // A renderer being forked is in its namespaces a moment before its
    // seccomp filter: look again, within a bound, until every one has both.
    let pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(10);
    let renderers = loop {
        let renderers = sandbox_report(pid, pid);
        if (!renderers.is_empty() && renderers.iter().all(|(_, sandboxed, _)| *sandboxed)) || Instant::now() > deadline {
            break renderers;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    for (renderer, sandboxed, report) in &renderers {
        println!("sandbox: renderer {renderer} sandboxed={sandboxed}: {report}");
    }
    assert!(!renderers.is_empty() && renderers.iter().all(|(_, sandboxed, _)| *sandboxed), "renderers not sandboxed: {renderers:?}");

    let second = fixture(&dir, "second.html", "Second fixture");
    session.send(&Request::Navigate { page: 1, url: second, load: 2 });
    session.until("the second title", |push| matches!(push, Push::State { page: 1, state: PageState { title, .. } } if title == "Second fixture"));

    session.send(&Request::Close { page: 1 });
    session.until("Closed", |push| matches!(push, Push::Closed { page: 1, itself: false }));
    session.send(&Request::Shutdown);
    let (code, stderr) = wait(&mut child);
    println!("exit {code:?}: {stderr}");
    assert_eq!(code, Some(0), "{stderr}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !group(pid).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(group(pid), Vec::<u32>::new(), "processes left in the helper's group");
}

#[test]
fn a_second_helper_on_a_profile_in_use_is_refused() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("lock");
    let staged = staged(&runtime, &dir.join("staged"));
    let profile = dir.join("profile");
    let (mut first, mut session) = spawn(&staged, &profile);
    session.until("Ready", |push| matches!(push, Push::Ready { .. }));
    let (mut second, _second_session) = spawn(&staged, &profile);
    let (code, stderr) = wait(&mut second);
    println!("second exit {code:?}: {stderr}");
    assert_eq!(code, Some(exit::INIT), "{stderr}");
    assert!(stderr.contains("profile-locked:") && stderr.contains(&profile.display().to_string()), "{stderr}");
    session.send(&Request::Shutdown);
    assert_eq!(wait(&mut first).0, Some(0));
}

/// The test's side of a frame socket: it plays the display runtime, keeps
/// each paint and when it came, and acks them while `ack` holds.
struct Display {
    paints: Arc<Mutex<Vec<(Instant, frame::Paint)>>>,
    /// Descriptors that came beside the paints.
    fds: Arc<Mutex<usize>>,
    ack: Arc<AtomicBool>,
}

impl Display {
    fn play(stream: UnixStream) -> Self {
        let display = Self { paints: Arc::default(), fds: Arc::default(), ack: Arc::new(AtomicBool::new(true)) };
        let (paints, fds, ack) = (display.paints.clone(), display.fds.clone(), display.ack.clone());
        let mut bytes = Vec::new();
        Hello { epoch: 0, pid: std::process::id(), classes: vec![romacs_browser_proto::frame_class()] }.record().encode_into(&mut bytes);
        (&stream).write_all(&bytes).expect("the display's hello");
        std::thread::spawn(move || {
            let (mut decoder, mut buffer) = (Decoder::default(), vec![0u8; 16 << 10]);
            loop {
                let mut arrived = Vec::new();
                match romacs_record::channel::receive(&stream, &mut buffer, &mut arrived) {
                    Ok(0) | Err(_) => return,
                    Ok(count) => decoder.push(&buffer[..count]),
                }
                *fds.lock().expect("fds") += arrived.len();
                while let Some(record) = decoder.pop().expect("well-formed frames") {
                    if record.class != FRAME_CLASS || record.kind != frame::PAINT {
                        continue;
                    }
                    let paint = frame::Paint::decode(&record.payload).expect("a paint");
                    if ack.load(Ordering::SeqCst) {
                        let mut bytes = Vec::new();
                        romacs_record::record::encode(paint.seq, FRAME_CLASS, frame::ACK, &frame::ack(paint.page, paint.seq), &mut bytes);
                        let _ = (&stream).write_all(&bytes);
                    }
                    paints.lock().expect("paints").push((Instant::now(), paint));
                }
            }
        });
        display
    }

    fn count(&self) -> usize { self.paints.lock().expect("paints").len() }

    /// The paints that came over the next SPAN.
    fn over(&self, span: Duration) -> u32 {
        let before = self.count();
        std::thread::sleep(span);
        u32::try_from(self.count() - before).unwrap_or(u32::MAX)
    }

    /// Wait, within the bound, for a paint after the COUNT-th.
    fn after(&self, count: usize) {
        let deadline = Instant::now() + BOUND;
        while self.count() <= count {
            assert!(Instant::now() < deadline, "no paint within {BOUND:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Say what the paints were, and check each is a DMA-BUF with an
    /// explicit modifier in a fourcc the display named.
    fn check(&self, formats: &[(u32, u64)]) {
        let paints = self.paints.lock().expect("paints");
        let first = &paints.first().expect("a paint").1;
        let fourcc = String::from_utf8_lossy(&first.format.to_le_bytes()).into_owned();
        println!("paint: {}x{} {fourcc} modifier {:#018x} planes {:?}", first.width, first.height, first.modifier, first.planes);
        let planes: usize = paints.iter().map(|(_, paint)| paint.planes.len()).sum();
        assert_eq!(*self.fds.lock().expect("fds"), planes, "a descriptor beside each plane");
        for (_, paint) in paints.iter() {
            assert_ne!(paint.modifier, formats::MOD_INVALID, "{paint:?}");
            assert!(formats.contains(&(paint.format, paint.modifier)), "a format the display did not name: {paint:?}");
            assert!(!paint.planes.is_empty() && paint.width > 0 && paint.height > 0, "{paint:?}");
        }
    }
}

/// The GPU the display side names, or a visible skip.
fn gpu() -> Option<(u64, Vec<(u32, u64)>)> {
    let found = formats::display();
    if found.is_none() {
        let _ = writeln!(std::io::stderr(), "skipped: no render node Vulkan samples DMA-BUFs on");
    }
    found
}

/// A page whose square slides back and forth while its URL ends in `#anim`.
fn animation(dir: &Path) -> String {
    let path = dir.join("anim.html");
    let html = "<!doctype html><title>Animation</title><style>body{margin:0;background:white}\
                #anim{position:absolute;left:20px;top:20px;width:80px;height:80px;background:#004080}\
                #anim:target{animation:slide 1s linear infinite alternate}@keyframes slide{to{transform:translateX(400px)}}</style>\
                <div id=anim></div>";
    std::fs::write(&path, html).expect("fixture");
    format!("file://{}#anim", path.display())
}

/// A framed helper staged in DIR, its display told of NODE and FORMATS, and
/// ready; LAUNCH says which display it is left beside.
fn framed(dir: &Path, runtime: &Runtime, (node, formats): &(u64, Vec<(u32, u64)>), x: Option<&DisplaySession>) -> (Child, Session, Display) {
    let staged = staged(runtime, &dir.join("staged"));
    let (child, mut session, frames) = spawn_with(&staged, &dir.join("profile"), &Launch { frames: true, x });
    let display = Display::play(frames.expect("a frame socket"));
    session.send(&Request::Display { render_node: *node, formats: formats.clone() });
    session.until("Ready", |push| matches!(push, Push::Ready { .. }));
    (child, session, display)
}

/// The count after `dropped=` in the helper's last words.
fn dropped(stderr: &str) -> u64 {
    stderr.lines().find_map(|line| line.strip_prefix("frames: ")).and_then(|line| line.split_once("dropped=")).and_then(|(_, n)| n.trim().parse().ok())
        .unwrap_or_else(|| panic!("no frame counts in: {stderr}"))
}

#[test]
fn a_framed_page_paints_at_its_rate_only_while_it_changes_and_shows() {
    let (Some(runtime), Some(gpu)) = (cef(), gpu()) else { return };
    let dir = scratch("framed");
    let (mut child, mut session, display) = framed(&dir, &runtime, &gpu, None);
    let moving = animation(&dir);
    session.send(&Request::Open { page: 1, url: moving.clone(), viewport: viewport(), hidden: false, load: 1 });
    display.after(0);
    let rate = f64::from(display.over(Duration::from_secs(5))) / 5.0;
    println!("animated: {rate:.2} paints/s at 120");
    assert!(rate >= 30.0, "an animated page painted {rate:.2} a second");
    display.check(&gpu.1);

    session.send(&Request::Navigate { page: 1, url: fixture(&dir, "still.html", "Still"), load: 2 });
    session.until("the still load", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished, .. }));
    std::thread::sleep(Duration::from_secs(1));
    let still = display.over(Duration::from_secs(5));
    println!("still: {still} paints over 5 s");
    assert_eq!(still, 0);

    session.send(&Request::Navigate { page: 1, url: moving, load: 3 });
    display.after(display.count());
    session.send(&Request::Hidden { page: 1, hidden: true });
    std::thread::sleep(Duration::from_millis(500));
    let hidden = display.over(Duration::from_secs(5));
    println!("hidden: {hidden} paints over 5 s");
    assert_eq!(hidden, 0);

    // Unacked, each paint waits out the bound and is dropped, and CEF goes on.
    display.ack.store(false, Ordering::SeqCst);
    session.send(&Request::Hidden { page: 1, hidden: false });
    display.after(display.count());
    let unacked = display.over(Duration::from_secs(3));
    println!("unacked: {unacked} paints over 3 s");
    assert!(unacked >= 10, "CEF stopped painting without acks: {unacked} in 3 s");
    session.send(&Request::Shutdown);
    let (code, stderr) = wait(&mut child);
    println!("exit {code:?}: {stderr}");
    assert_eq!(code, Some(0), "{stderr}");
    assert!(dropped(&stderr) >= u64::from(unacked), "{stderr}");
}

#[test]
fn a_framed_page_paints_beside_an_x_display() {
    let (Some(runtime), Some(gpu)) = (cef(), gpu()) else { return };
    let dir = scratch("framed-x11");
    let x = match romacs_infra::display::start_xvfb(&dir.join("xvfb")) {
        Ok(x) => x,
        Err(error) => return drop(writeln!(std::io::stderr(), "skipped: no private Xvfb: {error}")),
    };
    let (mut child, mut session, display) = framed(&dir, &runtime, &gpu, Some(&x));
    session.send(&Request::Open { page: 1, url: animation(&dir), viewport: viewport(), hidden: false, load: 1 });
    display.after(0);
    let rate = f64::from(display.over(Duration::from_secs(2))) / 2.0;
    let on = x.env().iter().find(|(name, _)| name == "DISPLAY").map_or("?", |(_, value)| value.as_str());
    println!("beside X display {on}: {rate:.2} paints/s");
    display.check(&gpu.1);
    session.send(&Request::Shutdown);
    let (code, stderr) = wait(&mut child);
    println!("exit {code:?}: {stderr}");
    assert_eq!(code, Some(0), "{stderr}");
    assert!(rate >= 30.0, "{rate:.2} paints a second");
}

#[test]
fn a_framed_helper_needs_its_display_first() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("framed-display-first");
    let staged = staged(&runtime, &dir.join("staged"));
    let (mut child, mut session, _frames) = spawn_with(&staged, &dir.join("profile"), &Launch { frames: true, x: None });
    session.send(&Request::Open { page: 1, url: "about:blank".into(), viewport: viewport(), hidden: false, load: 1 });
    let (code, stderr) = wait(&mut child);
    println!("exit {code:?}: {stderr}");
    assert_eq!(code, Some(exit::INIT), "{stderr}");
    assert!(stderr.contains("display-missing:"), "{stderr}");
}

/// The Chrome Web Store's "Add to Chrome" calls `chrome.webstorePrivate`,
/// whose install prompt libcef shows on a browser window a windowless page
/// lacks, and crashed the helper: the store sees no such API, and the click
/// leaves the helper serving. Needs the network: a store page that does not
/// load says `skipped:`.
#[test]
fn the_web_store_cannot_prompt_an_install() {
    const STORE: &str = "https://chromewebstore.google.com/detail/dark-reader/eimadpbcbfnmbkopoojfekhnkhdbieeh";
    let Some(runtime) = cef() else { return };
    let dir = scratch("webstore");
    let staged = staged(&runtime, &dir.join("staged"));
    let (mut child, mut session) = spawn(&staged, &dir.join("profile"));
    session.until("Ready", |push| matches!(push, Push::Ready { .. }));
    session.send(&Request::Open { page: 1, url: STORE.into(), viewport: viewport(), hidden: false, load: 1 });
    let loaded = session.until("the store's load", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished | PageEvent::LoadFailed, .. }));
    if matches!(loaded, Push::Event { event: PageEvent::LoadFailed, .. }) {
        let _ = writeln!(std::io::stderr(), "skipped: the store page failed to load: {loaded:?}");
        session.send(&Request::Shutdown);
        wait(&mut child);
        return;
    }
    // Google's consent page may come first, in the EU: it is declined.
    let click = "(() => { const button = name => [...document.querySelectorAll('button')].find(b => name.test(b.innerText)); \
                 button(/reject all/i)?.click(); const add = button(/add to chrome/i); add?.click(); \
                 return JSON.stringify({ origin: location.origin, api: typeof chrome.webstorePrivate, clicked: !!add }); })()";
    let deadline = Instant::now() + Duration::from_secs(30);
    let seen = loop {
        let seen: serde_json::Value = session.evaluate(1, click).and_then(|text| serde_json::from_str(text.as_str()?).ok()).unwrap_or_default();
        if seen["clicked"] == true || Instant::now() > deadline {
            break seen;
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    println!("store: {seen}");
    if seen["origin"] != "https://chromewebstore.google.com" {
        let _ = writeln!(std::io::stderr(), "skipped: the store page did not load: {seen}");
        session.send(&Request::Shutdown);
        wait(&mut child);
        return;
    }
    assert_eq!(seen["api"], "undefined", "{seen}");
    // A prompt that crashed did so within a second or two of the click.
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(session.evaluate(2, "1+1"), Some(serde_json::json!(2)), "the helper died after the click");
    session.send(&Request::Shutdown);
    let (code, stderr) = wait(&mut child);
    println!("exit {code:?}: {stderr}");
    assert_eq!(code, Some(0), "{stderr}");
}

#[test]
fn text_commits_into_password_and_text_inputs() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("text-commit");
    let staged = staged(&runtime, &dir.join("staged"));
    let (mut child, mut session) = spawn(&staged, &dir.join("profile"));
    session.until("Ready", |push| matches!(push, Push::Ready { .. }));

    let html = "<!doctype html><title>Inputs</title>\
                <input id=pw type=password><input id=txt type=text>\
                <textarea id=ta></textarea><div id=ce contenteditable=true></div>";
    let path = dir.join("inputs.html");
    std::fs::write(&path, html).expect("fixture");
    let url = format!("file://{}", path.display());
    session.send(&Request::Open { page: 1, url, viewport: viewport(), hidden: false, load: 1 });
    session.until("inputs loaded", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished, load: 1, .. }));

    let mut req = 10u64;
    let mut expect_text = |session: &mut Session, setup: &str, blur_host: bool, text: &str, read: &str| {
        req += 1;
        assert_eq!(session.evaluate(req, setup), Some(serde_json::json!(true)), "{setup}");
        if blur_host {
            session.send(&Request::Focus { page: 1, focused: false });
            req += 1;
            let _ = session.evaluate(req, "true");
        }
        session.send(&Request::Text { page: 1, text: text.into() });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            req += 1;
            let got = session.evaluate(req, read);
            if got == Some(serde_json::json!(text)) {
                return;
            }
            assert!(Instant::now() < deadline, "{read}: expected {text:?}, got {got:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };

    expect_text(&mut session, "pw.focus(); true", true, "s3cr3t!λ", "pw.value");
    expect_text(&mut session, "txt.focus(); true", false, "hello ünï", "txt.value");
    expect_text(&mut session, "ta.focus(); true", true, "line1\nline2", "ta.value");
    expect_text(&mut session, "ce.focus(); true", false, "rich text", "ce.textContent");

    session.send(&Request::Close { page: 1 });
    session.until("Closed", |push| matches!(push, Push::Closed { page: 1, .. }));
    session.send(&Request::Shutdown);
    let (code, stderr) = wait(&mut child);
    assert_eq!(code, Some(0), "{stderr}");
}

/// A minimal single-response loopback HTTP server counting GET hits until `stop` is set.
fn http_server(body: &'static str) -> (String, Arc<AtomicUsize>, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let hits = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (hits_bg, stop_bg) = (Arc::clone(&hits), Arc::clone(&stop));
    std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    hits_bg.fetch_add(1, Ordering::SeqCst);
                    let mut buf = [0u8; 1024];
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                    let _ = stream.read(&mut buf);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://127.0.0.1:{port}/"), hits, stop)
}

#[test]
fn close_during_bootstrap_keeps_helper_alive() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("bootstrap-close");
    let staged = staged(&runtime, &dir.join("staged"));
    let (url, _hits, stop) = http_server("<!doctype html><title>Fast</title><p>ok</p>");
    let (mut child, mut session) = spawn(&staged, &dir.join("profile"));
    session.until("Ready", |push| matches!(push, Push::Ready { .. }));

    for page in 1..=5u64 {
        session.send(&Request::Open { page, url: url.clone(), viewport: viewport(), hidden: false, load: 1 });
        session.send(&Request::Close { page });
        session.until("Closed", |push| matches!(push, Push::Closed { page: p, .. } if *p == page));
    }
    session.send(&Request::Open { page: 1, url: "about:blank".into(), viewport: viewport(), hidden: false, load: 1 });
    session.until("blank loaded", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished, load: 1, .. }));
    assert_eq!(session.evaluate(10, "1+1"), Some(serde_json::json!(2)));
    session.send(&Request::Close { page: 1 });
    session.until("Closed", |push| matches!(push, Push::Closed { page: 1, .. }));
    session.send(&Request::Shutdown);
    let (code, stderr) = wait(&mut child);
    stop.store(true, Ordering::Release);
    assert_eq!(code, Some(0), "{stderr}");
}

#[test]
fn reload_stop_and_history_during_bootstrap() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("bootstrap-go-history");
    let staged = staged(&runtime, &dir.join("staged"));
    let (url, hits, stop) = http_server("<!doctype html><title>Boot</title><p>ok</p>");
    let (mut child, mut session) = spawn(&staged, &dir.join("profile"));
    session.until("Ready", |push| matches!(push, Push::Ready { .. }));

    // B2: Open(load=1) -> immediate Go(Reload, load=2) must settle serial 2.
    session.send(&Request::Open { page: 1, url: url.clone(), viewport: viewport(), hidden: false, load: 1 });
    session.send(&Request::Go { page: 1, go: Go::Reload, load: 2 });
    session.until("reload settled", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished, load: 2, .. }));

    // B3: Fresh HTTP open has exactly 1 navigation history entry (no about:blank) and can_go_back == false.
    session.send(&Request::Call { page: 1, request: 20, method: "Page.getNavigationHistory".into(), params: "{}".into() });
    let Push::Reply { ok, result, .. } = session.until("history", |push| matches!(push, Push::Reply { request: 20, .. })) else { unreachable!() };
    assert!(ok, "{result}");
    let hist: serde_json::Value = serde_json::from_str(&result).expect("history json");
    assert_eq!(hist["currentIndex"], 0, "{hist}");
    assert_eq!(hist["entries"].as_array().map(Vec::len), Some(1), "{hist}");
    assert_eq!(hist["entries"][0]["url"], url, "{hist}");
    session.send(&Request::Close { page: 1 });
    session.until("Closed 1", |push| matches!(push, Push::Closed { page: 1, .. }));

    // B2: Open(load=1) -> immediate Go(Stop) settles and never contacts the HTTP server.
    hits.store(0, Ordering::SeqCst);
    session.send(&Request::Open { page: 2, url: url.clone(), viewport: viewport(), hidden: false, load: 1 });
    session.send(&Request::Go { page: 2, go: Go::Stop, load: 1 });
    session.until("stop settled", |push| matches!(push, Push::Event { page: 2, event: PageEvent::LoadFailed, load: 1, .. }));
    std::thread::sleep(Duration::from_millis(350));
    assert_eq!(hits.load(Ordering::SeqCst), 0, "stopped bootstrap must not hit the HTTP server");
    session.send(&Request::Close { page: 2 });
    session.until("Closed 2", |push| matches!(push, Push::Closed { page: 2, .. }));

    // Direct about:blank open still settles serial 1 cleanly.
    session.send(&Request::Open { page: 3, url: "about:blank".into(), viewport: viewport(), hidden: false, load: 1 });
    session.until("blank settled", |push| matches!(push, Push::Event { page: 3, event: PageEvent::LoadFinished, load: 1, .. }));
    session.send(&Request::Close { page: 3 });
    session.until("Closed 3", |push| matches!(push, Push::Closed { page: 3, .. }));

    session.send(&Request::Shutdown);
    let (code, stderr) = wait(&mut child);
    stop.store(true, Ordering::Release);
    assert_eq!(code, Some(0), "{stderr}");
}

/// A loopback HTTP server that answers each request with what RESPOND
/// makes of its head, until `stop` is set.
fn http_serve(respond: fn(&str) -> String) -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    std::thread::spawn(move || {
        while !stopped.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buf = [0u8; 4096];
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let count = stream.read(&mut buf).unwrap_or(0);
                    let _ = stream.write_all(respond(&String::from_utf8_lossy(&buf[..count])).as_bytes());
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
    });
    (format!("http://127.0.0.1:{port}/"), stop)
}

fn http_response(status: &str, headers: &str, body: &str) -> String {
    format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

/// Page 1 of a fresh helper in DIR, open at a document with BODY, loaded.
fn page_with(dir: &Path, runtime: &Runtime, body: &str) -> (Child, Session) {
    let staged = staged(runtime, &dir.join("staged"));
    let (child, mut session) = spawn(&staged, &dir.join("profile"));
    session.until("Ready", |push| matches!(push, Push::Ready { .. }));
    let path = dir.join("page.html");
    std::fs::write(&path, format!("<!doctype html><title>Asks</title>{body}")).expect("fixture");
    session.send(&Request::Open { page: 1, url: format!("file://{}", path.display()), viewport: viewport(), hidden: false, load: 1 });
    session.until("the page", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished, load: 1, .. }));
    (child, session)
}

fn evaluate_call(session: &mut Session, request: u64, expression: &str) { evaluate_on(session, 1, request, expression); }

/// Evaluate EXPRESSION in PAGE as call REQUEST, as a user's gesture.
fn evaluate_on(session: &mut Session, page: u64, request: u64, expression: &str) {
    let params = serde_json::json!({ "expression": expression, "returnByValue": true, "userGesture": true }).to_string();
    session.send(&Request::Call { page, request, method: "Runtime.evaluate".into(), params });
}

/// The value of call REQUEST, which must succeed.
fn value_of(session: &mut Session, request: u64) -> serde_json::Value {
    let Push::Reply { ok, result, .. } = session.until("the reply", |push| matches!(push, Push::Reply { request: r, .. } if *r == request)) else { unreachable!() };
    assert!(ok, "{result}");
    serde_json::from_str::<serde_json::Value>(&result).expect("JSON")["result"]["value"].clone()
}

/// The next prompt of page 1: its id and what it asks.
fn next_prompt(session: &mut Session) -> (u64, Ask) {
    let Push::Prompt { prompt, ask, .. } = session.until("a prompt", |push| matches!(push, Push::Prompt { page: 1, .. })) else { unreachable!() };
    (prompt, ask)
}

/// EXPRESSION's value as call REQUEST, its one prompt answered OK with VALUES;
/// what the prompt asked, and the value.
fn answered(session: &mut Session, request: u64, expression: &str, ok: bool, values: &[&str]) -> (Ask, serde_json::Value) {
    evaluate_call(session, request, expression);
    let (prompt, ask) = next_prompt(session);
    session.send(&Request::PromptReply { prompt, ok, values: values.iter().map(|v| (*v).to_owned()).collect() });
    let Push::Reply { ok, result, .. } = session.until("the reply", |push| matches!(push, Push::Reply { request: r, .. } if *r == request)) else { unreachable!() };
    assert!(ok, "{result}");
    let value: serde_json::Value = serde_json::from_str(&result).expect("JSON");
    (ask, value["result"]["value"].clone())
}

fn shut(mut child: Child, mut session: Session) {
    session.send(&Request::Shutdown);
    let (code, stderr) = wait(&mut child);
    assert_eq!(code, Some(0), "{stderr}");
}

#[test]
fn script_dialogs_wait_for_the_sessions_answer() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("script-dialogs");
    let (child, mut session) = page_with(&dir, &runtime, "<p>dialogs");
    let (ask, value) = answered(&mut session, 11, "confirm('Sure?')", true, &[]);
    assert!(matches!(&ask, Ask::Script { dialog: Dialog::Confirm, message, .. } if message == "Sure?"), "{ask:?}");
    assert_eq!(value, serde_json::json!(true));
    assert_eq!(answered(&mut session, 12, "confirm('Again?')", false, &[]).1, serde_json::json!(false));
    let (ask, value) = answered(&mut session, 13, "prompt('Name?', 'λ')", true, &["Ann"]);
    assert!(matches!(&ask, Ask::Script { dialog: Dialog::Prompt, default, .. } if default == "λ"), "{ask:?}");
    assert_eq!(value, serde_json::json!("Ann"));
    assert_eq!(answered(&mut session, 14, "prompt('Name?')", false, &[]).1, serde_json::Value::Null);
    let (ask, _) = answered(&mut session, 15, "alert('Hi'); 1", true, &[]);
    assert!(matches!(ask, Ask::Script { dialog: Dialog::Alert, .. }));

    // A reply to a prompt no longer held changes nothing.
    session.send(&Request::PromptReply { prompt: 1, ok: true, values: vec![] });
    assert_eq!(session.evaluate(16, "1+1"), Some(serde_json::json!(2)));
    shut(child, session);
}

#[test]
fn a_closing_page_drops_its_prompts() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("prompt-close");
    let (child, mut session) = page_with(&dir, &runtime, "<p>close");
    evaluate_call(&mut session, 11, "confirm('Stay?')");
    let (prompt, _) = next_prompt(&mut session);
    session.send(&Request::Close { page: 1 });
    session.until("the prompt gone", |push| matches!(push, Push::PromptGone { page: 1, prompt: p } if *p == prompt));
    session.until("Closed", |push| matches!(push, Push::Closed { page: 1, .. }));
    shut(child, session);
}

#[test]
fn moving_on_drops_the_pages_dialogs() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("prompt-navigate");
    let (child, mut session) = page_with(&dir, &runtime, "<p>stay");
    evaluate_call(&mut session, 11, "confirm('Stay?')");
    let (prompt, _) = next_prompt(&mut session);
    let next = fixture(&dir, "next.html", "Next");
    session.send(&Request::Navigate { page: 1, url: next, load: 2 });
    session.until("the dialog gone", |push| matches!(push, Push::PromptGone { page: 1, prompt: p } if *p == prompt));
    session.until("the next page", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished, load: 2, .. }));
    assert_eq!(session.evaluate(12, "document.title"), Some(serde_json::json!("Next")));
    shut(child, session);
}

#[test]
fn a_file_chooser_takes_the_paths_chosen() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("file-chooser");
    let (child, mut session) = page_with(&dir, &runtime, "<input id=f type=file multiple accept='.txt'>");
    let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
    std::fs::write(&a, "a").expect("a");
    std::fs::write(&b, "b").expect("b");
    evaluate_call(&mut session, 11, "f.click(); true");
    let (prompt, ask) = next_prompt(&mut session);
    assert!(matches!(&ask, Ask::File { mode: FileMode::OpenMultiple, accept, .. } if accept.iter().any(|f| f == ".txt")), "{ask:?}");
    let paths = vec![a.display().to_string(), b.display().to_string()];
    session.send(&Request::PromptReply { prompt, ok: true, values: paths });
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut request = 20;
    loop {
        request += 1;
        let names = session.evaluate(request, "Array.from(f.files).map(f => f.name).join(',')");
        if names == Some(serde_json::json!("a.txt,b.txt")) {
            break;
        }
        assert!(Instant::now() < deadline, "files: {names:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    shut(child, session);
}

#[test]
fn a_download_goes_where_the_session_says() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("download");
    let (url, stop) = http_serve(|_| http_response("200 OK", "Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"data.bin\"\r\n", "payload"));
    let (child, mut session) = page_with(&dir, &runtime, "<p>download");
    session.send(&Request::Navigate { page: 1, url: format!("{url}data.bin"), load: 2 });
    let (prompt, ask) = next_prompt(&mut session);
    assert!(matches!(&ask, Ask::Download { name, .. } if name == "data.bin"), "{ask:?}");
    let target = dir.join("saved.bin");
    session.send(&Request::PromptReply { prompt, ok: true, values: vec![target.display().to_string()] });
    let done = session.until("the download's end", |push| matches!(push, Push::Download { page: 1, download } if download.status.ended()));
    assert!(matches!(&done, Push::Download { download, .. } if download.status == DownloadStatus::Complete), "{done:?}");
    assert_eq!(std::fs::read_to_string(&target).ok().as_deref(), Some("payload"));
    stop.store(true, Ordering::Release);
    shut(child, session);
}

#[test]
fn a_refused_download_is_canceled() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("download-refused");
    let (url, stop) = http_serve(|_| http_response("200 OK", "Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"no.bin\"\r\n", "payload"));
    let (child, mut session) = page_with(&dir, &runtime, "<p>refuse");
    session.send(&Request::Navigate { page: 1, url: format!("{url}no.bin"), load: 2 });
    let (prompt, _) = next_prompt(&mut session);
    session.send(&Request::PromptReply { prompt, ok: false, values: vec![] });
    let done = session.until("the download's end", |push| matches!(push, Push::Download { page: 1, download } if download.status.ended()));
    assert!(matches!(&done, Push::Download { download, .. } if download.status == DownloadStatus::Canceled), "{done:?}");
    assert_eq!(session.evaluate(12, "1+1"), Some(serde_json::json!(2)), "the page lives on");
    stop.store(true, Ordering::Release);
    shut(child, session);
}

/// A loopback server whose download sends its first bytes of many, then
/// holds on until `stop` is set. Each connection is its own: Chromium may
/// open one ahead that asks nothing.
fn http_trickle() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener");
    let port = listener.local_addr().expect("addr").port();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().map_while(Result::ok) {
            let stopped = Arc::clone(&stopped);
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                if stream.read(&mut buf).unwrap_or(0) == 0 { return }
                let head = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"slow.bin\"\r\nContent-Length: 1000000\r\n\r\n";
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&[0u8; 1000]);
                while !stopped.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
        }
    });
    (format!("http://127.0.0.1:{port}/slow.bin"), stop)
}

#[test]
fn a_closing_page_cancels_its_downloads() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("download-close");
    let (url, stop) = http_trickle();
    let (child, mut session) = page_with(&dir, &runtime, "<p>slow");
    session.send(&Request::Navigate { page: 1, url, load: 2 });
    let (prompt, _) = next_prompt(&mut session);
    session.send(&Request::PromptReply { prompt, ok: true, values: vec![dir.join("slow.bin").display().to_string()] });
    session.until("the download running", |push| matches!(push, Push::Download { page: 1, download } if download.received > 0));
    session.send(&Request::Close { page: 1 });
    let ended = session.until("its end", |push| matches!(push, Push::Download { page: 1, download } if download.status.ended()) || matches!(push, Push::Closed { .. }));
    assert!(matches!(&ended, Push::Download { download, .. } if download.status == DownloadStatus::Canceled), "said canceled before the close: {ended:?}");
    stop.store(true, Ordering::Release);
    shut(child, session);
}

#[test]
fn a_refused_leave_ends_the_sessions_navigation() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("unload-refused");
    let (child, mut session) = page_with(&dir, &runtime, "<p>stay");
    let guard = "addEventListener('beforeunload', event => { event.preventDefault(); event.returnValue = 'stay'; }); true";
    evaluate_call(&mut session, 11, guard);
    session.until("the guard", |push| matches!(push, Push::Reply { request: 11, .. }));
    let next = fixture(&dir, "next.html", "Next");
    session.send(&Request::Navigate { page: 1, url: next, load: 2 });
    let (prompt, ask) = next_prompt(&mut session);
    assert!(matches!(ask, Ask::Unload { reload: false, .. }), "{ask:?}");
    session.send(&Request::PromptReply { prompt, ok: false, values: vec![] });
    session.until("the navigation's end", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFailed, load: 2, .. }));
    assert_eq!(session.evaluate(12, "document.title"), Some(serde_json::json!("Asks")), "the page stayed");
    shut(child, session);
}

#[test]
fn moving_on_drops_a_credentials_question() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("auth-navigate");
    let (url, stop) = http_serve(|_| http_response("401 Unauthorized", "WWW-Authenticate: Basic realm=\"tests\"\r\n", "no"));
    let (child, mut session) = page_with(&dir, &runtime, "<p>auth");
    session.send(&Request::Navigate { page: 1, url, load: 2 });
    let (prompt, ask) = next_prompt(&mut session);
    assert!(matches!(ask, Ask::Auth { .. }), "{ask:?}");
    let next = fixture(&dir, "next.html", "Next");
    session.send(&Request::Navigate { page: 1, url: next, load: 3 });
    session.until("the question gone", |push| matches!(push, Push::PromptGone { page: 1, prompt: p } if *p == prompt));
    session.until("the next page", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished, load: 3, .. }));
    assert_eq!(session.evaluate(12, "document.title"), Some(serde_json::json!("Next")));
    stop.store(true, Ordering::Release);
    shut(child, session);
}

/// Media access is the one kind a windowless page asks: Chromium itself
/// refuses notifications, geolocation and the clipboard there unasked.
#[test]
fn media_access_is_the_sessions_to_give() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("permission");
    let (url, stop) = http_serve(|_| http_response("200 OK", "Content-Type: text/html\r\n", "<!doctype html><title>Media</title>"));
    let (child, mut session) = page_with(&dir, &runtime, "<p>media");
    session.send(&Request::Navigate { page: 1, url, load: 2 });
    session.until("the served page", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished, load: 2, .. }));
    let ask = "navigator.mediaDevices.getUserMedia({audio: true}).then(() => document.title = 'granted', e => document.title = e.name); true";
    for (request, ok) in [(11, false), (12, true)] {
        evaluate_call(&mut session, request, ask);
        let (prompt, asked) = next_prompt(&mut session);
        assert!(matches!(&asked, Ask::Permission { permissions, .. } if permissions == &["microphone"]), "{asked:?}");
        session.send(&Request::PromptReply { prompt, ok, values: Vec::new() });
        let refused = |title: &str| title == "NotAllowedError";
        session.until("the page's answer", |push| matches!(push, Push::State { page: 1, state: PageState { title, .. } }
            if title != "Media" && refused(title) != ok));
        let _ = session.evaluate(request + 10, "document.title = 'Media'");
    }
    stop.store(true, Ordering::Release);
    shut(child, session);
}

#[test]
fn http_credentials_come_from_the_session() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("auth");
    // "ann:pw" in base64.
    let (url, stop) = http_serve(|head| if head.contains("Authorization: Basic YW5uOnB3") {
        http_response("200 OK", "Content-Type: text/html\r\n", "<!doctype html><title>Authed</title>")
    } else {
        http_response("401 Unauthorized", "WWW-Authenticate: Basic realm=\"tests\"\r\nContent-Type: text/html\r\n", "no")
    });
    let (child, mut session) = page_with(&dir, &runtime, "<p>auth");
    session.send(&Request::Navigate { page: 1, url, load: 2 });
    let (prompt, ask) = next_prompt(&mut session);
    assert!(matches!(&ask, Ask::Auth { realm, scheme, proxy: false, .. } if realm == "tests" && scheme == "basic"), "{ask:?}");
    session.send(&Request::PromptReply { prompt, ok: true, values: vec!["ann".into(), "pw".into()] });
    session.until("the authed title", |push| matches!(push, Push::State { page: 1, state: PageState { title, .. } } if title == "Authed"));
    stop.store(true, Ordering::Release);
    shut(child, session);
}

/// The first page a page opens.
const POPUP: u64 = POPUP_BASE + 1;

#[test]
fn window_open_makes_a_linked_page_that_closes_itself() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("popup-linked");
    let popup = dir.join("auth.html");
    std::fs::write(&popup, "<!doctype html><title>Auth</title><script>window.opener.postMessage('oauth-ok', '*')</script>").expect("fixture");
    let body = "<script>window.got = []; addEventListener('message', event => got.push(event.data))</script>";
    let (child, mut session) = page_with(&dir, &runtime, body);
    let url = format!("file://{}", popup.display());
    evaluate_call(&mut session, 11, &format!("window.open({}, 'auth', 'width=400,height=300') !== null", serde_json::json!(url)));
    let opened = session.until("the popup", |push| matches!(push, Push::PopupOpened { .. }));
    assert_eq!(opened, Push::PopupOpened { opener: 1, page: POPUP, url: url.clone(), disposition: PopupDisposition::Popup });
    assert_eq!(value_of(&mut session, 11), serde_json::json!(true));
    session.until("its load", |push| matches!(push, Push::Event { page: POPUP, event: PageEvent::LoadFinished, load: 1, .. }));
    let deadline = Instant::now() + BOUND;
    while session.evaluate(12, "window.got.join()") != Some(serde_json::json!("oauth-ok")) {
        assert!(Instant::now() < deadline, "the opener never got the popup's message");
        std::thread::sleep(Duration::from_millis(50));
    }
    evaluate_on(&mut session, POPUP, 13, "window.close()");
    session.until("the popup closed", |push| matches!(push, Push::Closed { page: POPUP, itself: true }));
    assert_eq!(session.evaluate(14, "1+1"), Some(serde_json::json!(2)), "the opener stays");
    shut(child, session);
}

#[test]
fn a_popup_takes_its_id_past_the_base_the_session_gave() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("popup-base");
    let (child, mut session) = page_with(&dir, &runtime, "<p>opener");
    let base = 5 * POPUP_BASE;
    session.send(&Request::PopupIds { base });
    evaluate_call(&mut session, 11, "window.open('about:blank', 'x', 'width=300,height=200') !== null");
    let opened = session.until("the popup", |push| matches!(push, Push::PopupOpened { .. }));
    assert!(matches!(opened, Push::PopupOpened { page, .. } if page == base + 1), "{opened:?}");
    shut(child, session);
}

#[test]
fn a_blank_target_link_opens_a_page_at_its_url() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("popup-blank");
    let next = fixture(&dir, "next.html", "Next");
    let (child, mut session) = page_with(&dir, &runtime, &format!("<a id=a href=\"{next}\" target=_blank>next</a>"));
    evaluate_call(&mut session, 11, "document.getElementById('a').click(), 1");
    let opened = session.until("the new page", |push| matches!(push, Push::PopupOpened { .. }));
    assert_eq!(opened, Push::PopupOpened { opener: 1, page: POPUP, url: next.clone(), disposition: PopupDisposition::ForegroundTab });
    session.until("its title", |push| matches!(push, Push::State { page: POPUP, state: PageState { title, .. } } if title == "Next"));
    session.until("its load", |push| matches!(push, Push::Event { page: POPUP, event: PageEvent::LoadFinished, load: 1, .. }));
    session.send(&Request::Resize { page: POPUP, viewport: Viewport { width: 640, height: 480, scale: 1.0 } });
    evaluate_on(&mut session, POPUP, 12, "innerWidth");
    assert_eq!(value_of(&mut session, 12), serde_json::json!(640), "it takes its own size");
    session.send(&Request::Close { page: POPUP });
    session.until("Closed", |push| matches!(push, Push::Closed { page: POPUP, itself: false }));
    shut(child, session);
}

/// The opener's page, the popup's, which fetches what the blocker blocks,
/// and that.
fn popup_site(request: &str) -> String {
    let path = request.split_whitespace().nth(1).unwrap_or("/");
    let html = "Content-Type: text/html\r\n";
    match path {
        "/popup" => http_response("200 OK", html, "<!doctype html><title>Popup</title><script>\
            fetch('/ads/x.js').then(() => document.title = 'fetched', () => document.title = 'blocked')</script>"),
        "/ads/x.js" => http_response("200 OK", "Content-Type: text/javascript\r\n", "1"),
        _ => http_response("200 OK", html, "<!doctype html><title>Opener</title>"),
    }
}

#[test]
fn a_popup_asks_and_blocks_as_any_page() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("popup-asks");
    let (base, stop) = http_serve(popup_site);
    let staged = staged(&runtime, &dir.join("staged"));
    let (child, mut session) = spawn(&staged, &dir.join("profile"));
    session.until("Ready", |push| matches!(push, Push::Ready { .. }));
    session.send(&Request::Open { page: 1, url: base.clone(), viewport: viewport(), hidden: false, load: 1 });
    session.until("the opener", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished, load: 1, .. }));
    let rules = serde_json::json!({ "enabled": true, "rulesText": "/ads/x.js" }).to_string();
    session.send(&Request::Call { page: 1, request: 10, method: "Romacs.adblock.configure".into(), params: rules });
    let Push::Reply { ok, result, .. } = session.until("the rules", |push| matches!(push, Push::Reply { request: 10, .. })) else { unreachable!() };
    assert!(ok, "{result}");
    evaluate_call(&mut session, 11, "window.open('/popup', 'p', 'width=300,height=200') !== null");
    session.until("the popup", |push| matches!(push, Push::PopupOpened { opener: 1, page: POPUP, .. }));
    session.until("its blocked fetch", |push| matches!(push, Push::State { page: POPUP, state: PageState { title, .. } } if title == "blocked"));
    evaluate_on(&mut session, POPUP, 12, "confirm('Popup?')");
    let Push::Prompt { prompt, ask, .. } = session.until("its question", |push| matches!(push, Push::Prompt { page: POPUP, .. })) else { unreachable!() };
    assert!(matches!(&ask, Ask::Script { dialog: Dialog::Confirm, message, .. } if message == "Popup?"), "{ask:?}");
    session.send(&Request::PromptReply { prompt, ok: true, values: vec![] });
    assert_eq!(value_of(&mut session, 12), serde_json::json!(true));
    session.send(&Request::Close { page: 1 });
    session.until("the opener closed", |push| matches!(push, Push::Closed { page: 1, .. }));
    evaluate_on(&mut session, POPUP, 13, "document.title");
    assert_eq!(value_of(&mut session, 13), serde_json::json!("blocked"), "a popup outlives its opener");
    stop.store(true, Ordering::Release);
    shut(child, session);
}

/// A popup starts hidden, so its first paints may come before the session
/// binds a surface for it: shown, even a still one paints again.
#[test]
fn a_framed_popup_paints_once_shown() {
    let (Some(runtime), Some(gpu)) = (cef(), gpu()) else { return };
    let dir = scratch("framed-popup");
    let (child, mut session, display) = framed(&dir, &runtime, &gpu, None);
    let still = fixture(&dir, "still.html", "Still");
    session.send(&Request::Open { page: 1, url: still.clone(), viewport: viewport(), hidden: false, load: 1 });
    session.until("the opener", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished, load: 1, .. }));
    evaluate_call(&mut session, 11, &format!("open({}, 'p', 'width=300,height=200') !== null", serde_json::json!(still)));
    session.until("the popup", |push| matches!(push, Push::PopupOpened { page: POPUP, .. }));
    session.until("its load", |push| matches!(push, Push::Event { page: POPUP, event: PageEvent::LoadFinished, load: 1, .. }));
    std::thread::sleep(Duration::from_millis(500));
    let popup_paints = || display.paints.lock().expect("paints").iter().filter(|(_, paint)| paint.page == POPUP).count();
    let before = popup_paints();
    session.send(&Request::Hidden { page: POPUP, hidden: false });
    let deadline = Instant::now() + BOUND;
    while popup_paints() <= before {
        assert!(Instant::now() < deadline, "the shown popup never painted");
        std::thread::sleep(Duration::from_millis(10));
    }
    display.check(&gpu.1);
    shut(child, session);
}

/// An OAuth library's way: an empty popup first, its location set after.
#[test]
fn an_empty_popup_takes_the_location_its_opener_sets() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("popup-empty");
    let next = fixture(&dir, "next.html", "Next");
    let (child, mut session) = page_with(&dir, &runtime, "<p>opener");
    evaluate_call(&mut session, 11, &format!("window.w = open('', 'p', 'width=300,height=200'); w.location = {}; 1", serde_json::json!(next)));
    let opened = session.until("the popup", |push| matches!(push, Push::PopupOpened { .. }));
    assert!(matches!(&opened, Push::PopupOpened { opener: 1, page: POPUP, url, .. } if url.is_empty() || url == "about:blank"), "{opened:?}");
    // Its blank document is its first load; the location the opener sets
    // is the page's own navigation, as a link it follows would be.
    session.until("its blank load", |push| matches!(push, Push::Event { page: POPUP, event: PageEvent::LoadFinished, load: 1, .. }));
    session.until("the location set", |push| matches!(push, Push::State { page: POPUP, state: PageState { url, title, .. } } if *url == next && title == "Next"));
    session.until("its end", |push| matches!(push, Push::Event { page: POPUP, event: PageEvent::LoadFinished, .. }));
    shut(child, session);
}

/// FedCM's native account-picker bubble dereferences NULL in windowless CEF
/// (no Chrome browser window); `--disable-features=FedCm` keeps it off on
/// secure origins such as localhost.
#[test]
fn fedcm_is_disabled_on_windowless_pages() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("fedcm-off");
    let staged = staged(&runtime, &dir.join("staged"));
    let (url, _hits, stop) = http_server("<!doctype html><title>FedCM</title>");
    let (child, mut session) = spawn(&staged, &dir.join("profile"));
    session.until("Ready", |push| matches!(push, Push::Ready { .. }));
    session.send(&Request::Open { page: 1, url, viewport: viewport(), hidden: false, load: 1 });
    session.until("loaded", |push| matches!(push, Push::Event { page: 1, event: PageEvent::LoadFinished, load: 1, .. }));
    assert_eq!(
        session.evaluate(11, "isSecureContext && typeof window.IdentityCredential === 'undefined'"),
        Some(serde_json::json!(true)),
        "FedCM must be disabled in windowless CEF"
    );
    stop.store(true, Ordering::Release);
    shut(child, session);
}

/// Overlay scrollbars appear only while scrolling and take zero layout gutter.
#[test]
fn overlay_scrollbars_take_no_layout_gutter() {
    let Some(runtime) = cef() else { return };
    let dir = scratch("overlay-scrollbars");
    let html = "<div style='height:4000px'><div id=b style='width:100px;height:100px;overflow:scroll'><div style='height:500px'></div></div></div>";
    let (child, mut session) = page_with(&dir, &runtime, html);
    let expr = "window.innerWidth - document.documentElement.clientWidth === 0 && b.offsetWidth === b.clientWidth";
    assert_eq!(session.evaluate(11, expr), Some(serde_json::json!(true)), "overlay scrollbars must reserve no layout gutter");
    shut(child, session);
}

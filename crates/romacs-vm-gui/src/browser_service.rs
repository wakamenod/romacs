//! The session's side of its web pages: the `BrowserHost` the VM talks to.
//!
//! One helper process (`romacs-browser`) hosts every page. The first `open`
//! (and the first after the helper died) asks the service thread to start
//! one (`browser_start.rs`) and returns at once: requests wait in order in
//! the link (`browser_link.rs`) until the helper is ready, then go out,
//! and a start that fails ends every waiting page with a `start-failed`
//! event. A reader thread applies the helper's pushes to the mirror
//! (`browser_mirror.rs`), wakes a waiting call's descriptor, and wakes the
//! session's wait when page events queue, setting the flag the idle round
//! reads (`romacs_vm::BrowserHost::pending_flag`). When the helper ends,
//! every page is dead and every waiting call fails.
//!
//! The service thread spawns every helper, and ends every one the session
//! lets go of: the evaluator's thread never waits on a helper. It lives as
//! long as the service, which the helper's parent-death signal needs: it
//! follows the thread that spawned it, not the process.
//!
//! A page's decision (a helper runs, starts, or must), its entry in the
//! mirror and its first request are one step under the link's lock, then
//! the mirror's: a helper's reader that ends meanwhile sees a generation
//! that is no longer its own, and leaves the page alone.

use std::cell::RefCell;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use romacs_browser_proto::{self as proto, Request, Viewport};
use romacs_record::{Decoder, channel};
use romacs_vm::{BrowserEvent, BrowserGo, BrowserHost, BrowserKey, BrowserOpen, BrowserPageState, BrowserStatus, BrowserTicket};

use crate::browser_link::{self, Link, Owned, Retired, lock, wire};
pub use crate::browser_link::Shutdown;
use crate::browser_log::{self, BrowserLog};
use crate::browser_mirror::Mirror;
use crate::browser_start::{self, Framed, Helper, Start};

/// What the reader thread and the session share.
struct Shared {
    mirror: Mutex<Mirror>,
    pending: Arc<AtomicBool>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn mirror(&self) -> MutexGuard<'_, Mirror> { self.mirror.lock().unwrap_or_else(std::sync::PoisonError::into_inner) }

    /// Publish whether events wait, and wake the session's wait if they do.
    fn publish(&self, mirror: &Mirror) {
        let pending = mirror.pending();
        self.pending.store(pending, Ordering::Release);
        if pending { (self.wake)(); }
    }
}

/// A descriptor its waiter blocks on, and the mirror's copy that wakes it.
fn eventfd() -> Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd), String> {
    let ours = romacs_vm::host::eventfd().map_err(|e| e.to_string())?;
    let theirs = ours.try_clone().map_err(|e| e.to_string())?;
    Ok((ours, theirs))
}

/// The service thread's work, done in order.
enum Job {
    /// End a helper the session let go of.
    End(Retired),
    /// Start a helper for the open that asked, serving the mirror's
    /// GENERATION.
    Start { open: BrowserOpen, generation: u64 },
}

/// The display a GUI session's helper paints for.
pub trait Frames: Send + Sync {
    /// The renderer's DRM render node and the (fourcc, modifier) pairs it
    /// imports; None while it has no device that imports DMA-BUFs.
    fn display(&self) -> Option<(u64, Vec<(u32, u64)>)>;
    /// Hand the display end of a helper's frame socket to the display,
    /// which reads the helper's paints from it.
    ///
    /// # Errors
    /// The display did not take it.
    fn attach(&self, stream: UnixStream) -> Result<(), String>;
}

/// The window's renderer: it imports the helper's frames and reads its
/// paints.
impl Frames for romacs_display_runtime::paint_host::PaintSender {
    fn display(&self) -> Option<(u64, Vec<(u32, u64)>)> { self.browser_display() }

    fn attach(&self, stream: UnixStream) -> Result<(), String> {
        self.reattach_external_frames(self.browser_stream(), stream)?.then_some(()).ok_or_else(|| "the display's channel is full".to_owned())
    }
}

/// Why a GUI session's helper runs headless, for `romacs-browser-status`.
const HEADLESS: &str = "The browser runs headless: the renderer has no device that imports its frames yet.";

/// Where the service's helpers run: the directory their staged runtimes
/// and temporary profiles go in, and the display they paint for, in a GUI
/// session.
#[derive(Clone)]
struct Place {
    root: PathBuf,
    frames: Option<Arc<dyn Frames>>,
    log: BrowserLog,
}

/// The session's pages, behind one helper.
pub struct Service {
    shared: Arc<Shared>,
    owned: Arc<Mutex<Owned>>,
    place: Place,
    /// The service thread's queue, once it runs.
    jobs: Option<Arc<Sender<Job>>>,
    next_page: u64,
    next_request: u64,
}

impl Service {
    /// A service with no helper yet, which wakes the session's wait with WAKE.
    #[must_use]
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let shared = Arc::new(Shared { mirror: Mutex::default(), pending: Arc::default(), wake });
        Self { shared, owned: Arc::default(), place: Place { root: runtime_root(), frames: None, log: BrowserLog::default_env() }, jobs: None, next_page: 0, next_request: 0 }
    }

    /// The service with its helpers painting for FRAMES.
    #[must_use]
    pub fn with_frames(mut self, frames: Arc<dyn Frames>) -> Self {
        self.place.frames = Some(frames);
        self
    }

    /// The handle that ends the helper where the session exits without
    /// dropping the service.
    #[must_use]
    pub fn shutdown_handle(&self) -> Shutdown { Shutdown(self.owned.clone()) }

    fn owned(&self) -> MutexGuard<'_, Owned> { lock(&self.owned) }

    /// Queue JOB for the service thread, starting the thread the first time.
    fn post(&mut self, job: Job) -> Result<(), String> {
        if self.jobs.is_none() {
            let (jobs, queue) = std::sync::mpsc::channel();
            let jobs = Arc::new(jobs);
            let enqueue = Arc::downgrade(&jobs);
            let (shared, owned, place) = (self.shared.clone(), self.owned.clone(), self.place.clone());
            std::thread::Builder::new().name("browser-service".into()).spawn(move || serve(&queue, &enqueue, &shared, &owned, &place))
                .map_err(|e| format!("No browser service thread: {e}"))?;
            self.jobs = Some(jobs);
        }
        let jobs = self.jobs.as_ref().ok_or("No browser service thread")?;
        jobs.send(job).map_err(|_| "The browser service thread ended".to_owned())
    }

    /// Hand RETIRED to the service thread to end, if there is anything.
    fn retire(&mut self, retired: Retired) {
        if !retired.is_empty() { let _ = self.post(Job::End(retired)); }
    }

    /// Send REQUEST to the helper, or queue it behind its start.
    fn send(&self, request: &Request) -> Result<(), String> {
        let wire = wire(request)?;
        let mut owned = self.owned();
        owned.enqueue(wire).map_err(|()| self.shared.mirror().gone.clone().unwrap_or_else(|| "The browser is not running".to_owned()))
    }

    /// Send the request MAKE gives for PAGE's load serial, a new one when it
    /// starts a load (LOADS). The serial is taken only once the request has
    /// passed the size check: one refused must leave the page settled, or
    /// a wait on it would never end. A serial's width is fixed, so the
    /// request with the current one is the size of the one sent.
    fn send_load(&self, page: u64, loads: bool, make: impl Fn(u32) -> Request) -> Result<(), String> {
        let current = self.shared.mirror().load_serial(page, false)?;
        wire(&make(current))?;
        let load = self.shared.mirror().load_serial(page, loads)?;
        self.send(&make(load))
    }

    /// PAGE, if it is one of this session's.
    fn page(&self, page: u64) -> Result<u64, String> { self.shared.mirror().state(page).map(|_| page) }

    /// Enter page PAGE for OPEN and queue its WIRE, as one step: on the
    /// running or starting helper, else on a new start, whose generation
    /// comes back with the helper it lets go of.
    fn enter(&self, page: u64, open: &BrowserOpen, wire: Vec<u8>) -> (Retired, Option<u64>) {
        let mut owned = self.owned();
        let mut mirror = self.shared.mirror();
        let serving = match owned.link { Link::Starting(_) => true, Link::Running(_) => mirror.gone.is_none(), Link::Idle => false };
        let (retired, generation) = if serving { (Retired::default(), None) } else {
            let retired = owned.let_go();
            (owned.link, owned.error) = (Link::Starting(Vec::new()), None);
            mirror.gone = None;
            mirror.generation += 1;
            let _ = owned.enqueue(popup_ids(mirror.generation));
            (retired, Some(mirror.generation))
        };
        mirror.open(page, &open.url);
        let _ = owned.enqueue(wire);
        (retired, generation)
    }
}

impl Drop for Service {
    fn drop(&mut self) { self.shutdown_handle().run(); }
}

/// The service thread: end and start helpers as the jobs say, until the
/// service is dropped.
fn serve(jobs: &Receiver<Job>, enqueue: &Weak<Sender<Job>>, shared: &Arc<Shared>, owned: &Arc<Mutex<Owned>>, place: &Place) {
    for job in jobs {
        match job {
            Job::End(retired) => { let _ = browser_link::end(retired, owned); }
            Job::Start { open, generation } => {
                let made = RefCell::new(Vec::new());
                let started = start(&open, shared, owned, generation, place, &made);
                settle(enqueue, shared, owned, generation, started, &made.into_inner());
            }
        }
    }
}

/// A ready helper for OPEN, from the first runtime that gives one, unless
/// the session gives up on start GENERATION first, staged and with any
/// temporary profile in PLACE: framed for its display when that imports,
/// else headless, saying why when there was a display. Each
/// temporary profile it makes is noted in MADE.
fn start(open: &BrowserOpen, shared: &Shared, owned: &Arc<Mutex<Owned>>, generation: u64, place: &Place,
         made: &RefCell<Vec<PathBuf>>) -> Result<Helper, String> {
    let helper = open.helper.clone().unwrap_or_else(default_helper);
    let frames = place.frames.as_deref();
    let temporary = || {
        let dir = temporary_profile(&place.root)?;
        lock(owned).temporary.push(dir.clone());
        made.borrow_mut().push(dir.clone());
        Ok(dir)
    };
    let profile = match &open.profile {
        Some(dir) => { std::fs::create_dir_all(dir).map_err(|e| format!("The browser profile {}: {e}", dir.display()))?; dir.clone() }
        None => temporary().map_err(|e| format!("No temporary browser profile: {e}"))?,
    };
    let waiting = |child: Option<&romacs_keeper::spawn::Child>| {
        let mut owned = lock(owned);
        if let Some((pid, pidfd)) = owned.waiting.take()
            && !browser_start::exits_within(&pidfd, Duration::ZERO)
        {
            owned.ending.push((pid, pidfd));
        }
        owned.waiting = child.and_then(|child| Some((child.pid, child.pidfd.try_clone().ok()?)));
    };
    let wanted = || matches!(lock(owned).link, Link::Starting(_)) && shared.mirror().generation == generation;
    let display = frames.and_then(Frames::display);
    let headless = frames.is_some() && display.is_none();
    let attach = |stream| frames.ok_or_else(|| "no display".to_owned())?.attach(stream);
    let painting = display.map(|(render_node, formats)| Framed { render_node, formats, attach: &attach });
    let mut helper = browser_start::start(&Start { cef_path: &open.cef_path, helper: &helper, profile: &profile, temporary_profile: open.profile.is_none(), switches: &open.switches,
                                                   stage_root: &place.root.join("stage"), temporary: &temporary, waiting: &waiting, wanted: &wanted,
                                                   framed: painting, log: &place.log })?;
    if headless {
        helper.headless = Some(HEADLESS.to_owned());
    }
    Ok(helper)
}

/// Settle the start of GENERATION: a ready helper takes the queued
/// requests, in order, and a reader; a failure ends the waiting pages. A
/// start the session no longer waits on (shut down, or started again) is
/// ended. The temporary profiles MADE that no running helper uses go: each
/// helper that used one has exited.
fn settle(enqueue: &Weak<Sender<Job>>, shared: &Arc<Shared>, owned: &Arc<Mutex<Owned>>, generation: u64, started: Result<Helper, String>, made: &[PathBuf]) {
    let kept = started.as_ref().ok().map(|helper| helper.profile.clone());
    let (running, exited, failure) = match started.map(|helper| connect(enqueue, shared, owned, generation, helper, made)) {
        Ok(Ok((running, exited))) => (running, exited, None),
        Ok(Err((exited, error))) => (false, exited, Some(error)),
        Err(error) => {
            let mut link = lock(owned);
            link.ending.retain(|(_, pidfd)| !browser_start::exits_within(pidfd, Duration::ZERO));
            (false, link.ending.is_empty(), Some(error))
        }
    };
    if let Some(error) = failure { fail_start(shared, owned, generation, &error); }
    if exited {
        for dir in made.iter().filter(|dir| !running || Some(*dir) != kept.as_ref()) { browser_link::remove_profile(owned, dir); }
    }
}

/// The start of GENERATION failed with ERROR, if the session still waits
/// on it: the link is idle with the error, and every waiting page ends
/// with a `start-failed` event.
fn fail_start(shared: &Shared, owned: &Mutex<Owned>, generation: u64, error: &str) {
    let mut link = lock(owned);
    let mut mirror = shared.mirror();
    if mirror.generation == generation && matches!(link.link, Link::Starting(_)) {
        (link.link, link.error) = (Link::Idle, Some(error.to_owned()));
        mirror.fail_start(error);
        shared.publish(&mirror);
    }
}

/// Move HELPER's child into `ending` under LOCK, end it outside LOCK, and
/// return whether its exit was observed.
fn end_unwanted(owned: &Mutex<Owned>, mut link: MutexGuard<'_, Owned>, helper: &Helper) -> bool {
    link.waiting = None;
    if let Ok(pidfd) = helper.child.pidfd.try_clone() {
        link.ending.push((helper.child.pid, pidfd));
    }
    drop(link);
    let status = browser_start::end(&helper.child, Duration::from_secs(1));
    let _ = helper.stderr_done.recv_timeout(Duration::from_millis(200));
    let (paints, paints_dropped) = romacs_display_runtime::browser_paint_counts();
    helper.log.write("exit", &format!("pid={} {} paints={paints} paints_dropped={paints_dropped}", helper.child.pid, browser_log::format_status(status)));
    let exited = status.is_some();
    if exited {
        lock(owned).ending.retain(|(pid, _)| *pid != helper.child.pid);
    }
    exited
}

/// HELPER, ready, as the running helper of GENERATION, if the session
/// still waits on it (`Ok((true, true))`); else it is ended here
/// (`Ok((false, exited))`). `waiting` stays set until this lock handoff
/// completes so a concurrent shutdown never misses the child.
fn connect(enqueue: &Weak<Sender<Job>>, shared: &Arc<Shared>, owned: &Arc<Mutex<Owned>>, generation: u64, mut helper: Helper, made: &[PathBuf]) -> Result<(bool, bool), (bool, String)> {
    let mut link = lock(owned);
    if shared.mirror().generation != generation || !matches!(link.link, Link::Starting(_)) {
        let exited = end_unwanted(owned, link, &helper);
        return Ok((false, exited));
    }
    let decoder = std::mem::take(&mut helper.decoder);
    let reader = helper.stream.try_clone().map_err(|e| e.to_string());
    let Link::Starting(queued) = std::mem::take(&mut link.link) else { return Ok((false, true)) };
    let temporary = made.contains(&helper.profile);
    // The reader runs before the queue goes out: the helper answers as it
    // reads, and blocks once nobody reads it.
    let connected = match reader.and_then(|reader| listen(reader, decoder, enqueue.clone(), shared.clone(), owned.clone(), generation)) {
        Ok(()) => browser_link::connect(helper, queued, temporary),
        Err(error) => Err(Box::new((helper, error))),
    };
    match connected {
        Ok(connection) => {
            link.link = Link::Running(connection);
            link.waiting = None;
            Ok((true, true))
        }
        Err(failed) => {
            let (helper, error) = *failed;
            link.link = Link::Starting(Vec::new());
            let exited = end_unwanted(owned, link, &helper);
            Err((exited, error))
        }
    }
}

/// `romacs-browser` beside the running executable.
fn default_helper() -> PathBuf { std::env::current_exe().map_or_else(|_| PathBuf::from(proto::stage::HELPER), |exe| helper_beside(&exe)) }

/// `romacs-browser` beside the executable EXE. On macOS EXE is taken by its
/// true name, as the runtime tree is (`romacs_vm::host::runtime_root`):
/// macOS names a process by the link it was started through, where Linux's
/// `/proc/self/exe` names the file, and the links to the app's executable
/// (its `Resources/bin`, `~/.local/bin`) have no helper beside them; the
/// helper is in the app's `Contents/MacOS` (`tools/make-macos-app`).
fn helper_beside(exe: &Path) -> PathBuf {
    let canonical = if cfg!(target_os = "macos") { std::fs::canonicalize(exe).ok() } else { None };
    canonical.as_deref().unwrap_or(exe).parent().unwrap_or(Path::new("")).join(proto::stage::HELPER)
}

/// The session's browser files that live as long as it: under the user's
/// runtime directory, else the temporary one.
fn runtime_root() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from).join("romacs/browser")
}

/// A fresh, private profile directory under ROOT, removed at shutdown:
/// made here, never one that was already there.
fn temporary_profile(root: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = root.join("profiles");
    std::fs::DirBuilder::new().mode(0o700).recursive(true).create(&parent)?;
    loop {
        let name = format!("romacs-browser-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let dir = parent.join(name);
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            made => return made.map(|()| dir),
        }
    }
}

/// Apply the helper's pushes on STREAM (DECODER holding what came after
/// its `Ready`) until it ends; then every page is dead. GENERATION is the
/// helper's: once another has started, this one's ending changes nothing.
fn listen(stream: UnixStream, mut decoder: Decoder, enqueue: Weak<Sender<Job>>, shared: Arc<Shared>, owned: Arc<Mutex<Owned>>, generation: u64) -> Result<(), String> {
    std::thread::Builder::new().name("browser-mirror".into()).spawn(move || {
        let mut buffer = vec![0_u8; 1 << 16];
        'read: loop {
            while let Ok(popped) = decoder.pop() {
                let Some(record) = popped else { break };
                let Ok(Some(push)) = proto::Push::decode(record.kind, &record.payload) else { continue };
                let mut mirror = shared.mirror();
                if mirror.generation != generation { break 'read; }
                mirror.apply(push);
                shared.publish(&mirror);
            }
            match channel::receive(&stream, &mut buffer, &mut Vec::new()) {
                Ok(count @ 1..) => decoder.push(&buffer[..count]),
                _ => break 'read,
            }
        }
        let fallback = retire_on_eof(&enqueue, &shared, &owned, generation);
        if let Some(retired) = fallback {
            let _ = browser_link::end(retired, &owned);
        }
    }).map(drop).map_err(|e| e.to_string())
}

/// Mark pages dead when GENERATION's helper socket closes, enqueueing
/// `Job::End` ahead of any subsequent `open()`, or returning the retired
/// connection to end here if the service thread is gone.
fn retire_on_eof(enqueue: &Weak<Sender<Job>>, shared: &Shared, owned: &Mutex<Owned>, generation: u64) -> Option<Retired> {
    let mut link = lock(owned);
    let mut mirror = shared.mirror();
    if mirror.generation != generation {
        return None;
    }
    mirror.die();
    let retired = matches!(link.link, Link::Running(_)).then(|| link.let_go());
    let fallback = retired.and_then(|item| match enqueue.upgrade() {
        Some(tx) => tx.send(Job::End(item)).err().map(|err| match err.0 {
            Job::End(left) => left,
            Job::Start { .. } => Retired::default(),
        }),
        None => Some(item),
    });
    shared.publish(&mirror);
    fallback
}

fn viewport(width: u32, height: u32, scale: f32) -> Viewport { Viewport { width, height, scale } }

/// The first request to the helper of start GENERATION: the base its
/// popups' ids count from, its own, so a page of an earlier helper (a
/// buffer's, until Lisp hears it died) never shares an id with one of its.
fn popup_ids(generation: u64) -> Vec<u8> {
    wire(&Request::PopupIds { base: proto::POPUP_BASE.saturating_mul(generation) }).unwrap_or_default()
}

impl BrowserHost for Service {
    fn open(&mut self, open: &BrowserOpen) -> Result<u64, String> {
        let page = self.next_page + 1;
        let request = Request::Open { page, url: open.url.clone(), viewport: viewport(open.width, open.height, open.scale),
                                      hidden: open.hidden, load: crate::browser_mirror::FIRST_LOAD };
        let wire = wire(&request)?;
        self.next_page = page;
        let (retired, generation) = self.enter(page, open, wire);
        self.retire(retired);
        if let Some(generation) = generation && let Err(error) = self.post(Job::Start { open: open.clone(), generation }) {
            fail_start(&self.shared, &self.owned, generation, &error);
        }
        Ok(page)
    }

    fn navigate(&mut self, page: u64, url: &str) -> Result<(), String> {
        self.send_load(page, true, |load| Request::Navigate { page, url: url.to_owned(), load })
    }

    fn go(&mut self, page: u64, go: BrowserGo) -> Result<(), String> {
        let go = match go { BrowserGo::Back => proto::Go::Back, BrowserGo::Forward => proto::Go::Forward,
                            BrowserGo::Reload => proto::Go::Reload, BrowserGo::Stop => proto::Go::Stop };
        let state = self.shared.mirror().state(page)?;
        // A move the history allows starts a load; a stop starts none.
        let loads = match go { proto::Go::Back => state.can_go_back, proto::Go::Forward => state.can_go_forward, proto::Go::Reload => true, proto::Go::Stop => false };
        self.send_load(page, loads, |load| Request::Go { page, go, load })
    }

    fn resize(&mut self, page: u64, width: u32, height: u32, scale: f32) -> Result<(), String> {
        self.send(&Request::Resize { page: self.page(page)?, viewport: viewport(width, height, scale) })
    }

    fn set_hidden(&mut self, page: u64, hidden: bool) -> Result<(), String> { self.send(&Request::Hidden { page: self.page(page)?, hidden }) }

    fn focus(&mut self, page: u64, focused: bool) -> Result<(), String> { self.send(&Request::Focus { page: self.page(page)?, focused }) }

    fn key(&mut self, page: u64, key: &BrowserKey) -> Result<(), String> {
        let mods = [(key.shift, proto::modifier::SHIFT), (key.control, proto::modifier::CONTROL), (key.alt, proto::modifier::ALT)]
            .into_iter().filter(|(on, _)| *on).fold(0, |mods, (_, bit)| mods | bit);
        self.send(&Request::Key { page: self.page(page)?, key: key.code, mods, text: key.text.clone(), commands: key.commands.clone() })
    }

    fn text(&mut self, page: u64, text: &str) -> Result<(), String> { self.send(&Request::Text { page: self.page(page)?, text: text.to_owned() }) }

    fn ime(&mut self, page: u64, ime: &romacs_vm::BrowserIme) -> Result<(), String> {
        let ime = match ime {
            romacs_vm::BrowserIme::Compose { text, start, end } => romacs_browser_proto::Ime::Compose { text: text.clone(), start: *start, end: *end },
            romacs_vm::BrowserIme::Commit(text) => romacs_browser_proto::Ime::Commit { text: text.clone() },
            romacs_vm::BrowserIme::Finish => romacs_browser_proto::Ime::Finish,
            romacs_vm::BrowserIme::Cancel => romacs_browser_proto::Ime::Cancel,
        };
        self.send(&Request::Ime { page: self.page(page)?, ime })
    }

    fn mouse(&mut self, page: u64, mouse: &romacs_vm::BrowserMouse) -> Result<(), String> {
        self.send(&crate::browser_mouse::request(self.page(page)?, mouse))
    }

    fn close(&mut self, page: u64) -> Result<(), String> {
        let mut mirror = self.shared.mirror();
        if mirror.close_orphan(page)? {
            self.shared.publish(&mirror);
            return Ok(());
        }
        drop(mirror);
        self.send(&Request::Close { page })
    }

    fn page_state(&mut self, page: u64) -> Result<BrowserPageState, String> { self.shared.mirror().state(page) }

    fn settled(&mut self, page: u64) -> Result<bool, String> { self.shared.mirror().settled(page) }

    fn call(&mut self, page: u64, method: &str, params: &str) -> Result<BrowserTicket, String> {
        self.page(page)?;
        let (ready, theirs) = eventfd()?;
        let id = self.next_request + 1;
        self.next_request = id;
        let request = Request::Call { page, request: id, method: method.to_owned(), params: params.to_owned() };
        wire(&request)?;
        self.shared.mirror().expect_reply(id, page, theirs)?;
        if let Err(error) = self.send(&request) {
            self.shared.mirror().cancel(id);
            return Err(error);
        }
        Ok(BrowserTicket { id, ready })
    }

    fn take_reply(&mut self, id: u64) -> Option<Result<String, String>> { self.shared.mirror().take_reply(id) }

    fn cancel(&mut self, id: u64) { self.shared.mirror().cancel(id); }

    /// Answer prompt PROMPT, the session's id, as the helper's own: a prompt
    /// of a helper that ended is no longer waiting.
    fn answer(&mut self, prompt: u64, ok: bool, values: &[String]) -> Result<(), String> {
        let mut request = Request::PromptReply { prompt: 0, ok, values: values.to_vec() };
        wire(&request)?;
        if let Request::PromptReply { prompt: theirs, .. } = &mut request {
            *theirs = self.shared.mirror().answered(prompt)?;
        }
        self.send(&request)
    }

    fn download(&mut self, download: u64, action: romacs_vm::BrowserDownloadAction) -> Result<(), String> {
        let download = self.shared.mirror().their_download(download)?;
        let action = match action {
            romacs_vm::BrowserDownloadAction::Cancel => proto::DownloadAction::Cancel,
            romacs_vm::BrowserDownloadAction::Pause => proto::DownloadAction::Pause,
            romacs_vm::BrowserDownloadAction::Resume => proto::DownloadAction::Resume,
        };
        self.send(&Request::Download { download, action })
    }

    fn watch(&mut self, page: u64) -> Result<BrowserTicket, String> {
        let (ready, theirs) = eventfd()?;
        let id = self.next_request + 1;
        self.next_request = id;
        self.shared.mirror().watch(id, page, theirs);
        Ok(BrowserTicket { id, ready })
    }

    fn unwatch(&mut self, id: u64) { self.shared.mirror().unwatch(id); }

    fn take_events(&mut self) -> Vec<BrowserEvent> {
        let mut mirror = self.shared.mirror();
        let events = mirror.take_events();
        self.shared.publish(&mirror);
        events
    }

    fn status(&mut self) -> BrowserStatus {
        let (gone, (pages, _, _)) = { let mirror = self.shared.mirror(); (mirror.gone.is_some(), mirror.sizes()) };
        let owned = self.owned();
        let running = match &owned.link { Link::Running(connection) if !gone => Some(connection), _ => None };
        let (paints, paints_dropped) = romacs_display_runtime::browser_paint_counts();
        BrowserStatus { pages, paints, paints_dropped, running: running.is_some(), starting: matches!(owned.link, Link::Starting(_)),
                        cef_dir: running.map(|c| c.cef_dir.display().to_string()), cef_version: running.map(|c| c.cef_version.clone()),
                        note: running.and_then(|c| c.note.clone()), headless: running.and_then(|c| c.headless.clone()),
                        error: owned.error.clone() }
    }

    /// Return a usable CEF library directory in DIRS without blocking the
    /// evaluator on repeated filesystem stats: if a live helper already runs
    /// from one of DIRS, return its directory with zero syscalls; otherwise
    /// probe off the evaluator thread with a 500 ms bound so a hung mount
    /// cannot stall the main VM.
    fn cef_runtime(&mut self, dirs: &[PathBuf]) -> Option<PathBuf> {
        if dirs.is_empty() {
            return None;
        }
        let gone = self.shared.mirror().gone.is_some();
        if !gone && let Link::Running(connection) = &self.owned().link
            && dirs.iter().any(|dir| dir == &connection.cef_dir || dir.join("Release") == connection.cef_dir)
        {
            return Some(connection.cef_dir.clone());
        }
        let dirs = dirs.to_vec();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let spawned = std::thread::Builder::new().name("browser-cef-probe".into()).spawn(move || {
            let found = proto::stage::find(&dirs).first().map(|runtime| runtime.library_dir().to_path_buf());
            let _ = tx.send(found);
        });
        if spawned.is_err() {
            return None;
        }
        rx.recv_timeout(Duration::from_millis(500)).ok().flatten()
    }

    fn shutdown(&mut self) {
        let retired = {
            let mut owned = self.owned();
            let mut mirror = self.shared.mirror();
            let retired = owned.let_go();
            mirror.die();
            // The old reader's end changes nothing now.
            mirror.generation += 1;
            self.shared.publish(&mirror);
            retired
        };
        self.retire(retired);
    }

    fn pending_flag(&mut self) -> Arc<AtomicBool> { self.shared.pending.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use romacs_vm::BrowserEventKind;
    use std::time::Instant;
    mod turns;
    fn open() -> BrowserOpen {
        BrowserOpen { url: "about:blank".into(), width: 8, height: 8, scale: 1.0, hidden: false, cef_path: vec![], profile: None, helper: None, switches: vec![] }
    }

    /// The helper is beside the executable a link names on macOS, where
    /// a process is named by the link; beside the link elsewhere, where the
    /// kernel names the file.
    #[test]
    fn the_helper_is_beside_the_executable_a_link_names() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let root = std::fs::canonicalize(dir.path()).expect("its true name");
        let (code, bin) = (root.join("Romacs.app/Contents/MacOS"), root.join("Romacs.app/Contents/Resources/bin"));
        std::fs::create_dir_all(&code).and_then(|()| std::fs::create_dir_all(&bin)).expect("the bundle's directories");
        std::fs::write(code.join("romacs-vm-gui"), b"").expect("the executable");
        std::os::unix::fs::symlink("../../MacOS/romacs-vm-gui", bin.join("romacs-vm-gui")).expect("the bundle's link");
        std::os::unix::fs::symlink(bin.join("romacs-vm-gui"), root.join("romacs-vm-gui")).expect("a link on PATH");
        assert_eq!(super::helper_beside(&code.join("romacs-vm-gui")), code.join("romacs-browser"));
        for link in [bin.join("romacs-vm-gui"), root.join("romacs-vm-gui")] {
            let expected = if cfg!(target_os = "macos") { code.join("romacs-browser") } else { link.with_file_name("romacs-browser") };
            assert_eq!(super::helper_beside(&link), expected, "started through {}", link.display());
        }
    }

    /// A start the service thread cannot take fails as a start does: the
    /// page ends with `start-failed`, and the link is idle again, with the
    /// error, so the next open starts afresh.
    #[test]
    fn a_start_the_service_cannot_take_fails_the_start() {
        let mut service = Service::new(Arc::new(|| {}));
        let (jobs, queue) = std::sync::mpsc::channel();
        drop(queue);
        service.jobs = Some(Arc::new(jobs));
        let page = service.open(&open()).expect("the open returns");
        let events = service.take_events();
        assert!(events.iter().any(|event| event.page == page && event.kind == BrowserEventKind::StartFailed), "{events:?}");
        let status = service.status();
        assert!(!status.starting && !status.running, "{status:?}");
        assert_eq!(status.error.as_deref(), Some("The browser service thread ended"));
        assert!(matches!(service.owned().link, Link::Idle));
    }

    /// The stand-in helper of romacs-browser-tests.el, which needs no CEF.
    const STUB: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../test/romacs/lisp/romacs-browser-resources/stub-helper.py");

    /// A display with DISPLAY, which keeps the line each frame socket it
    /// is handed carries: the stub writes there the display it was told.
    struct Display {
        display: Option<(u64, Vec<(u32, u64)>)>,
        seen: Mutex<Vec<String>>,
    }

    impl Frames for Display {
        fn display(&self) -> Option<(u64, Vec<(u32, u64)>)> { self.display.clone() }

        fn attach(&self, stream: UnixStream) -> Result<(), String> {
            use std::io::BufRead;
            stream.set_read_timeout(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;
            let mut line = String::new();
            std::io::BufReader::new(stream).read_line(&mut line).map_err(|e| e.to_string())?;
            self.seen.lock().expect("the lines").push(line.trim_end().to_owned());
            Ok(())
        }
    }

    /// A private directory for test NAME, with a directory in it that looks
    /// like a CEF runtime to the stub: (it, the runtime).
    fn scratch(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("romacs-browser-service-{}-{name}", std::process::id()));
        let cef = dir.join("cef");
        let files: &[&str] = if cfg!(target_os = "macos") { &["Resources/icudtl.dat"] } else { &["libcef.so", "icudtl.dat"] };
        for file in files.iter().map(|file| marks(&cef).join(file)) {
            std::fs::create_dir_all(file.parent().expect("a file's directory")).expect("the runtime's directory");
            std::fs::write(file, "").expect("the runtime's file");
        }
        (dir, cef)
    }

    /// Where the runtime CEF keeps its files, which the stub reads its
    /// marks from once staged: CEF itself, on macOS its framework.
    fn marks(cef: &Path) -> PathBuf {
        if cfg!(target_os = "macos") { cef.join(romacs_browser_proto::stage::FRAMEWORK) } else { cef.to_path_buf() }
    }

    /// A service whose helpers stage under DIR, painting for FRAMES.
    fn service(dir: &Path, frames: Option<Arc<dyn Frames>>) -> Service {
        let mut service = Service::new(Arc::new(|| {}));
        service.place = Place { root: dir.join("run"), frames, log: BrowserLog::at(dir.join("browser.log")) };
        service
    }

    /// SERVICE's status once a start on the stub has settled.
    fn started(service: &mut Service, cef: &Path) -> BrowserStatus {
        service.open(&BrowserOpen { cef_path: vec![cef.to_path_buf()], helper: Some(STUB.into()), ..open() }).expect("the open returns");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let status = service.status();
            if !status.starting || Instant::now() > deadline { return status; }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A GUI session's helper starts framed: it is told the display first,
    /// and its frame socket's other end is handed to the display; a start
    /// after a shutdown hands over a new one.
    #[test]
    fn a_gui_start_tells_the_helper_its_display_and_hands_over_its_frames() {
        let (dir, cef) = scratch("framed");
        let display = Arc::new(Display { display: Some((0xe280, vec![(0x3432_5241, 0), (0x3432_5241, 0x0100_0000_0000_0001)])), seen: Mutex::default() });
        let mut service = service(&dir, Some(display.clone()));
        for _ in 0..2 {
            let status = started(&mut service, &cef);
            assert!(status.running && status.note.is_none() && status.cef_version.as_deref().is_some_and(|v| v.starts_with("0.0.0+stub-framed ")), "{status:?}");
            service.shutdown();
        }
        let line = "display 57984 0x34325241:0x0 0x34325241:0x100000000000001";
        assert_eq!(*display.seen.lock().expect("the lines"), [line, line]);
        drop(service);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The display side of a window, as the render thread runs it: its
    /// import thread reads each frame socket handed over. DMA-BUF frames,
    /// and so the import thread, are Linux's.
    #[cfg(target_os = "linux")]
    struct Importing(romacs_display_runtime::browser_testing::Import);

    #[cfg(target_os = "linux")]
    impl Frames for Importing {
        fn display(&self) -> Option<(u64, Vec<(u32, u64)>)> { Some(self.0.display()) }

        fn attach(&self, stream: UnixStream) -> Result<(), String> {
            self.0.attach(stream);
            Ok(())
        }
    }

    /// Run the test NAME again as a child whose environment names no
    /// display: the helper inherits this process's, and a test's must never
    /// reach the session's display. True in the child.
    #[cfg(target_os = "linux")]
    fn in_child_without_a_display(name: &str) -> bool {
        const CHILD: &str = "ROMACS_BROWSER_SERVICE_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() { return true; }
        let exe = std::env::current_exe().expect("the test binary");
        let mut command = std::process::Command::new(exe);
        command.args(["--exact", &format!("browser_service::tests::{name}"), "--nocapture", "--test-threads=1"]).env(CHILD, "1");
        for variable in ["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "XDG_SESSION_TYPE"] { command.env_remove(variable); }
        let output = command.output().expect("the child ran");
        // Straight to stderr, which the harness does not capture: a skip
        // must never read as a pass of the body.
        let _ = std::io::Write::write_all(&mut std::io::stderr(), &output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "the child failed: {}\n{stdout}", output.status);
        assert!(stdout.contains("test result: ok. 1 passed"), "the child ran no test: {stdout}");
        false
    }

    /// The real helper, started by the service for a window, paints a page
    /// into the display's import thread: a paint of the page the service
    /// opened lands in the surface it is bound to. Skipped, saying so,
    /// without a CEF at /usr/lib/cef, the helper built beside this test
    /// (`cargo build -p romacs-browser`, or `ROMACS_BROWSER_HELPER`), or a GPU
    /// that imports DMA-BUFs, which only Linux has.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_window_helper_paints_its_page_into_the_import_thread() {
        use romacs_display_runtime::browser_testing::{Import, helper_binary};
        use std::io::Write;
        if !in_child_without_a_display("a_window_helper_paints_its_page_into_the_import_thread") { return; }
        let skip = |why: &str| drop(writeln!(std::io::stderr(), "skipped: {why}"));
        let cef = PathBuf::from("/usr/lib/cef");
        if romacs_browser_proto::stage::Runtime::at(&cef).is_none() { return skip("no CEF at /usr/lib/cef"); }
        let Some(helper) = helper_binary() else { return skip("no romacs-browser helper beside the test") };
        let Some(import) = Import::new() else { return skip("no GPU that imports DMA-BUFs") };
        let (dir, _) = scratch("real");
        let page_file = dir.join("page.html");
        std::fs::write(&page_file, "<!doctype html><title>Page</title><body style=background:#204080>").expect("the page");
        let importing = Arc::new(Importing(import));
        let mut service = service(&dir, Some(importing.clone()));
        let open = BrowserOpen { url: format!("file://{}", page_file.display()), width: 320, height: 200, cef_path: vec![cef], helper: Some(helper),
                                 profile: Some(dir.join("profile")), ..open() };
        let page = service.open(&open).expect("the open returns");
        importing.0.bind(page, 7);
        let deadline = Instant::now() + Duration::from_mins(1);
        let landed = loop {
            if importing.0.take_installs().contains(&(page, 7)) { break true; }
            if Instant::now() > deadline { break false; }
            std::thread::sleep(Duration::from_millis(10));
        };
        let status = service.status();
        service.shutdown();
        drop(service);
        let _ = std::fs::remove_dir_all(dir);
        assert!(status.running && status.note.is_none(), "{status:?}");
        assert!(landed, "no paint of page {page} was imported within a minute: {status:?}");
    }

    /// A GUI session whose renderer cannot import yet starts its helper
    /// headless and says why; a batch session's starts headless and says
    /// nothing.
    #[test]
    fn a_start_with_no_display_that_imports_is_headless() {
        let (dir, cef) = scratch("headless");
        let display = Arc::new(Display { display: None, seen: Mutex::default() });
        let mut gui = service(&dir, Some(display.clone()));
        let status = started(&mut gui, &cef);
        assert!(status.running && status.headless.as_deref() == Some(HEADLESS) && status.note.is_none() && status.cef_version.as_deref().is_some_and(|v| v.starts_with("0.0.0+stub ")), "{status:?}");
        assert!(display.seen.lock().expect("the lines").is_empty());
        drop(gui);
        let mut batch = service(&dir, None);
        let status = started(&mut batch, &cef);
        assert!(status.running && status.note.is_none() && status.headless.is_none() && status.cef_version.as_deref().is_some_and(|v| v.starts_with("0.0.0+stub ")), "{status:?}");
        drop(batch);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `cef_runtime` returns the running helper's directory with zero
    /// filesystem stats (even after the directory is deleted from disk), and
    /// probes off-thread for non-running paths (returning None for empty dirs).
    #[test]
    fn cef_runtime_fast_paths_running_helper_and_probes_off_thread() {
        let (dir, cef) = scratch("cef-probe");
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).expect("empty");
        let mut svc = service(&dir, None);
        assert_eq!(svc.cef_runtime(&[]), None);
        assert_eq!(svc.cef_runtime(&[empty]), None);
        assert_eq!(svc.cef_runtime(std::slice::from_ref(&cef)), Some(cef.clone()));
        let status = started(&mut svc, &cef);
        assert!(status.running, "{status:?}");
        // Remove CEF dir from disk: fast-path must still return it without statting.
        std::fs::remove_dir_all(&cef).expect("remove cef");
        assert_eq!(svc.cef_runtime(std::slice::from_ref(&cef)), Some(cef));
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Shutting down during the ready handoff kills and waits on the starting
    /// child and removes its temporary profile only once it has exited.
    #[test]
    fn shutdown_during_start_handoff_tracks_and_ends_the_child() {
        let (dir, cef) = scratch("handoff");
        std::fs::write(marks(&cef).join("STUB-SLOW"), b"").expect("slow marker");
        let mut svc = service(&dir, None);
        let open = BrowserOpen { url: "about:blank".into(), cef_path: vec![cef], helper: Some(STUB.into()), profile: None, ..open() };
        let _page = svc.open(&open).expect("open");
        let deadline = Instant::now() + Duration::from_secs(5);
        while lock(&svc.owned).waiting.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(lock(&svc.owned).waiting.is_some(), "child tracked in waiting");
        svc.shutdown_handle().run();
        assert!(lock(&svc.owned).waiting.is_none());
        assert!(lock(&svc.owned).temporary.is_empty(), "temporary profile cleaned after confirmed exit");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Two-step shutdown during startup: explicit `shutdown()` retires
    /// `waiting` into `ending`, and an immediate final `Shutdown::run()` still
    /// observes child exit before cleaning temporary profiles.
    #[test]
    fn explicit_shutdown_during_startup_then_final_exit_cleans_after_exit() {
        let (dir, cef) = scratch("explicit-startup");
        std::fs::write(marks(&cef).join("STUB-SLOW"), b"").expect("slow marker");
        let mut svc = service(&dir, None);
        let open = BrowserOpen { url: "about:blank".into(), cef_path: vec![cef], helper: Some(STUB.into()), profile: None, ..open() };
        let _page = svc.open(&open).expect("open");
        let deadline = Instant::now() + Duration::from_secs(5);
        while lock(&svc.owned).waiting.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(lock(&svc.owned).waiting.is_some(), "child tracked in waiting");
        let temp_dirs = lock(&svc.owned).temporary.clone();
        assert!(!temp_dirs.is_empty(), "temporary profile recorded");
        svc.shutdown();
        svc.shutdown_handle().run();
        assert!(lock(&svc.owned).waiting.is_none());
        assert!(lock(&svc.owned).ending.is_empty());
        assert!(lock(&svc.owned).temporary.is_empty());
        for temp in temp_dirs {
            assert!(!temp.exists(), "temporary profile {} removed after confirmed exit", temp.display());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Helper launch, live stderr output during its run, and terminating signal
    /// exit with paint totals are all recorded to the browser diagnostic log.
    #[test]
    fn helper_launch_live_stderr_and_signal_exit_are_logged() {
        let (dir, cef) = scratch("diag-log");
        let mut svc = service(&dir, None);
        let log_path = svc.place.log.path().to_path_buf();
        let status = started(&mut svc, &cef);
        assert!(status.running, "{status:?}");
        // Ask the stub to print a live stderr line, then kill it with SIGTERM.
        let _ = svc.call(1, "Stub.stderr", "live-diagnostic-marker");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if std::fs::read_to_string(&log_path).is_ok_and(|s| s.contains("live-diagnostic-marker")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = svc.call(1, "Stub.sigterm", "{}");
        let deadline = Instant::now() + Duration::from_secs(5);
        let content = loop {
            let text = std::fs::read_to_string(&log_path).unwrap_or_default();
            if text.contains("[exit]") || Instant::now() >= deadline {
                break text;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
        assert!(content.contains("[start] launch pid="), "{content}");
        assert!(content.contains("mode=headless"), "{content}");
        assert!(content.contains("[helper:"), "{content}");
        assert!(content.contains("live-diagnostic-marker"), "{content}");
        assert!(content.contains("[exit] pid="), "{content}");
        assert!(content.contains("signal=15 (SIGTERM)"), "{content}");
        assert!(content.contains("paints="), "{content}");
        assert!(content.contains("paints_dropped="), "{content}");
    }

    /// Call METHOD with PARAMS on PAGE of SERVICE and its answer, within 10 s.
    fn answered(service: &mut Service, page: u64, method: &str, params: &str) -> Result<String, String> {
        let ticket = service.call(page, method, params)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(answer) = service.take_reply(ticket.id) { return answer; }
            if Instant::now() > deadline { return Err(format!("no answer to {method}")); }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// SERVICE's events until one FOUND accepts, within 10 s: all of them.
    fn events_until(service: &mut Service, found: impl Fn(&BrowserEvent) -> bool) -> Vec<BrowserEvent> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        while !seen.iter().any(&found) && Instant::now() < deadline {
            seen.extend(service.take_events());
            std::thread::sleep(Duration::from_millis(10));
        }
        seen
    }

    /// A page's popup, on the stand-in helper: the opener hears it, the
    /// session drives it as a page it opened under the helper's id, and
    /// its `window.close()` closes it alone.
    #[test]
    fn a_popup_is_a_page_of_the_session() {
        let (dir, cef) = scratch("popup");
        let mut svc = service(&dir, None);
        assert!(started(&mut svc, &cef).running);
        let popup = proto::POPUP_BASE + 1;
        assert_eq!(answered(&mut svc, 1, "Stub.popup", r#"{"url":"file:///p.html"}"#), Ok(format!("{{\"page\":{popup}}}")));
        let events = events_until(&mut svc, |event| event.kind == BrowserEventKind::Popup);
        let opened = events.iter().find(|event| event.kind == BrowserEventKind::Popup).expect("the popup event");
        assert_eq!(opened.page, 1);
        assert!(opened.fields.contains(&(":popup-page", romacs_vm::BrowserField::Int(4_294_967_297))), "{opened:?}");
        assert!(svc.settled(popup).is_ok());
        svc.resize(popup, 640, 480, 1.0).expect("a popup resizes as any page");
        svc.navigate(popup, "file:///q.html").expect("and navigates");
        assert_eq!(answered(&mut svc, popup, "Stub.close-self", "{}"), Ok("{}".into()));
        let events = events_until(&mut svc, |event| event.page == popup && event.kind == BrowserEventKind::Closed);
        let closed = events.iter().find(|event| event.page == popup && event.kind == BrowserEventKind::Closed);
        assert_eq!(closed.map(|event| event.fields.clone()), Some(vec![(":itself", romacs_vm::BrowserField::Flag(true))]), "{events:?}");
        assert!(svc.page_state(popup).is_err() && svc.page_state(1).is_ok(), "the opener stays");
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Each helper's popups take ids no earlier helper's took: a dead
    /// popup's buffer, until it hears, never names a new one's page.
    #[test]
    fn a_restarted_helpers_popups_take_ids_of_their_own() {
        let (dir, cef) = scratch("popup-ids");
        let mut svc = service(&dir, None);
        assert!(started(&mut svc, &cef).running);
        let first = answered(&mut svc, 1, "Stub.popup", "{}");
        svc.shutdown();
        assert!(started(&mut svc, &cef).running);
        let again = answered(&mut svc, 2, "Stub.popup", "{}");
        assert_eq!(first, Ok(format!("{{\"page\":{}}}", proto::POPUP_BASE + 1)));
        assert_eq!(again, Ok(format!("{{\"page\":{}}}", 3 * proto::POPUP_BASE + 1)), "the third start's base, past the first's ids");
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }
}

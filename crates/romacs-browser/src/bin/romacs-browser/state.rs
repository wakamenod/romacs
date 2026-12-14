//! What the helper holds on CEF's UI thread: its end of the control socket
//! and of the frame socket, the pages and the CDP calls in flight.
//!
//! Everything here runs on the UI thread (the main thread, where CEF was
//! initialised), so the state is one thread-local. [`with`] borrows it
//! briefly: no CEF call is made while it is borrowed, because CEF may call
//! a handler back from inside one, and the handler borrows it too.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use arc_swap::ArcSwap;
use cef::{Browser, Registration};
use romacs_browser::adblock::fetch::Blocker;
use romacs_browser::control::Sender;
use romacs_browser::frames::Frames;
use romacs_browser::hold::{Hold, Offer};
use romacs_browser_proto::{PageEvent, PageState, Push, Request, Viewport};

use crate::adblock_cef::{InternalCall, PageCosmetics};

/// One page the session opened, or a page opened (`popups.rs`).
pub struct Page {
    /// `None` until CEF made it.
    pub browser: Option<Browser>,
    pub viewport: Viewport,
    pub state: PageState,
    /// The state changed since it was last pushed.
    pub dirty: bool,
    /// Keeps the page's `DevTools` observer registered.
    pub observer: Option<Registration>,
    /// The loads the session asked for whose main frame has not started
    /// yet, oldest first: each serial, and its URL when the request named
    /// one (a move in history names none).
    pub requested: Vec<(u32, Option<String>)>,
    /// The serial of the session's latest request, and of the load the
    /// main frame started last: the one its end event echoes.
    pub latest: u32,
    pub started: u32,
    /// The URL the main frame started its last load at.
    pub started_url: Option<String>,
    /// The last load that failed, until the next request: its serial and
    /// URL. CEF shows an error page at that URL after it, which is that
    /// load's.
    pub failed: Option<(u32, String)>,
    /// The URL of the error page CEF shows for the last failure, until its
    /// end (status 0): CEF may report that end after a newer request's
    /// load started at the same URL, where it ends nothing.
    pub error_end: Option<String>,
    /// Input held until the page's document paints, and what waits behind it.
    pub hold: Hold,
    /// The mouse buttons down on the page, as CEF's event flags.
    pub buttons: u32,
    /// Current main-frame host, shared lock-free with `TID_IO`.
    pub host: Arc<ArcSwap<String>>,
    /// Subresources blocked during the current document load.
    pub blocked_count: Arc<AtomicU64>,
    /// Per-page cosmetic & scriptlet registration state.
    pub cosmetics: PageCosmetics,
    /// True while the two-step blank bootstrap is active before the
    /// real target URL begins loading.
    pub bootstrap_blank: bool,
    /// Target URL waiting for bootstrap document-start scripts to be acked.
    pub bootstrap_url: Option<String>,
    /// Number of bootstrap CDP script registrations awaiting their reply.
    pub bootstrap_pending: u32,
    /// True once `Close` or `Shutdown` asked CEF to close this page.
    pub closing: bool,
    /// What the page asks and waits on the session for (`prompts.rs`).
    pub prompts: Vec<crate::prompts::Pending>,
    /// The page's popup widget (an open `<select>` list), while it shows:
    /// where in the view, in device pixels.
    pub popup: Option<romacs_browser::view::DeviceRect>,
    /// A page a page opened, from CEF's word that it will be made until
    /// it was: nothing of it is pushed before the session hears of it.
    pub opening: Option<crate::popups::Opening>,
    /// Where the page last said it shows the input method's composition.
    pub ime_bounds: Option<romacs_browser_proto::ime::Bounds>,
}

impl Page {
    /// A page at URL loading as LOAD, the session's serial (no serial
    /// names a URL that is empty: whatever loads first is that load), of
    /// VIEWPORT, HIDDEN or not, whose main frame's host and blocked
    /// subresources HOST and BLOCKED count for its requests.
    pub fn new(url: &str, load: u32, viewport: Viewport, hidden: bool, host: Arc<ArcSwap<String>>, blocked_count: Arc<AtomicU64>) -> Self {
        Page {
            browser: None, viewport, state: PageState { url: url.to_owned(), loading: true, ..PageState::default() }, dirty: true, observer: None,
            requested: vec![(load, (!url.is_empty()).then(|| url.to_owned()))], latest: load, started: 0, error_end: None,
            started_url: None, failed: None, hold: Hold::new(hidden), buttons: 0, host, blocked_count,
            cosmetics: PageCosmetics::default(), bootstrap_blank: false, bootstrap_url: None, bootstrap_pending: 0,
            closing: false, prompts: Vec::new(), popup: None, opening: None, ime_bounds: None,
        }
    }

    /// Whether `url` is the temporary blank bootstrap document.
    #[must_use]
    pub fn is_bootstrap_blank(&self, url: &str) -> bool {
        self.bootstrap_blank && (url.is_empty() || url == "about:blank")
    }
}

pub struct Helper {
    control: Sender,
    /// The frame socket, in a framed helper; a headless one paints nowhere.
    pub frames: Option<Frames>,
    pub pages: HashMap<u64, Page>,
    /// CDP message id → (page, the session's request id).
    pub calls: HashMap<i32, (u64, u64)>,
    /// Internal CDP message ids owned by helper subsystems (not Lisp's `calls`).
    pub internal_calls: HashMap<i32, InternalCall>,
    /// Shared lock-free ad-blocker and its background refresh worker.
    pub blocker: Arc<Blocker>,
    next_call: i32,
    /// The last prompt id given: ids are the helper's, never reused.
    pub next_prompt: u64,
    /// The downloads under way (`downloads.rs`).
    pub downloads: crate::downloads::Downloads,
    /// A flush of dirty pages is posted and not yet run.
    pub flush_posted: bool,
    /// The session asked the helper to end; it does once no page is left.
    pub ending: bool,
    /// The ids of pages pages open count from past it
    /// (`Request::PopupIds`).
    pub popup_base: u64,
    /// The last page id given to a page a page opened, past `popup_base`.
    pub last_popup: u64,
}

thread_local! {
    static HELPER: RefCell<Option<Helper>> = const { RefCell::new(None) };
}

/// Install the UI thread's state.
pub fn install(control: Sender, frames: Option<Frames>) {
    let helper = Helper {
        control,
        frames,
        pages: HashMap::new(),
        calls: HashMap::new(),
        internal_calls: HashMap::new(),
        blocker: Arc::new(Blocker::with_on_publish(Arc::new(crate::adblock_cef::post_reprepare_all))),
        next_call: 0,
        next_prompt: 0,
        downloads: crate::downloads::Downloads::default(),
        flush_posted: false,
        ending: false,
        popup_base: romacs_browser_proto::POPUP_BASE,
        last_popup: 0,
    };
    HELPER.with(|cell| *cell.borrow_mut() = Some(helper));
}

/// Take the state back, ending it.
pub fn remove() -> Option<Helper> { HELPER.with(|cell| cell.borrow_mut().take()) }

/// Run F on the state, `None` before it is installed or after it is removed.
/// F must not call into CEF.
pub fn with<R>(f: impl FnOnce(&mut Helper) -> R) -> Option<R> {
    HELPER.with(|cell| cell.borrow_mut().as_mut().map(f))
}

impl Helper {
    /// Push to the session. A session that is gone is noticed by the reader
    /// thread, which ends the helper; a push it misses is no loss.
    pub fn push(&mut self, push: &Push) { let _ = self.send(push); }

    /// Push to the session, saying whether it went: what waits on its
    /// answer must not wait on a push that never left. Nothing of a page
    /// the session has not heard of yet goes (`Page::opening`).
    pub fn send(&mut self, push: &Push) -> std::io::Result<()> {
        if crate::popups::of_page(push).is_some_and(|page| self.pages.get(&page).is_some_and(|entry| entry.opening.is_some())) {
            return Err(std::io::Error::other("the session has not heard of the page yet"));
        }
        self.control.send(push)
    }

    /// A fresh CDP message id.
    pub fn call_id(&mut self) -> i32 {
        self.next_call = self.next_call.checked_add(1).unwrap_or(1);
        self.next_call
    }

    /// Push PAGE's state if it changed.
    pub fn flush_page(&mut self, page: u64) {
        let Some(entry) = self.pages.get_mut(&page).filter(|entry| entry.dirty) else { return };
        entry.dirty = false;
        let push = Push::State { page, state: entry.state.clone() };
        self.push(&push);
    }

    /// Push every changed page's state.
    pub fn flush(&mut self) {
        self.flush_posted = false;
        let mut dirty: Vec<u64> = self.pages.iter().filter(|(_, entry)| entry.dirty).map(|(page, _)| *page).collect();
        dirty.sort_unstable();
        for page in dirty {
            self.flush_page(page);
        }
    }

    /// Push EVENT of PAGE, after the page's state so the session reads the
    /// state the event ends, with the serial of the load it ends.
    pub fn event(&mut self, page: u64, event: PageEvent, status: i64) {
        let Some(load) = self.pages.get(&page).map(|entry| entry.started) else { return };
        self.event_of(page, event, status, load);
    }

    /// Push EVENT of PAGE, after its state, for the load serial LOAD.
    fn event_of(&mut self, page: u64, event: PageEvent, status: i64, load: u32) {
        self.flush_page(page);
        self.push(&Push::Event { page, event, status, load });
    }

    /// PAGE's main frame started a load at URL. CEF reports a start only
    /// once the load commits, so the load of an earlier request may start
    /// after a later one was asked for; loads start in request order, and
    /// one a newer request replaced fails (aborted) before it commits. So
    /// the start is the oldest waiting request's. An error page's own
    /// start (CEF's `chrome-error:` URL) is no request's.
    pub fn load_started(&mut self, page: u64, url: &str) {
        let Some(entry) = self.pages.get_mut(&page) else { return };
        if entry.is_bootstrap_blank(url) || url.starts_with("chrome-error:") { return }
        entry.bootstrap_blank = false;
        entry.bootstrap_url = None;
        entry.bootstrap_pending = 0;
        if !entry.requested.is_empty() {
            entry.started = entry.requested.remove(0).0;
        }
        entry.started_url = Some(url.to_owned());
    }

    /// PAGE's main-frame load of URL failed with CODE before it committed:
    /// the waiting request for URL failed, else the oldest (CEF may report
    /// a URL it rewrote). Its end echoes its serial, and with nothing left
    /// waiting the page is done loading. A request a newer one replaced,
    /// aborted for it, ends nothing; an abort with no request of its URL
    /// and none newer waiting (an error page's own load, which CEF aborts
    /// after it shows) takes no request, nor does `chrome-error:`.
    pub fn load_failed(&mut self, page: u64, url: &str, code: i64, aborted: bool) {
        let Some(entry) = self.pages.get_mut(&page) else { return };
        if entry.is_bootstrap_blank(url) || url.starts_with("chrome-error:") { return }
        entry.bootstrap_blank = false;
        let by_url = entry.requested.iter().position(|(_, asked)| asked.as_deref() == Some(url));
        let replaced = entry.requested.len() > 1;
        let Some(at) = by_url.or_else(|| (!entry.requested.is_empty() && (!aborted || replaced)).then_some(0)) else { return };
        let (load, _) = entry.requested.remove(at);
        if aborted && at < entry.requested.len() { return }
        entry.failed = Some((load, url.to_owned()));
        entry.error_end = Some(url.to_owned());
        if entry.requested.is_empty() {
            entry.dirty |= std::mem::replace(&mut entry.state.loading, false);
        }
        self.event_of(page, PageEvent::LoadFailed, code, load);
    }

    /// PAGE's main frame finished its load at URL with STATUS. The error
    /// page of the last failure (its `chrome-error:` URL, or the failed
    /// URL) ends as that load; once a newer request came, its end (status
    /// 0 at the failed URL, which CEF may report after the newer load's
    /// start) ends nothing. An end at another URL than the last start's
    /// is an older load's (an error page shown after a newer request): it
    /// settles nothing. Else the started load ended, and when no newer load
    /// was asked for, the page is done loading: the state pushed before the
    /// event says so, as CEF's own word comes after it.
    pub fn load_finished(&mut self, page: u64, url: &str, status: i64) {
        let Some(entry) = self.pages.get_mut(&page) else { return };
        if entry.is_bootstrap_blank(url) { return }
        let error_end = status == 0 && entry.error_end.as_deref() == Some(url);
        let failed = entry.failed.as_ref().filter(|(_, failed)| failed == url || url.starts_with("chrome-error:")).map(|&(load, _)| load);
        if error_end || failed.is_some() { entry.error_end = None; }
        if let Some(load) = failed {
            self.event_of(page, PageEvent::LoadFinished, status, load);
            return;
        }
        if error_end { return }
        if url.starts_with("chrome-error:") || entry.started_url.as_deref() != Some(url) { return }
        entry.error_end = None;
        if entry.requested.is_empty() {
            let before = entry.state.clone();
            (entry.state.loading, entry.state.progress) = (false, 1.0);
            entry.dirty |= entry.state != before;
        }
        self.event(page, PageEvent::LoadFinished, status);
    }

    /// PAGE's main frame moved to URL, which its state now says (the
    /// caller posts the flush). A move within the document (URL is
    /// the page's own but for its fragment) loads nothing and CEF reports
    /// no start for it: when it is the oldest waiting request's, that
    /// request ends here.
    pub fn address_changed(&mut self, page: u64, url: &str) {
        let Some(entry) = self.pages.get_mut(&page) else { return };
        if entry.is_bootstrap_blank(url) { return }
        let document = |url: &str| url.split_once('#').map_or(url, |(document, _)| document).to_owned();
        let within = url.contains('#') && document(url) == document(&entry.state.url);
        entry.dirty |= entry.state.url != url;
        url.clone_into(&mut entry.state.url);
        if !within || entry.requested.first().is_none_or(|(_, asked)| asked.as_deref() != Some(url)) { return }
        entry.started = entry.requested.remove(0).0;
        entry.started_url = Some(url.to_owned());
        if entry.requested.is_empty() {
            let before = entry.state.clone();
            (entry.state.loading, entry.state.progress) = (false, 1.0);
            entry.dirty |= entry.state != before;
        }
        self.event(page, PageEvent::LoadFinished, 0);
    }

    /// Mark PAGE as closing and cancel any pending bootstrap navigation so
    /// teardown callbacks never navigate a closing browser.
    pub fn begin_close(&mut self, page: u64) {
        if let Some(entry) = self.pages.get_mut(&page) {
            entry.closing = true;
            entry.bootstrap_url = None;
            entry.bootstrap_pending = 0;
        }
    }

    /// Record a session `Navigate` request; returns `true` when the page is
    /// still awaiting bootstrap CDP acks so the new URL supersedes the
    /// unstarted initial URL and will be launched once bootstrap finishes.
    pub fn navigate_requested(&mut self, page: u64, load: u32, url: &str) -> bool {
        let Some(entry) = self.pages.get_mut(&page) else { return false };
        if entry.bootstrap_url.is_some() {
            if entry.latest != load {
                entry.requested.clear();
                entry.latest = load;
                entry.failed = None;
                entry.requested.push((load, Some(url.to_owned())));
            }
            entry.bootstrap_url = Some(url.to_owned());
            entry.dirty |= entry.state.url != url;
            url.clone_into(&mut entry.state.url);
            return true;
        }
        self.load_requested(page, load, Some(url));
        false
    }

    /// Record a session `Go` request; returns `true` when handled against a
    /// pending bootstrap (so CEF must not act on the temporary blank page).
    pub fn go_requested(&mut self, page: u64, go: romacs_browser_proto::Go, load: u32) -> bool {
        let Some(entry) = self.pages.get_mut(&page) else { return false };
        if entry.bootstrap_url.is_none() {
            self.load_requested(page, load, None);
            return false;
        }
        match go {
            romacs_browser_proto::Go::Reload => {
                if entry.latest != load {
                    entry.requested.clear();
                    entry.latest = load;
                    entry.failed = None;
                    entry.requested.push((load, entry.bootstrap_url.clone()));
                }
                true
            }
            romacs_browser_proto::Go::Stop => {
                let stopped = entry.requested.last().map_or(entry.latest, |&(serial, _)| serial);
                entry.bootstrap_url = None;
                entry.bootstrap_pending = 0;
                entry.requested.clear();
                entry.dirty |= std::mem::replace(&mut entry.state.loading, false);
                self.event_of(
                    page,
                    PageEvent::LoadFailed,
                    i64::from(cef::sys::cef_errorcode_t::ERR_ABORTED as i32),
                    stopped,
                );
                true
            }
            romacs_browser_proto::Go::Back | romacs_browser_proto::Go::Forward => {
                self.load_requested(page, load, None);
                false
            }
        }
    }

    /// The session asked PAGE for a load with serial LOAD, of URL when it
    /// named one; the last failure is behind it. A request that keeps the
    /// serial (a stop) starts none.
    pub fn load_requested(&mut self, page: u64, load: u32, url: Option<&str>) {
        let Some(entry) = self.pages.get_mut(&page).filter(|entry| entry.latest != load) else { return };
        if url == Some("about:blank") {
            entry.bootstrap_blank = false;
        }
        entry.latest = load;
        entry.failed = None;
        entry.requested.push((load, url.map(str::to_owned)));
    }

    /// PAGE stays where it is: its leave-page question was refused, so
    /// the loads the session asked for never start, and CEF says nothing
    /// of them. The newest ends as aborted, settling all of them.
    pub fn navigation_refused(&mut self, page: u64) {
        let Some(entry) = self.pages.get_mut(&page) else { return };
        let Some(&(load, _)) = entry.requested.last() else { return };
        entry.requested.clear();
        entry.dirty |= std::mem::replace(&mut entry.state.loading, false);
        self.event_of(page, PageEvent::LoadFailed, i64::from(cef::sys::cef_errorcode_t::ERR_ABORTED as i32), load);
    }

    /// Fail PAGE's calls in flight with WHY: their answers will not come.
    pub fn fail_calls(&mut self, page: u64, why: &str) {
        let failed: Vec<i32> = self.calls.iter().filter(|(_, (of, _))| *of == page).map(|(id, _)| *id).collect();
        for id in failed {
            if let Some((_, request)) = self.calls.remove(&id) {
                self.push(&Push::Reply { request, ok: false, result: why.to_owned() });
            }
        }
        self.internal_calls.retain(|_, call| call.page() != page);
        if let Some(entry) = self.pages.get_mut(&page) {
            entry.cosmetics.reset();
        }
    }

    /// Offer REQUEST, input or a navigation, to PAGE's hold.
    pub fn offer(&mut self, page: u64, request: Request) -> Offer {
        match self.pages.get_mut(&page) {
            Some(entry) => entry.hold.offer(request),
            None => Offer::Now(request),
        }
    }

    /// The buttons down on PAGE before ACTION, now updated to after it.
    pub fn buttons(&mut self, page: u64, action: romacs_browser_proto::Mouse) -> u32 {
        self.pages.get_mut(&page).map_or(0, |entry| {
            let held = entry.buttons;
            entry.buttons = crate::pointer::held_after(held, action);
            held
        })
    }

    /// Forget PAGE, now gone: fail its calls, say its prompts are gone and
    /// that it closed, and whether by itself: made, and closed with neither
    /// the session nor the helper's end asking. The page is returned so
    /// that the caller refuses its prompts and drops it, and its CEF
    /// references, outside the borrow.
    pub fn closed(&mut self, page: u64) -> Option<Page> {
        let entry = self.pages.remove(&page);
        self.fail_calls(page, &format!("page {page} closed"));
        if let Some(entry) = &entry {
            self.prompts_gone(page, &entry.prompts);
            let itself = entry.browser.is_some() && !entry.closing && !self.ending;
            self.push(&Push::Closed { page, itself });
        }
        entry
    }
}

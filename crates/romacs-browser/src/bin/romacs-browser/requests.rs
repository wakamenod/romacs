//! The session's requests, carried out on CEF's UI thread.
//!
//! The reader thread posts each request as a task ([`post`]). Every
//! function here reads what it needs from the state, lets go of it, and
//! only then calls CEF.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use arc_swap::ArcSwap;
// cef-rs's wrap macros name its traits and types unqualified.
use cef::*;
use romacs_browser::adblock::host_of_url;
use romacs_browser_proto::{Go, Push, Request, Viewport};

use crate::adblock_cef;
use crate::client;
use romacs_browser::hold::Offer;
use crate::state::{self, Page};

/// The longest a shown page's input waits for its document to paint
/// (`hold.rs`), so a load that does not paint still gets it.
const HOLD_MS: i64 = 500;

/// How long the helper waits for its pages to close once asked to end.
const END_GRACE_MS: i64 = 5000;

/// The most paints a second a framed page makes: a display's rate, and
/// what the frame socket is measured at.
#[cfg(not(target_os = "macos"))]
const FRAME_RATE: i32 = 120;
/// On macOS a page paints in memory and each paint is copied on the CPU:
/// 60 a second, most displays' rate, which halves an animation's work.
#[cfg(target_os = "macos")]
const FRAME_RATE: i32 = 60;

/// Fallback bound before launching a bootstrapped page if its `DevTools`
/// registration acks never arrive.
const BOOTSTRAP_TIMEOUT_MS: i64 = 250;

wrap_task! {
    struct Carry { request: Request }
    impl Task {
        fn execute(&self) { carry(self.request.clone()); }
    }
}

wrap_task! {
    struct Deadline { page: u64, hold: u64 }
    impl Task {
        fn execute(&self) {
            if state::with(|helper| helper.pages.get_mut(&self.page).is_some_and(|entry| entry.hold.deadline(self.hold))) == Some(true) {
                drain(self.page);
            }
        }
    }
}

wrap_task! {
    struct Drain { page: u64 }
    impl Task {
        fn execute(&self) { drain(self.page); }
    }
}

wrap_task! {
    struct LaunchBootstrap { page: u64 }
    impl Task {
        fn execute(&self) { launch_bootstrap(self.page); }
    }
}

wrap_task! {
    struct Quit;
    impl Task {
        fn execute(&self) { cef::quit_message_loop(); }
    }
}

/// Carry out REQUEST on the UI thread. Callable from any thread once CEF
/// runs.
pub fn post(request: Request) { cef::post_task(ThreadId::UI, Some(&mut Carry::new(request))); }

fn browser(page: u64) -> Option<Browser> {
    state::with(|helper| helper.pages.get(&page).and_then(|entry| entry.browser.clone())).flatten()
}

fn host(page: u64) -> Option<BrowserHost> { browser(page)?.host() }

fn carry(request: Request) {
    match request {
        Request::Key { page, .. } | Request::Text { page, .. } | Request::Mouse { page, .. } | Request::Navigate { page, .. }
        | Request::Go { page, .. } | Request::Ime { page, .. } => match state::with(|helper| helper.offer(page, request)) {
            Some(Offer::Now(request)) => perform(request),
            Some(Offer::Held(Some(hold))) => arm(page, hold),
            _ => {}
        },
        Request::Hidden { page, hidden } => {
            let hold = state::with(|helper| helper.pages.get_mut(&page).and_then(|entry| entry.hold.set_hidden(hidden))).flatten();
            if let Some(host) = host(page) {
                host.was_hidden(i32::from(hidden));
            }
            if let Some(hold) = hold { arm(page, hold); }
        }
        request => perform(request),
    }
}

/// Carry out REQUEST, which no hold keeps. A navigation refuses what the
/// page still asks first, but where its downloads go: a script dialog's
/// renderer would never get to leave, and nothing else would ever end
/// the questions of a document that is gone.
fn perform(request: Request) {
    match request {
        Request::Open { page, url, viewport, hidden, load } => open(page, &url, viewport, hidden, load),
        Request::Navigate { page, url, load } => {
            crate::prompts::cancel(page, crate::prompts::Which::Page);
            navigate(page, &url, load);
        }
        Request::Go { page, go, load } => {
            if go != Go::Stop {
                crate::prompts::cancel(page, crate::prompts::Which::Page);
            }
            let handled = state::with(|helper| helper.go_requested(page, go, load)).unwrap_or(false);
            if !handled {
                go_to(page, go);
            }
        }
        Request::Resize { page, viewport } => resize(page, viewport),
        Request::Focus { page, focused } => {
            if let Some(host) = host(page) {
                host.set_focus(i32::from(focused));
            }
        }
        Request::Call { page, request, method, params } => call(page, request, &method, &params),
        Request::Close { page } => {
            state::with(|helper| helper.begin_close(page));
            if let Some(host) = host(page) {
                host.close_browser(1);
            }
        }
        Request::Shutdown => end(),
        // A display arrives only before CEF starts, from a session that
        // gave a frame socket; once pages run it changes nothing.
        Request::Display { .. } | Request::Hidden { .. } => {}
        Request::Key { page, .. } | Request::Text { page, .. } | Request::Mouse { page, .. } | Request::Ime { page, .. } => give(page, &request),
        Request::PromptReply { prompt, ok, values } => crate::prompts::reply(prompt, ok, &values),
        Request::Download { download, action } => crate::downloads::act(download, action),
        Request::PopupIds { base } => { state::with(|helper| helper.popup_ids(base)); }
    }
}

/// Arm PAGE's hold deadline HOLD.
fn arm(page: u64, hold: u64) { cef::post_delayed_task(ThreadId::UI, Some(&mut Deadline::new(page, hold)), HOLD_MS); }

/// Carry out what PAGE's hold let go, in order, here: until it is empty
/// or a carried navigation's document must paint first.
fn drain(page: u64) {
    while let Some(request) = state::with(|helper| helper.pages.get_mut(&page).and_then(|entry| entry.hold.pop())).flatten() {
        perform(request);
    }
    if let Some(hold) = state::with(|helper| helper.pages.get_mut(&page).and_then(|entry| entry.hold.rearm())).flatten() {
        arm(page, hold);
    }
}

/// Give PAGE the key, text or pointer INPUT.
fn give(page: u64, input: &Request) {
    let Some(host) = host(page) else { return };
    match input {
        Request::Key { key, mods, commands, .. } if !commands.is_empty() => {
            if let Some(ids) = state::with(|helper| (helper.call_id(), helper.call_id())) {
                crate::keys::press_commands(&host, ids, *key, *mods, commands);
            }
        }
        Request::Key { key, mods, text, .. } => crate::keys::press(page, &host, *key, *mods, text),
        Request::Text { text, .. } => crate::keys::commit(page, &host, text),
        Request::Ime { ime, .. } => crate::ime::step(&host, ime),
        Request::Mouse { action, x, y, mods, .. } => {
            let held = state::with(|helper| helper.buttons(page, *action)).unwrap_or(0);
            crate::pointer::act(&host, *action, (*x, *y), *mods, held);
        }
        _ => {}
    }
}

/// PAGE painted: what its hold let go is carried out after this callback.
pub fn painted(page: u64) {
    let drain_now = state::with(|helper| {
        helper
            .pages
            .get_mut(&page)
            .filter(|entry| !entry.bootstrap_blank)
            .is_some_and(|entry| entry.hold.painted())
    });
    if drain_now == Some(true) {
        cef::post_task(ThreadId::UI, Some(&mut Drain::new(page)));
    }
}

/// Schedule [`launch_bootstrap`] on CEF's UI thread outside callbacks.
pub fn post_launch_bootstrap(page: u64) {
    cef::post_task(ThreadId::UI, Some(&mut LaunchBootstrap::new(page)));
}

/// Start loading PAGE's bootstrapped target URL once its document-start
/// scripts have been acknowledged (or the fallback timer fires).
/// Web URLs replace the temporary `"about:blank"` entry via `location.replace`
/// so session history contains only the target URL at index 0.
pub fn launch_bootstrap(page: u64) {
    let target = state::with(|helper| {
        if helper.ending {
            return None;
        }
        let entry = helper.pages.get_mut(&page)?;
        if entry.closing {
            return None;
        }
        entry.bootstrap_pending = 0;
        let url = entry.bootstrap_url.take()?;
        if url == "about:blank" {
            entry.bootstrap_blank = false;
        }
        Some((entry.browser.clone()?, url))
    })
    .flatten();
    let Some((browser, url)) = target else { return };
    if adblock_cef::is_web_url(&url)
        && let Ok(url_json) = serde_json::to_string(&url)
        && let Some(host) = browser.host()
    {
        let expr = format!("window.location.replace({url_json})");
        if adblock_cef::send_internal(
            &host,
            "Runtime.evaluate",
            &serde_json::json!({ "expression": expr }),
            adblock_cef::InternalCall::Ignore(page),
        ) {
            return;
        }
    }
    if let Some(frame) = browser.main_frame() {
        frame.load_url(Some(&CefString::from(url.as_str())));
    }
}

fn navigate(page: u64, url: &str, load: u32) {
    let deferred = state::with(|helper| helper.navigate_requested(page, load, url)).unwrap_or(false);
    if deferred {
        let next_host = host_of_url(url).unwrap_or_default();
        state::with(|helper| {
            if let Some(entry) = helper.pages.get(&page) {
                entry.host.store(Arc::new(next_host.clone()));
            }
        });
        if !next_host.is_empty() {
            adblock_cef::prepare_cosmetics(page, &next_host, url, false);
        }
        return;
    }
    if let Some(frame) = browser(page).and_then(|browser| browser.main_frame()) {
        frame.load_url(Some(&CefString::from(url)));
    }
}

/// Run at each document's start. The Web Store's page gets
/// `chrome.webstorePrivate`, whose install prompt is a dialog on a browser
/// window a windowless page lacks: libcef crashes showing it. At document
/// start the binding is a configurable placeholder, filled in later; pinned
/// to `undefined` for good, the page cannot call it. Other origins are left
/// as they are.
const NO_WEBSTORE: &str = "if ((location.origin === 'https://chromewebstore.google.com' || location.origin === 'https://chrome.google.com') && globalThis.chrome) \
                           Object.defineProperty(chrome, 'webstorePrivate', { value: undefined, writable: false, configurable: false });";

fn open(page: u64, url: &str, viewport: Viewport, hidden: bool, load: u32) {
    let bootstrap = adblock_cef::is_web_url(url);
    let initial_host = host_of_url(url).unwrap_or_default();
    let page_host = Arc::new(ArcSwap::from_pointee(initial_host.clone()));
    let blocked_count = Arc::new(AtomicU64::new(0));
    let setup = state::with(|helper| {
        let fresh = !helper.pages.contains_key(&page) && !helper.ending;
        if fresh {
            let mut entry = Page::new(url, load, viewport, hidden, Arc::clone(&page_host), Arc::clone(&blocked_count));
            (entry.bootstrap_blank, entry.bootstrap_url) = (bootstrap, bootstrap.then(|| url.to_owned()));
            helper.pages.insert(page, entry);
        }
        fresh.then(|| (helper.frames.is_some(), helper.blocker.state()))
    }).flatten();
    let Some((framed, blocker_state)) = setup else { return };
    let (window, settings) = windowless(framed);
    let mut page_client = client::client(page, blocker_state, page_host, blocked_count);
    let open_url = if bootstrap { "about:blank" } else { url };
    let made = cef::browser_host_create_browser_sync(
        Some(&window), Some(&mut page_client), Some(&CefString::from(open_url)), Some(&settings), None, None,
    );
    finish_open(page, url, &initial_host, bootstrap, hidden, made);
}

fn finish_open(
    page: u64,
    url: &str,
    initial_host: &str,
    bootstrap: bool,
    hidden: bool,
    made: Option<Browser>,
) {
    let Some(host) = made.as_ref().and_then(ImplBrowser::host) else {
        let gone = state::with(|helper| helper.closed(page)).flatten();
        crate::prompts::cancel_all(gone.map(|entry| entry.prompts).unwrap_or_default());
        return;
    };
    if hidden {
        host.was_hidden(1);
    }
    let observer = host.add_dev_tools_message_observer(Some(&mut client::observer(page)));
    // A page closed while its browser was made keeps no entry: its
    // handles stay out here, to be closed and dropped outside the borrow.
    let mut handles = Some((made, observer));
    state::with(|helper| {
        if let Some(entry) = helper.pages.get_mut(&page) {
            if let Some((made, observer)) = handles.take() { (entry.browser, entry.observer) = (made, observer); }
            helper.flush_page(page);
        }
    });
    if handles.is_some() {
        host.close_browser(1);
        return;
    }
    init_page_scripts(page, url, initial_host, bootstrap, &host);
}

/// Ready PAGE's scripts (the ad-blocker's, the Web Store's guard), its
/// target URL's load bootstrapped behind them when BOOTSTRAP.
pub fn init_page_scripts(page: u64, url: &str, initial_host: &str, bootstrap: bool, host: &BrowserHost) {
    adblock_cef::enable_page(page);
    if bootstrap {
        adblock_cef::send_bootstrap_script(page, host, NO_WEBSTORE);
        if !initial_host.is_empty() {
            adblock_cef::prepare_cosmetics(page, initial_host, url, false);
        }
        let pending = state::with(|helper| helper.pages.get(&page).map(|e| e.bootstrap_pending)).flatten();
        if pending == Some(0) {
            launch_bootstrap(page);
        } else {
            cef::post_delayed_task(ThreadId::UI, Some(&mut LaunchBootstrap::new(page)), BOOTSTRAP_TIMEOUT_MS);
        }
    } else {
        let _ = adblock_cef::send_internal(
            host,
            "Page.addScriptToEvaluateOnNewDocument",
            &serde_json::json!({ "source": NO_WEBSTORE }),
            adblock_cef::InternalCall::Ignore(page),
        );
    }
}

/// A page's window and settings: a framed one paints into shared textures,
/// at most [`FRAME_RATE`] a second.
fn windowless(framed: bool) -> (WindowInfo, BrowserSettings) {
    let (mut window, mut settings) = (WindowInfo::default(), BrowserSettings::default());
    make_windowless(&mut window, &mut settings, framed);
    (window, settings)
}

/// Make WINDOW and SETTINGS a page's, as [`windowless`] says.
pub fn make_windowless(window: &mut WindowInfo, settings: &mut BrowserSettings, framed: bool) {
    #[cfg(target_os = "linux")]
    {
        *window = window.clone().set_as_windowless(0);
        window.shared_texture_enabled = i32::from(framed);
    }
    // macOS: no parent view, and pixels rather than shared textures (`paint.rs`).
    #[cfg(target_os = "macos")]
    {
        *window = window.clone().set_as_windowless(std::ptr::null_mut());
        window.shared_texture_enabled = 0;
    }
    if framed {
        settings.windowless_frame_rate = FRAME_RATE;
    }
}

fn go_to(page: u64, go: Go) {
    let Some(browser) = browser(page) else { return };
    match go {
        Go::Back => browser.go_back(),
        Go::Forward => browser.go_forward(),
        Go::Reload => browser.reload(),
        Go::Stop => browser.stop_load(),
    }
}

fn resize(page: u64, viewport: Viewport) {
    let before = state::with(|helper| helper.pages.get_mut(&page).map(|entry| std::mem::replace(&mut entry.viewport, viewport))).flatten();
    let (Some(before), Some(host)) = (before, host(page)) else { return };
    if romacs_browser::view::scale(before).to_bits() != romacs_browser::view::scale(viewport).to_bits() {
        host.notify_screen_info_changed();
    }
    host.was_resized();
}

/// Maximum magnitude of a CEF zoom level (`1.2^5` ≈ 249%, `1.2^-5` ≈ 40%).
const ZOOM_LIMIT: f64 = 5.0;

fn zoom_percent(level: f64) -> u32 {
    let scaled = (1.2_f64.powf(level.clamp(-ZOOM_LIMIT, ZOOM_LIMIT)) * 100.0).round();
    format!("{scaled:.0}").parse::<u32>().unwrap_or(100)
}

fn finite_param(parsed: &serde_json::Value, key: &str) -> Result<Option<f64>, String> {
    match parsed.get(key) {
        Some(value) => value
            .as_f64()
            .filter(|n| n.is_finite())
            .map(Some)
            .ok_or_else(|| format!("Romacs.page.zoom: {key} must be a finite number")),
        None => Ok(None),
    }
}

fn page_zoom(page: u64, request: u64, params: &str) {
    let reply = |ok: bool, result: String| {
        state::with(|helper| helper.push(&Push::Reply { request, ok, result }));
    };
    let Some(host) = host(page) else {
        reply(false, format!("no page {page}"));
        return;
    };
    let parsed: serde_json::Value = match serde_json::from_str(params) {
        Ok(value) => value,
        Err(err) => {
            reply(false, format!("Romacs.page.zoom: invalid params: {err}"));
            return;
        }
    };
    let target = match (finite_param(&parsed, "level"), finite_param(&parsed, "delta")) {
        (Ok(Some(_)), Ok(Some(_))) => Err("Romacs.page.zoom: specify level or delta, not both".into()),
        (Ok(Some(raw)), Ok(None)) => Ok(Some(raw.clamp(-ZOOM_LIMIT, ZOOM_LIMIT))),
        (Ok(None), Ok(Some(delta))) => {
            let current = host.zoom_level();
            let base = if current.is_finite() { current } else { 0.0 };
            Ok(Some((base + delta).clamp(-ZOOM_LIMIT, ZOOM_LIMIT)))
        }
        (Ok(None), Ok(None)) => Ok(None),
        (Err(err), _) | (_, Err(err)) => Err(err),
    };
    let level = match target {
        Ok(Some(clamped)) => {
            host.set_zoom_level(clamped);
            clamped
        }
        Ok(None) => {
            let current = host.zoom_level();
            if current.is_finite() { current } else { 0.0 }
        }
        Err(err) => {
            reply(false, err);
            return;
        }
    };
    let body = serde_json::json!({ "level": level, "percent": zoom_percent(level) }).to_string();
    reply(true, body);
}

fn call(page: u64, request: u64, method: &str, params: &str) {
    if method.starts_with("Romacs.adblock.") {
        adblock_cef::handle_rpc(page, request, method, params);
        return;
    }
    if method == "Romacs.page.zoom" {
        page_zoom(page, request, params);
        return;
    }
    let fail = |result: String| state::with(|helper| helper.push(&Push::Reply { request, ok: false, result }));
    let Some(host) = host(page) else {
        fail(format!("no page {page}"));
        return;
    };
    let Some(id) = state::with(state::Helper::call_id) else { return };
    let message = match romacs_browser::cdp::message(id, method, params) {
        Ok(message) => message,
        Err(error) => {
            fail(error);
            return;
        }
    };
    state::with(|helper| helper.calls.insert(id, (page, request)));
    if host.send_dev_tools_message(Some(message.as_bytes())) == 0 {
        state::with(|helper| helper.calls.remove(&id));
        fail(format!("{method}: CEF refused the message"));
    }
}

/// Close every page, and end the loop once they are gone, or after
/// [`END_GRACE_MS`] whatever is left.
fn end() {
    let browsers: Vec<Option<Browser>> = state::with(|helper| {
        helper.ending = true;
        for entry in helper.pages.values_mut() {
            entry.closing = true;
            entry.bootstrap_url = None;
            entry.bootstrap_pending = 0;
        }
        helper.pages.values().map(|entry| entry.browser.clone()).collect()
    }).unwrap_or_default();
    if browsers.is_empty() {
        cef::quit_message_loop();
        return;
    }
    for host in browsers.iter().flatten().filter_map(ImplBrowser::host) {
        host.close_browser(1);
    }
    cef::post_delayed_task(ThreadId::UI, Some(&mut Quit::new()), END_GRACE_MS);
}

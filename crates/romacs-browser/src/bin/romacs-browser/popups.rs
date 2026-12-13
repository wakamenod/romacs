//! Pages a page opens: `window.open`, a `target="_blank"` link. Each is a
//! real popup browser CEF makes linked to its opener, so `window.opener`
//! (an OAuth login's `postMessage`) works, and windowless like every page.
//!
//! On the UI thread CEF asks first (`on_before_popup`): the helper gives
//! the page an id of its own, past the base the session gave it
//! (`Request::PopupIds`, else `POPUP_BASE`; the session's own stay below
//! it), enters it as opening, at its opener's size and hidden until
//! the session shows it, and hands CEF its client. Once CEF made it
//! (`on_after_created`) the session hears of it, then of anything else of
//! it; until then nothing of it is pushed ([`of_page`]). A popup CEF gave
//! up on before it was made, or whose opener closed first, leaves no trace.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use arc_swap::ArcSwap;
use cef::{Browser, BrowserSettings, Client, ImplBrowser, ImplBrowserHost, Registration, WindowInfo, WindowOpenDisposition};
use romacs_browser::adblock::{BlockerState, host_of_url};
use romacs_browser_proto::{POPUP_BASE, POPUP_LIMIT, PopupDisposition, Push};

use crate::state::{self, Helper, Page};
use crate::{client, requests};

/// What CEF said of a page a page opens, until it is made.
pub struct Opening {
    pub opener: u64,
    /// CEF's id of the popup, within its opener's.
    pub popup_id: i32,
    pub url: String,
    pub disposition: PopupDisposition,
}

/// The page a push names, but for a popup's own `PopupOpened`.
pub fn of_page(push: &Push) -> Option<u64> {
    match push {
        Push::State { page, .. } | Push::Event { page, .. } | Push::Closed { page, .. } | Push::Prompt { page, .. }
        | Push::PromptGone { page, .. } | Push::Download { page, .. } | Push::ImeBounds { page, .. } => Some(*page),
        Push::Ready { .. } | Push::Reply { .. } | Push::PopupOpened { .. } => None,
    }
}

/// Where a popup of CEF's DISPOSITION is shown; `None` for one that is no
/// page (a save to disk, an ignored action).
fn disposition(disposition: WindowOpenDisposition) -> Option<PopupDisposition> {
    use cef::sys::cef_window_open_disposition_t as Wod;
    Some(match *disposition.as_ref() {
        Wod::CEF_WOD_NEW_POPUP => PopupDisposition::Popup,
        Wod::CEF_WOD_NEW_BACKGROUND_TAB => PopupDisposition::BackgroundTab,
        Wod::CEF_WOD_NEW_WINDOW | Wod::CEF_WOD_OFF_THE_RECORD => PopupDisposition::NewWindow,
        Wod::CEF_WOD_SAVE_TO_DISK | Wod::CEF_WOD_IGNORE_ACTION => return None,
        _ => PopupDisposition::ForegroundTab,
    })
}

/// What `on_before_popup` is told of a popup of OPENER.
pub struct Asked<'a> {
    pub opener: u64,
    pub popup_id: i32,
    pub url: String,
    pub disposition: WindowOpenDisposition,
    pub window: Option<&'a mut WindowInfo>,
    pub client: Option<&'a mut Option<Client>>,
    pub settings: Option<&'a mut BrowserSettings>,
}

/// CEF asks whether OPENER may open a popup: 0 lets it, made windowless
/// with its own client, 1 refuses (the helper ends, the opener closes,
/// or it is no page).
pub fn before(asked: Asked<'_>) -> ::std::os::raw::c_int {
    let Asked { opener, popup_id, url, disposition: wanted, window, client, settings } = asked;
    let (Some(disposition), Some(window), Some(client), Some(settings)) = (disposition(wanted), window, client, settings) else { return 1 };
    let host = Arc::new(ArcSwap::from_pointee(host_of_url(&url).unwrap_or_default()));
    let blocked = Arc::new(AtomicU64::new(0));
    let opening = Opening { opener, popup_id, url, disposition };
    let Some((page, framed, rules)) = state::with(|helper| helper.reserve_popup(opening, &host, &blocked)).flatten() else { return 1 };
    requests::make_windowless(window, settings, framed);
    *client = Some(client::client(page, rules, host, blocked));
    0
}

impl Helper {
    /// The pages pages open take ids from BASE + 1 on: a multiple of
    /// `POPUP_BASE` below `POPUP_LIMIT`, else the base stays.
    pub fn popup_ids(&mut self, base: u64) {
        if base.is_multiple_of(POPUP_BASE) && (POPUP_BASE..POPUP_LIMIT).contains(&base) {
            (self.popup_base, self.last_popup) = (base, 0);
        }
    }

    /// Enter OPENING's page, its main frame's HOST and BLOCKED count
    /// shared with its client: its id, whether it paints frames, and the
    /// blocker. `None` when the opener may open none.
    fn reserve_popup(&mut self, opening: Opening, host: &Arc<ArcSwap<String>>, blocked: &Arc<AtomicU64>)
                     -> Option<(u64, bool, Arc<ArcSwap<BlockerState>>)> {
        let opener = self.pages.get(&opening.opener).filter(|entry| !entry.closing && entry.opening.is_none())?;
        // The ids of one base run out before the next base's.
        if self.ending || self.last_popup + 1 >= POPUP_BASE { return None }
        let mut entry = Page::new(&opening.url, 1, opener.viewport, true, Arc::clone(host), Arc::clone(blocked));
        entry.opening = Some(opening);
        self.last_popup += 1;
        let page = self.popup_base + self.last_popup;
        self.pages.insert(page, entry);
        Some((page, self.frames.is_some(), self.blocker.state()))
    }

    /// CEF gave up on OPENER's popup `popup_id` before it made it.
    pub fn popup_aborted(&mut self, opener: u64, popup_id: i32) {
        self.pages.retain(|_, entry| entry.opening.as_ref().is_none_or(|opening| (opening.opener, opening.popup_id) != (opener, popup_id)));
    }

    /// OPENER closed: the popups it asked for and CEF has not made yet
    /// are forgotten, and closed should CEF make them still.
    pub fn opener_closed(&mut self, opener: u64) {
        self.pages.retain(|_, entry| entry.opening.as_ref().is_none_or(|opening| opening.opener != opener));
    }

    /// PAGE, which CEF made as BROWSER with OBSERVER registered, is no
    /// longer opening: the session hears of it, then of its state. Its URL
    /// when it was opening; `None` when it is not (or no longer) wanted,
    /// its handles given back to be closed outside the borrow.
    fn made(&mut self, page: u64, handles: (Browser, Option<Registration>)) -> Result<String, (Browser, Option<Registration>)> {
        let ending = self.ending;
        let Some(entry) = self.pages.get_mut(&page).filter(|entry| entry.opening.is_some() && !ending) else {
            self.pages.remove(&page);
            return Err(handles);
        };
        let Some(Opening { opener, url, disposition, .. }) = entry.opening.take() else { return Err(handles) };
        (entry.browser, entry.observer, entry.dirty) = (Some(handles.0), handles.1, true);
        self.push(&Push::PopupOpened { opener, page, url: url.clone(), disposition });
        self.flush_page(page);
        Ok(url)
    }
}

/// CEF made PAGE, a popup, as BROWSER: it starts hidden (the session shows
/// it once its surface is bound, so no paint is lost), gets its observer,
/// the session hears of it, and its scripts are readied. One not wanted
/// any more closes.
pub fn created(page: u64, browser: &Browser) {
    let Some(host) = browser.host() else { return };
    let wanted = state::with(|helper| helper.pages.get(&page).is_some_and(|entry| entry.opening.is_some())) == Some(true);
    if !wanted {
        host.close_browser(1);
        return;
    }
    host.was_hidden(1);
    let observer = host.add_dev_tools_message_observer(Some(&mut client::observer(page)));
    let mut handles = Some((browser.clone(), observer));
    let made = state::with(|helper| handles.take().map(|handles| helper.made(page, handles))).flatten();
    match made {
        Some(Ok(url)) => {
            let initial = host_of_url(&url).unwrap_or_default();
            requests::init_page_scripts(page, &url, &initial, false, &host);
            if !initial.is_empty() {
                crate::adblock_cef::prepare_cosmetics(page, &initial, &url, true);
            }
        }
        Some(Err(unwanted)) => {
            host.close_browser(1);
            drop(unwanted);
        }
        None => host.close_browser(1),
    }
}

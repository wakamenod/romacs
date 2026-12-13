//! CEF's callbacks for one page: what the page's state and events are made
//! of. Each handler knows its page by its id (the session's, or for a
//! page a page opened the helper's, `popups.rs`) and updates the
//! UI thread's state ([`crate::state`]); a changed page is pushed once per
//! turn of the loop, by one posted flush.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwap;
// cef-rs's wrap macros name its traits and types unqualified.
use cef::*;
use romacs_browser::adblock::{BlockerState, host_of_url};
use romacs_browser_proto::{PageEvent, PageState, Push};

use crate::{adblock_cef, state};

/// The client of the page called PAGE.
pub fn client(
    page: u64,
    blocker: Arc<ArcSwap<BlockerState>>,
    page_host: Arc<ArcSwap<String>>,
    blocked_count: Arc<AtomicU64>,
) -> Client {
    PageClient::new(page, blocker, page_host, blocked_count)
}

/// A `DevTools` observer for PAGE's calls.
pub fn observer(page: u64) -> DevToolsMessageObserver { Observer::new(page) }

/// Change PAGE's state with CHANGE, and post a flush if that changed it.
fn update(page: u64, change: impl FnOnce(&mut PageState)) {
    let post = state::with(|helper| {
        let Some(entry) = helper.pages.get_mut(&page) else { return false };
        let before = entry.state.clone();
        change(&mut entry.state);
        entry.dirty |= entry.state != before;
        let post = entry.dirty && !helper.flush_posted;
        helper.flush_posted |= post;
        post
    });
    if post == Some(true) {
        cef::post_task(ThreadId::UI, Some(&mut Flush::new()));
    }
}

/// Change PAGE's state with CHANGE unless its temporary `"about:blank"`
/// bootstrap document is still active, and post a flush if that changed it.
fn update_live(page: u64, change: impl FnOnce(&mut PageState)) {
    let post = state::with(|helper| {
        let Some(entry) = helper.pages.get_mut(&page) else { return false };
        if entry.bootstrap_blank {
            return false;
        }
        let before = entry.state.clone();
        change(&mut entry.state);
        entry.dirty |= entry.state != before;
        let post = entry.dirty && !helper.flush_posted;
        helper.flush_posted |= post;
        post
    });
    if post == Some(true) {
        cef::post_task(ThreadId::UI, Some(&mut Flush::new()));
    }
}

fn is_bootstrap_blank(page: u64, url: &str) -> bool {
    state::with(|helper| helper.pages.get(&page).is_some_and(|e| e.is_bootstrap_blank(url)))
        == Some(true)
}

fn is_main(frame: Option<&mut Frame>) -> bool { frame.is_some_and(|frame| frame.is_main() != 0) }

fn text(value: Option<&CefString>) -> String { value.map(ToString::to_string).unwrap_or_default() }

wrap_task! {
    struct Flush;
    impl Task {
        fn execute(&self) {
            state::with(state::Helper::flush);
        }
    }
}

wrap_client! {
    struct PageClient {
        page: u64,
        blocker: Arc<ArcSwap<BlockerState>>,
        page_host: Arc<ArcSwap<String>>,
        blocked_count: Arc<AtomicU64>,
    }
    impl Client {
        fn display_handler(&self) -> Option<DisplayHandler> { Some(Display::new(self.page)) }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> { Some(Lifespan::new(self.page)) }
        fn load_handler(&self) -> Option<LoadHandler> { Some(Load::new(self.page)) }
        fn render_handler(&self) -> Option<RenderHandler> { Some(Render::new(self.page)) }
        fn jsdialog_handler(&self) -> Option<JsdialogHandler> { Some(crate::dialogs::scripts(self.page)) }
        fn dialog_handler(&self) -> Option<DialogHandler> { Some(crate::dialogs::files(self.page)) }
        fn permission_handler(&self) -> Option<PermissionHandler> { Some(crate::dialogs::permissions(self.page)) }
        fn download_handler(&self) -> Option<DownloadHandler> { Some(crate::downloads::handler(self.page)) }
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(Requests::new(
                self.page,
                Arc::clone(&self.blocker),
                Arc::clone(&self.page_host),
                Arc::clone(&self.blocked_count),
            ))
        }
        /// The render process's word of where the page's focus went.
        fn on_process_message_received(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
                                       _source_process: ProcessId, message: Option<&mut ProcessMessage>) -> ::std::os::raw::c_int {
            let Some(editable) = message.and_then(|message| crate::render::focus_message(message)) else { return 0 };
            update(self.page, |state| state.editable_focus = editable);
            1
        }
    }
}

wrap_display_handler! {
    struct Display { page: u64 }
    impl DisplayHandler {
        fn on_address_change(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, url: Option<&CefString>) {
            if is_main(frame) {
                let url = text(url);
                state::with(|helper| helper.address_changed(self.page, &url));
                update(self.page, |_| ());
            }
        }
        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let title = text(title);
            update_live(self.page, |state| state.title = title);
        }
        fn on_loading_progress_change(&self, _browser: Option<&mut Browser>, progress: f64) {
            #[expect(clippy::cast_possible_truncation, reason = "a fraction from 0 to 1")]
            let progress = progress.clamp(0.0, 1.0) as f32;
            update_live(self.page, |state| state.progress = progress);
        }
    }
}

wrap_load_handler! {
    struct Load { page: u64 }
    impl LoadHandler {
        fn on_loading_state_change(&self, _browser: Option<&mut Browser>, is_loading: ::std::os::raw::c_int,
                                   can_go_back: ::std::os::raw::c_int, can_go_forward: ::std::os::raw::c_int) {
            update_live(self.page, |state| {
                state.loading = is_loading != 0;
                state.can_go_back = can_go_back != 0;
                state.can_go_forward = can_go_forward != 0;
            });
        }
        fn on_load_start(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, _transition_type: TransitionType) {
            let Some(frame) = frame.filter(|frame| frame.is_main() != 0) else { return };
            let url = CefString::from(&frame.url()).to_string();
            if is_bootstrap_blank(self.page, &url) {
                return;
            }
            let host = host_of_url(&url).unwrap_or_default();
            state::with(|helper| {
                helper.load_started(self.page, &url);
                if let Some(entry) = helper.pages.get_mut(&self.page) {
                    entry.blocked_count.store(0, Ordering::Relaxed);
                    entry.host.store(Arc::new(host));
                    entry.hold.document_started();
                    // The new document has focused nothing yet.
                    entry.dirty |= std::mem::take(&mut entry.state.editable_focus);
                }
            });
        }
        fn on_load_end(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, http_status_code: ::std::os::raw::c_int) {
            let Some(frame) = frame.filter(|frame| frame.is_main() != 0) else { return };
            let url = CefString::from(&frame.url()).to_string();
            state::with(|helper| helper.load_finished(self.page, &url, i64::from(http_status_code)));
        }
        fn on_load_error(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, error_code: Errorcode,
                         _error_text: Option<&CefString>, failed_url: Option<&CefString>) {
            if is_main(frame) {
                let code = *error_code.as_ref() as i32;
                let (url, aborted) = (text(failed_url), code == sys::cef_errorcode_t::ERR_ABORTED as i32);
                state::with(|helper| helper.load_failed(self.page, &url, i64::from(code), aborted));
            }
        }
    }
}

wrap_render_handler! {
    struct Render { page: u64 }
    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            let viewport = state::with(|helper| helper.pages.get(&self.page).map(|entry| entry.viewport)).flatten();
            if let Some(rect) = rect {
                (rect.width, rect.height) = viewport.map_or((1, 1), romacs_browser::view::css_size);
            }
        }
        fn screen_info(&self, _browser: Option<&mut Browser>, screen_info: Option<&mut ScreenInfo>) -> ::std::os::raw::c_int {
            let viewport = state::with(|helper| helper.pages.get(&self.page).map(|entry| entry.viewport)).flatten();
            let (Some(info), Some(viewport)) = (screen_info, viewport) else { return 0 };
            let (width, height) = romacs_browser::view::css_size(viewport);
            info.device_scale_factor = romacs_browser::view::scale(viewport);
            info.rect = Rect { x: 0, y: 0, width, height };
            info.available_rect = info.rect.clone();
            1
        }
        /// A headless page paints in memory, which only says it painted.
        /// On macOS a framed page's paints come here too, as pixels: the
        /// view's damage, or its popup widget whole.
        fn on_paint(&self, browser: Option<&mut Browser>, type_: PaintElementType, dirty_rects: Option<&[Rect]>,
                    buffer: *const u8, width: ::std::os::raw::c_int, height: ::std::os::raw::c_int) {
            let view = *type_.as_ref() == sys::cef_paint_element_type_t::PET_VIEW;
            #[cfg(target_os = "macos")]
            if view {
                let dirty: Vec<_> = dirty_rects.unwrap_or_default().iter().map(|rect| (rect.x, rect.y, rect.width, rect.height)).collect();
                if crate::paint::send_view(self.page, &dirty, buffer, width, height)
                    && let Some(host) = browser.and_then(|browser| browser.host())
                {
                    host.invalidate(type_);
                }
            } else {
                crate::paint::send_popup_pixels(self.page, buffer, width, height);
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (browser, dirty_rects, buffer, width, height);
            if view {
                crate::requests::painted(self.page);
            }
        }
        /// Paints come as shared textures, and only to a framed helper. A
        /// popup widget's paint goes where its rect last placed it.
        fn on_accelerated_paint(&self, _browser: Option<&mut Browser>, type_: PaintElementType,
                                _dirty_rects: Option<&[Rect]>, info: Option<&AcceleratedPaintInfo>) {
            let Some(info) = info else { return };
            if *type_.as_ref() == sys::cef_paint_element_type_t::PET_VIEW {
                crate::paint::send(self.page, info);
                crate::requests::painted(self.page);
            } else {
                crate::paint::send_popup(self.page, info);
            }
        }
        /// A popup widget shows once CEF sizes it; when it hides, the
        /// display drops it at once, before any new paint of the view.
        fn on_popup_show(&self, _browser: Option<&mut Browser>, show: ::std::os::raw::c_int) {
            if show == 0 {
                crate::paint::hide_popup(self.page);
            }
        }
        fn on_popup_size(&self, _browser: Option<&mut Browser>, rect: Option<&Rect>) {
            if let Some(rect) = rect {
                crate::paint::place_popup(self.page, (rect.x, rect.y, rect.width, rect.height));
            }
        }
        fn on_ime_composition_range_changed(&self, _browser: Option<&mut Browser>, selected_range: Option<&Range>, character_bounds: Option<&[Rect]>) {
            crate::ime::moved(self.page, selected_range, character_bounds.unwrap_or_default());
        }
        fn on_virtual_keyboard_requested(&self, _browser: Option<&mut Browser>, input_mode: TextInputMode) {
            let editable = *input_mode.as_ref() != sys::cef_text_input_mode_t::CEF_TEXT_INPUT_MODE_NONE;
            update(self.page, |state| state.editable_focus = editable);
        }
    }
}

wrap_request_handler! {
    struct Requests {
        page: u64,
        blocker: Arc<ArcSwap<BlockerState>>,
        page_host: Arc<ArcSwap<String>>,
        blocked_count: Arc<AtomicU64>,
    }
    impl RequestHandler {
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _user_gesture: ::std::os::raw::c_int,
            _is_redirect: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            if is_main(frame) && let Some(request) = request {
                let url = CefString::from(&request.url()).to_string();
                if is_bootstrap_blank(self.page, &url) {
                    return 0;
                }
                let host = host_of_url(&url).unwrap_or_default();
                self.page_host.store(Arc::new(host.clone()));
                adblock_cef::prepare_cosmetics(self.page, &host, &url, false);
            }
            0
        }
        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _is_navigation: ::std::os::raw::c_int,
            _is_download: ::std::os::raw::c_int,
            request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut ::std::os::raw::c_int>,
        ) -> Option<ResourceRequestHandler> {
            let url = CefString::from(&request?.url()).to_string();
            if !adblock_cef::is_web_url(&url) {
                return None;
            }
            let initiator = request_initiator.map(ToString::to_string).unwrap_or_default();
            Some(adblock_cef::resource_handler(
                self.page,
                Arc::clone(&self.blocker),
                Arc::clone(&self.page_host),
                Arc::clone(&self.blocked_count),
                initiator,
            ))
        }
        /// HTTP credentials, asked of the session (`dialogs.rs`).
        fn auth_credentials(&self, _browser: Option<&mut Browser>, origin_url: Option<&CefString>, is_proxy: ::std::os::raw::c_int,
                                host: Option<&CefString>, port: ::std::os::raw::c_int, realm: Option<&CefString>,
                                scheme: Option<&CefString>, callback: Option<&mut AuthCallback>) -> ::std::os::raw::c_int {
            let Some(callback) = callback else { return 0 };
            let ask = romacs_browser_proto::Ask::Auth {
                origin: text(origin_url), host: text(host), port: u16::try_from(port).unwrap_or_default(),
                realm: text(realm), scheme: text(scheme), proxy: is_proxy != 0,
            };
            crate::dialogs::auth(self.page, ask, callback);
            1
        }
        fn on_render_process_terminated(&self, _browser: Option<&mut Browser>, status: TerminationStatus,
                                        _error_code: ::std::os::raw::c_int, _error_string: Option<&CefString>) {
            crate::prompts::cancel(self.page, crate::prompts::Which::Page);
            let status = i64::from(*status.as_ref() as i32);
            state::with(|helper| {
                helper.fail_calls(self.page, &format!("page {} crashed", self.page));
                if let Some(entry) = helper.pages.get_mut(&self.page) {
                    entry.hold.clear();
                    entry.buttons = 0;
                }
                helper.event(self.page, PageEvent::Crashed, status);
            });
        }
    }
}

wrap_life_span_handler! {
    struct Lifespan { page: u64 }
    impl LifeSpanHandler {
        /// A page opens another as a page of its own (`popups.rs`), never
        /// a window: one would land on a display the helper must not use.
        fn on_before_popup(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, popup_id: ::std::os::raw::c_int,
                           target_url: Option<&CefString>, _target_frame_name: Option<&CefString>,
                           target_disposition: WindowOpenDisposition, _user_gesture: ::std::os::raw::c_int,
                           _popup_features: Option<&PopupFeatures>, window_info: Option<&mut WindowInfo>,
                           client: Option<&mut Option<Client>>, settings: Option<&mut BrowserSettings>,
                           _extra_info: Option<&mut Option<DictionaryValue>>,
                           _no_javascript_access: Option<&mut ::std::os::raw::c_int>) -> ::std::os::raw::c_int {
            crate::popups::before(crate::popups::Asked {
                opener: self.page, popup_id, url: text(target_url), disposition: target_disposition,
                window: window_info, client, settings,
            })
        }
        fn on_before_popup_aborted(&self, _browser: Option<&mut Browser>, popup_id: ::std::os::raw::c_int) {
            state::with(|helper| helper.popup_aborted(self.page, popup_id));
        }
        /// A session's page is made inside the call that opens it
        /// (`requests.rs`); a page's popup here.
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser.filter(|_| self.page >= romacs_browser_proto::POPUP_BASE) {
                crate::popups::created(self.page, browser);
            }
        }
        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            let (gone, downloads, quit) = state::with(|helper| {
                let downloads = helper.close_downloads(self.page);
                helper.opener_closed(self.page);
                (helper.closed(self.page), downloads, helper.ending && helper.pages.is_empty())
            })
            .unwrap_or_default();
            crate::prompts::cancel_all(gone.map(|entry| entry.prompts).unwrap_or_default());
            crate::downloads::cancel_all(downloads);
            if quit {
                cef::quit_message_loop();
            }
        }
    }
}

wrap_dev_tools_message_observer! {
    struct Observer { page: u64 }
    impl DevToolsMessageObserver {
        /// The page's agent is gone (its renderer died, say): no answer
        /// to a call in flight will come.
        fn on_dev_tools_agent_detached(&self, _browser: Option<&mut Browser>) {
            let should_post = state::with(|helper| {
                helper.fail_calls(self.page, &format!("page {}: its DevTools agent detached", self.page));
                !helper.ending
                    && helper
                        .pages
                        .get(&self.page)
                        .is_some_and(|e| !e.closing && e.bootstrap_url.is_some())
            });
            if should_post == Some(true) {
                crate::requests::post_launch_bootstrap(self.page);
            }
        }
        fn on_dev_tools_method_result(&self, _browser: Option<&mut Browser>, message_id: ::std::os::raw::c_int,
                                      success: ::std::os::raw::c_int, result: Option<&[u8]>) {
            let (ok, result) = romacs_browser::cdp::reply(success != 0, result.unwrap_or_default());
            if adblock_cef::on_internal_result(message_id, ok, &result) {
                return;
            }
            state::with(|helper| {
                if let Some((_, request)) = helper.calls.remove(&message_id) {
                    helper.push(&Push::Reply { request, ok, result });
                }
            });
        }
    }
}

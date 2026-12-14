//! `romacs-browser`: the one process that loads libcef. A Romacs session
//! starts it in a staged runtime directory with its control socket
//! (`romacs_browser_proto::stage`), and Chromium starts it again as each of
//! its subprocesses.
//!
//! In every process the first call into libcef checks its ABI
//! ([`romacs_browser::abi`]); then CEF's `execute_process` runs a
//! subprocess to its end. The browser process greets the session; a framed
//! one then reads the display it draws for and serves its Wayland endpoint
//! ([`gui`]), a headless one draws nowhere. It initialises CEF windowless
//! with the profile and the sandbox, says it is ready, and runs CEF's
//! message loop on its main thread (CEF's UI thread) until the session asks
//! it to end or goes away. A reader thread posts the session's requests to
//! that loop.

#![expect(clippy::transmute_ptr_to_ptr, reason = "cef-rs's wrap macros transmute the reference to their base")]

mod adblock_cef;
mod client;
mod dialogs;
mod downloads;
mod ffi;
mod gui;
mod ime;
mod keys;
#[cfg(target_os = "macos")]
mod loader;
mod paint;
mod pointer;
mod popups;
mod prompts;
mod render;
mod requests;
mod state;

use std::ffi::{CString, OsString, c_char};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

// cef-rs's wrap macros name its traits and types unqualified.
use cef::*;
use romacs_browser::args::Mode;
use romacs_browser::{abi, args, control, widevine};
use romacs_browser_proto::{Push, Request, exit};

fn main() {
    #[cfg(target_os = "macos")]
    if let Err(error) = loader::load(&std::env::args_os().collect::<Vec<_>>()) {
        eprintln!("romacs-browser: {error}");
        std::process::exit(exit::LOADER);
    }
    let hash = ffi::api_hash(abi::API, 0);
    if hash.as_deref() != Some(abi::HASH) {
        eprintln!("{}", abi::refusal(hash.as_deref(), ffi::version_info()).unwrap_or_default());
        std::process::exit(exit::ABI);
    }
    let invocation = args::parse(std::env::args_os()).unwrap_or_else(|error| {
        eprintln!("romacs-browser: {error}");
        std::process::exit(exit::USAGE);
    });
    // A render process takes the app for its focus messages (`render`).
    let code = cef::execute_process(Some(CefArgs::new(invocation.cef.clone()).get()), Some(&mut HelperApp::new()), null_mut());
    if code >= 0 {
        std::process::exit(code);
    }
    let Some(ours) = invocation.ours else {
        eprintln!("romacs-browser: usage: romacs-browser --control-fd N --profile DIR (--headless | --frames-fd M)");
        std::process::exit(exit::USAGE);
    };
    std::process::exit(browser(&ours, invocation.cef));
}

/// The browser process, to its exit status. `cef_argv` is CEF's part of
/// its command line.
fn browser(ours: &args::Args, mut cef_argv: Vec<OsString>) -> i32 {
    // The helper ends with the session that started it.
    #[cfg(target_os = "linux")]
    let _ = rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::TERM));
    let channel = ffi::adopt(ours.control_fd).map(UnixStream::from).map_err(|error| format!("no control socket at {}: {error}", ours.control_fd))
        .and_then(control::hello);
    let (sender, mut receiver) = match channel {
        Ok(channel) => channel,
        Err(error) => {
            eprintln!("romacs-browser: {error}");
            return exit::USAGE;
        }
    };
    let gui = match ours.mode {
        Mode::Headless => None,
        Mode::Frames(fd) => match gui::start(fd, &mut receiver) {
            Ok(gui) => Some(gui),
            Err(error) => {
                eprintln!("{error}");
                return exit::INIT;
            }
        },
    };
    match &gui {
        Some(gui) => cef_argv.extend(gui.switches.iter().map(OsString::from)),
        None => cef_argv.extend(args::HEADLESS.map(OsString::from)),
    }
    let (frames, endpoint) = gui.map(|gui| (gui.frames, gui.endpoint)).unzip();
    widevine(&ours.profile);
    let languages = args::accept_languages(&cef_argv);
    let main_args = CefArgs::new(cef_argv);
    if cef::initialize(Some(main_args.get()), Some(&settings(&ours.profile, languages.as_deref())), Some(&mut HelperApp::new()), null_mut()) != 1 {
        eprintln!("{}", init_failure(cef::get_exit_code(), &ours.profile));
        return exit::INIT;
    }
    run(sender, frames, receiver);
    #[cfg_attr(target_os = "macos", expect(clippy::drop_non_drop, reason = "a Mac has no endpoint; Linux's ends here, after the loop"))]
    drop(endpoint);
    0
}

/// Run CEF's loop with the helper's state until the helper ends, then shut
/// CEF down.
fn run(sender: control::Sender, frames: Option<romacs_browser::frames::Frames>, receiver: control::Receiver) {
    state::install(sender, frames);
    let (cef_version, chromium) = abi::versions(ffi::version_info());
    state::with(|helper| helper.push(&Push::Ready { cef: cef_version, chromium, api: abi::API.unsigned_abs() }));
    std::thread::spawn(move || read(receiver));
    cef::run_message_loop();
    let helper = state::remove();
    if let Some(counts) = helper.as_ref().and_then(|helper| helper.frames.as_ref()).map(|frames| frames.counts) {
        eprintln!("frames: sent={} acked={} dropped={}", counts.sent, counts.acked, counts.dropped);
    }
    drop(helper);
    cef::shutdown();
}

/// Post each of the session's requests to the UI thread, until it asks the
/// helper to end or goes away, which ends it too.
fn read(mut receiver: control::Receiver) {
    while let Some(request) = receiver.next_request() {
        let end = request == Request::Shutdown;
        requests::post(request);
        if end {
            return;
        }
    }
    requests::post(Request::Shutdown);
}

/// Point Chromium at a Widevine CDM on the machine, if the profile names
/// none it can load ([`romacs_browser::widevine`]); a failure only loses DRM.
fn widevine(profile: &Path) {
    let dirs = widevine::default_dirs(std::env::var_os("XDG_DATA_HOME").map(PathBuf::from), std::env::var_os("HOME").map(PathBuf::from));
    if let Err(error) = widevine::setup(profile, &dirs) {
        eprintln!("romacs-browser: no Widevine hint in {}: {error}", profile.display());
    }
}

/// CEF's settings for PROFILE, its pages reading LANGUAGES (a stored
/// preference would win: [`Process`] sets it again once CEF is up).
fn settings(profile: &Path, languages: Option<&str>) -> Settings {
    let path = |path: &Path| CefString::from(path.to_string_lossy().as_ref());
    if let Some(languages) = languages {
        let _ = LANGUAGES.set(languages.to_owned());
    }
    let settings = Settings {
        accept_language_list: CefString::from(languages.unwrap_or_default()),
        windowless_rendering_enabled: 1,
        no_sandbox: 0,
        root_cache_path: path(profile),
        cache_path: path(profile),
        log_file: path(&profile.join("cef.log")),
        log_severity: LogSeverity::WARNING,
        ..Settings::default()
    };
    #[cfg(target_os = "macos")]
    let settings = macos_settings(settings);
    settings
}

/// macOS: the staged bundle ([`romacs_browser_proto::stage`]): this
/// program the browser's, its helper app every subprocess's, and the
/// framework the one linked into it, by its real path. The sandbox runs
/// unless the session passed `--no-sandbox` (`romacs-browser-sandbox`).
#[cfg(target_os = "macos")]
fn macos_settings(settings: Settings) -> Settings {
    use romacs_browser_proto::stage;
    let path = |path: &Path| CefString::from(path.to_string_lossy().as_ref());
    let exe = std::env::current_exe().unwrap_or_default();
    let frameworks = stage::frameworks(&exe, false);
    let framework = frameworks.join(stage::FRAMEWORK);
    let framework = std::fs::canonicalize(&framework).unwrap_or(framework);
    let bundle = frameworks.parent().and_then(Path::parent).unwrap_or(Path::new("/"));
    Settings {
        browser_subprocess_path: path(&stage::subprocess_program(&exe)),
        framework_dir_path: path(&framework),
        main_bundle_path: path(bundle),
        ..settings
    }
}

/// The line that says why CEF refused to initialise with CODE, its result
/// code; a locked PROFILE's starts with `profile-locked:`.
fn init_failure(code: i32, profile: &Path) -> String {
    let locked = [cef::sys::cef_resultcode_t::CEF_RESULT_CODE_PROFILE_IN_USE, cef::sys::cef_resultcode_t::CEF_RESULT_CODE_NORMAL_EXIT_PROCESS_NOTIFIED];
    if locked.iter().any(|known| *known as i32 == code) {
        return format!("profile-locked: the profile {} is in use by another process (CEF result {code})", profile.display());
    }
    if code == cef::sys::cef_resultcode_t::CEF_RESULT_CODE_INVALID_SANDBOX_STATE as i32 {
        return format!("init-failed: the sandbox could not start (CEF result {code})");
    }
    format!("init-failed: libcef refused to initialise (CEF result {code}); its log is {}", profile.join("cef.log").display())
}

/// CEF's view of a command line: C strings the arguments point into.
struct CefArgs {
    _strings: Vec<CString>,
    _pointers: Vec<*mut c_char>,
    args: MainArgs,
}

impl CefArgs {
    fn new(argv: Vec<OsString>) -> Self {
        // An argument from the kernel holds no NUL.
        let strings: Vec<CString> = argv.into_iter().filter_map(|arg| CString::new(arg.into_vec()).ok()).collect();
        let mut pointers: Vec<*mut c_char> = strings.iter().map(|arg| arg.as_ptr().cast_mut()).collect();
        let main = MainArgs { argc: i32::try_from(pointers.len()).unwrap_or(i32::MAX), argv: pointers.as_mut_ptr() };
        Self { _strings: strings, _pointers: pointers, args: main }
    }

    fn get(&self) -> &MainArgs { &self.args }
}

/// Append a Chromium feature to a comma-separated feature list switch
/// (`enable-features` or `disable-features`) without discarding entries
/// already present.
fn append_feature(command_line: &CommandLine, switch: &str, feature: &str) {
    let switch = CefString::from(switch);
    let current = CefString::from(&command_line.switch_value(Some(&switch))).to_string();
    let name = feature.split([':', '<']).next().unwrap_or(feature);
    if current.split(',').any(|entry| entry.trim().split([':', '<']).next() == Some(name)) {
        return;
    }
    let next = if current.is_empty() { feature.to_owned() } else { format!("{current},{feature}") };
    command_line.append_switch_with_value(Some(&switch), Some(&CefString::from(next.as_str())));
}

wrap_app! {
    struct HelperApp;
    impl App {
        /// Pages scroll without animation: Chromium drops a keyboard scroll
        /// that arrives as the last one's smooth-scroll animation ends, so
        /// End then Home lost the Home. HTTP credentials are the session's
        /// to ask (`dialogs.rs`): without its switch Chrome's own login
        /// prompt takes them, which a windowless page cannot show. FedCM's
        /// native account-picker bubble assumes a Chrome browser window and
        /// dereferences NULL in windowless mode, crashing the helper.
        /// Overlay scrollbars stay hidden at rest and appear only while
        /// scrolling, without reserving a permanent layout gutter.
        fn on_before_command_line_processing(&self, process_type: Option<&CefString>, command_line: Option<&mut CommandLine>) {
            let browser = process_type.is_none_or(|kind| kind.to_string().is_empty());
            if let (true, Some(command_line)) = (browser, command_line) {
                for switch in ["disable-smooth-scrolling", "disable-chrome-login-prompt"] {
                    command_line.append_switch(Some(&CefString::from(switch)));
                }
                // macOS: no Keychain prompt for an unsigned helper, which
                // asks again whenever its build changes; cookies are
                // encrypted with a fixed key.
                #[cfg(target_os = "macos")]
                command_line.append_switch(Some(&CefString::from("use-mock-keychain")));
                append_feature(command_line, "enable-features", "OverlayScrollbar:mode/overlay");
                append_feature(command_line, "disable-features", "FedCm");
            }
        }
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> { Some(Process::new()) }
        fn render_process_handler(&self) -> Option<RenderProcessHandler> { Some(render::handler()) }
    }
}

/// The languages the pages read, from `--lang` (`args::accept_languages`).
static LANGUAGES: std::sync::OnceLock<String> = std::sync::OnceLock::new();

wrap_browser_process_handler! {
    struct Process;
    impl BrowserProcessHandler {
        /// The profile keeps the pages' languages as first set; set them
        /// again to this start's `--lang` (`intl.accept_languages`).
        fn on_context_initialized(&self) {
            let (Some(languages), Some(context), Some(mut value)) = (LANGUAGES.get(), cef::request_context_get_global_context(), cef::value_create()) else { return };
            value.set_string(Some(&CefString::from(languages.as_str())));
            let mut error = CefString::default();
            if context.set_preference(Some(&CefString::from("intl.accept_languages")), Some(&mut value), Some(&mut error)) == 0 {
                eprintln!("romacs-browser: the pages' languages stay as the profile has them: {error}");
            }
        }

        /// A second helper on this profile notified this one and exits;
        /// this one opens nothing for it.
        fn on_already_running_app_relaunch(&self, _command_line: Option<&mut CommandLine>,
                                           _current_directory: Option<&CefString>) -> ::std::os::raw::c_int {
            1
        }
    }
}

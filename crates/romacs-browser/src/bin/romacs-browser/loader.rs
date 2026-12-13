//! macOS: the helper opens the CEF framework itself, as CEF's own library
//! loader does, rather than linking it: the macOS sandbox must start in a
//! subprocess before the framework is loaded. The helper runs from the
//! staged bundle (`romacs_browser_proto::stage`): the browser process
//! from `romacs-browser.app/Contents/MacOS`, its subprocesses from the
//! helper app in `Contents/Frameworks`, beside the framework. The browser
//! process holds its stage's lock shared while it runs, so no session
//! removes the stage from under it.

use std::ffi::{CString, OsString, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use romacs_browser_proto::stage;

// SAFETY: UNSAFE(the build's trampolines and the system's loader; libloading's API is unsafe as well, and fills no trampoline)
// `romacs_cef_load` is build.rs's C, `dlopen`/`dlsym`/`dlerror` dlfcn.h's.
unsafe extern "C" {
    fn romacs_cef_load(path: *const c_char) -> *mut c_void;
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

/// dlfcn.h's `RTLD_LAZY | RTLD_LOCAL | RTLD_FIRST`.
const OPEN: c_int = 0x1 | 0x4 | 0x100;

/// Whether ARGS are a subprocess's: Chromium gives each its `--type`.
fn subprocess(args: &[OsString]) -> bool { args.iter().any(|arg| arg.as_bytes().starts_with(b"--type=")) }

/// Start the sandbox in a subprocess that has one (Chromium decides from
/// ARGS), then open the framework. The sandbox's handle is kept for the
/// process's life, and so is the browser process's hold on its stage.
/// It runs first in `main`, before any other thread exists.
///
/// # Errors
/// What the system's loader or the sandbox said.
pub fn load(args: &[OsString]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|error| format!("the helper's own path: {error}"))?;
    let subprocess = subprocess(args);
    if !subprocess {
        hold_stage(&exe);
    }
    let frameworks = stage::frameworks(&exe, subprocess);
    if subprocess && !args.iter().any(|arg| arg.as_bytes() == b"--no-sandbox") {
        sandbox(&frameworks.join(stage::SANDBOX_LIBRARY), args)?;
    }
    let library = frameworks.join(stage::FRAMEWORK).join("Chromium Embedded Framework");
    let path = c_path(&library)?;
    // SAFETY: UNSAFE(opening a library by path; libloading would not fill the build's trampolines)
    // PATH is a NUL-terminated string that outlives the call. The loader
    // writes the trampolines' own pointers, unsynchronised: this runs
    // first in `main`, before any other thread calls a `cef_*` function.
    if unsafe { romacs_cef_load(path.as_ptr()) }.is_null() {
        return Err(format!("cannot load {}: {}", library.display(), last_error()));
    }
    Ok(())
}

/// Start the macOS sandbox from LIBRARY (`libcef_sandbox.dylib`) with
/// ARGS, the process's own.
fn sandbox(library: &Path, args: &[OsString]) -> Result<(), String> {
    let path = c_path(library)?;
    let strings: Vec<CString> = args.iter().filter_map(|arg| CString::new(arg.as_bytes()).ok()).collect();
    let mut pointers: Vec<*mut c_char> = strings.iter().map(|arg| arg.as_ptr().cast_mut()).collect();
    let count = c_int::try_from(pointers.len()).map_err(|error| error.to_string())?;
    // SAFETY: UNSAFE(the sandbox library is CEF's C; no crate in Cargo.lock binds it)
    // PATH and the symbol name are NUL-terminated; a found symbol is
    // `cef_sandbox_mac.h`'s `void *cef_sandbox_initialize(int, char **)`,
    // given ARGV's pointers, which outlive the call. The context it
    // returns lives as long as the process, so it is never destroyed.
    let context = unsafe {
        let handle = dlopen(path.as_ptr(), OPEN);
        let symbol = if handle.is_null() { std::ptr::null_mut() } else { dlsym(handle, c"cef_sandbox_initialize".as_ptr()) };
        if symbol.is_null() {
            return Err(format!("cannot load the sandbox from {}: {}", library.display(), last_error()));
        }
        let initialize: unsafe extern "C" fn(c_int, *mut *mut c_char) -> *mut c_void = std::mem::transmute(symbol);
        initialize(count, pointers.as_mut_ptr())
    };
    if context.is_null() { Err("the sandbox did not start".to_owned()) } else { Ok(()) }
}

/// Hold the lock of the stage the browser program EXE runs from, shared,
/// for the process's life: a session prunes only stages whose lock it can
/// take. A helper run from no stage holds nothing.
fn hold_stage(exe: &Path) {
    static HELD: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();
    let Ok(file) = std::fs::File::open(stage::lock_path(exe)) else { return };
    if file.lock_shared().is_ok() {
        let _ = HELD.set(file);
    }
}

fn c_path(path: &Path) -> Result<CString, String> { CString::new(path.as_os_str().as_bytes()).map_err(|error| error.to_string()) }

/// The system loader's last error.
fn last_error() -> String {
    // SAFETY: UNSAFE(dlerror's C string; no crate in Cargo.lock reads one safely)
    // `dlerror` returns NULL or a NUL-terminated string valid until the
    // next dl call on this thread, copied at once.
    unsafe {
        let error = dlerror();
        if error.is_null() { "no reason given".to_owned() } else { std::ffi::CStr::from_ptr(error).to_string_lossy().into_owned() }
    }
}

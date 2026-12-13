# crates/romacs-browser
The browser helper: the one process that loads libcef. A session starts it
staged beside the user's CEF, drives its pages over one control socket, and
Chromium runs it again as each subprocess.

## Boundary
- Romacs ships no CEF or Widevine CDM: it uses the user's. Only the binary
  links libcef (to the build's stub; macOS's `loader.rs` opens it); library and tests name none of its symbols.
- Records and staging (`stage`) are `crates/romacs-browser-proto`'s; the
  bindings `crates/vendor/cef` and `crates/vendor/cef-dll-sys`; macOS's bundle: `crates/romacs-browser-proto/src/stage`.
- No GPU code: the Wayland endpoint (`crates/romacs-browser/src/display.rs`)
  advertises the render node and formats the session's `Display` names; macOS paints in shared memory.

## Contracts
- `romacs-browser --control-fd N --profile DIR` and `--headless` or
  `--frames-fd M`; the rest is CEF's. Exits: `romacs_browser_proto::exit`.
  Stderr lines start `profile-locked:`, `init-failed:`, `display-missing:`
  (a framed helper's first request was no `Display`), `display-failed:`,
  or `frames-closed:`.
- The first libcef call in every process is `cef_api_hash(15100, 0)`.
- A reply over a record's size is sent as a failed call saying so.
- A page's pending state is pushed before each of its events, changed
  state at most once per loop turn. Requests wait in one queue: a start
  (not `chrome-error:`) serves the oldest, a failure the one of its URL
  else the oldest, a fragment move the oldest of its URL; each end echoes
  that serial. An error page ends as its failed load, or nothing once a
  newer request came; a replaced request's abort ends nothing. With none
  waiting, the state before the end says loading ended.
- A framed page paints at most 120 a second (macOS: 60, its damaged rows in bands), a popup widget at its last
  `OnPopupSize` origin; each waits 50 ms at most for its ack, else is dropped.
  A failed frame socket closes for good; at exit: `frames: sent= acked= dropped=`.

## Tests
- `cargo test --offline -p romacs-browser`: units, the staged helper (`crates/romacs-browser/tests/helper.rs`);
  lacking `/usr/lib/cef`, a Vulkan GPU or an Xvfb (`ROMACS_TEST_XVFB`) prints `skipped:`.

## Traps
- libcef must come before libc in the binary's needed list (`ffi.rs`'s
  `#[link]`): its `close` finds libc's through `dlsym(RTLD_NEXT)`.
- No CEF call while the UI thread's state is borrowed (`state::with`): CEF
  calls handlers back from inside its calls.
- Copying the helper while another thread forks can fail its exec with
  ETXTBSY: stage and spawn under one lock.
- `PR_SET_PDEATHSIG` fires when the spawning thread ends: spawn from a
  thread that lives as long as the session.
- Chromium drops input to a document it has not painted: `hold.rs` holds a
  page's input, and all after it, from a main-frame load start to its paint.
- A script's `.focus()` raises no `OnVirtualKeyboardRequested`;
  `OnFocusedNodeChanged` in the render process (`render.rs`) reports all.
- Chromium on Ozone Wayland waits forever without `wl_compositor` and a
  `wl_output` whose `done` came, and paints nothing without DMA-BUF feedback.
- Without `disable-chrome-login-prompt`, Chrome's own prompt takes HTTP auth.

## Decisions
- 2026-12-03: headless is `--ozone-platform=headless --use-angle=swiftshader`;
  without the second the GPU process fails, retried, on a missing X display.
- 2026-12-04: popups are real pages linked to their opener (`popups.rs`), ids
  past each helper's own `PopupIds` base; widgets: `crates/romacs-display-runtime/src/external_frames/popup.rs`.
- 2026-12-03: `WAYLAND_DISPLAY` is set before any thread runs: it alone
  points Chromium at the endpoint. `DISPLAY` and the session bus stay.

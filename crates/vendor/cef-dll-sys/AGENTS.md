# crates/vendor/cef-dll-sys
cef-rs's `cef-dll-sys` at CEF 151, cut to x86-64 and aarch64 Linux, aarch64 macOS
and the CEF API floor (15100); `ROMACS.md` says what was taken and changed.

## Boundary
- Its one user is `crates/romacs-browser`, the browser helper. Nothing else
  in the workspace may depend on it.
- It builds and links nothing: on Linux the helper links the user's libcef
  (to a stub at build time); on macOS it opens the user's framework.

## Contracts
- The layouts are C's at API 15100, never the experimental API's: a newer
  libcef serves them only so. A field or method added after 15100 is
  removed here, with its layout assertion.

## Tests
- `cargo test --offline -p romacs-browser --test layout` holds every size
  and offset bindgen asserted to the C headers at 15100 (macOS's given
  `ROMACS_CEF_HEADERS`). `--test helper` runs the helper against
  `/usr/lib/cef` when it is there; on macOS `--test macos_helper` runs a
  staged bundle given `ROMACS_TEST_CEF`.

## Decisions
- 2026-12-03: vendored rather than taken from crates.io, whose build script
  downloads CEF and whose bindings carry the experimental API.

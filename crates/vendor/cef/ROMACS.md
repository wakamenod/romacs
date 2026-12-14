# cef 151.0.0+151.3.11, as Romacs carries it

From crates.io (`tauri-apps/cef-rs`, Apache-2.0 OR MIT): safe Rust types
and the `wrap_*!` macros over `crates/vendor/cef-dll-sys`. The browser
helper (`crates/romacs-browser`) is its one user.

## What was kept

`src/lib.rs`, `rc.rs`, `string.rs`, `window_info.rs`,
the x86-64 and aarch64 Linux bindings
(`src/bindings/linux_gnu.rs`), the aarch64 macOS ones
(`src/bindings/macos_aarch64.rs`, upstream's `aarch64_apple_darwin.rs`)
and `README.md`.
The published crate carries no licence text; its manifest, kept, names
Apache-2.0 OR MIT.

## Changes

- All optional features and unused upstream helper modules are gone: `args`,
  `wrapper/` (`message_router`, `resource_manager`, `zip_archive`, etc.),
  `sandbox`, `build-util` (cargo_metadata, clap, the `bundle-cef-app` binary,
  `build_util/`), `accelerated_osr` (wgpu, ash, the texture importers in
  `osr_texture_import/`), `dox`, `linux-x11`, and the macOS modules
  (`application_mac`, `library_loader`, `sandbox`): the helper loads the
  framework and starts a subprocess's sandbox itself
  (`crates/romacs-browser/src/bin/romacs-browser/loader.rs`).
- The bindings of the other five targets are gone; another target is a
  `compile_error!`. Upstream's `x86_64_unknown_linux_gnu.rs` and
  `aarch64_unknown_linux_gnu.rs` are identical, so one `linux_gnu.rs`
  serves both. The tests, which need a CEF (`src/string.rs`'s and the
  bindings module's), are gone.
- Cut to the API floor with `crates/vendor/cef-dll-sys`: `BrowserSettings`
  has no `ax_viewport_collapse`, and `ImplBrowserHost` no
  `set_ax_viewport_collapse`, on Linux and macOS alike.

# crates/romacs-browser-proto/src/stage
macOS's stage: the unsigned browser bundle the helper runs from, its
subprocesses' helper app and a copy of the user's CEF framework.

## Boundary
- It copies and writes under the stage root alone; the user's CEF is read,
  never changed. Linux's stage is `crates/romacs-browser-proto/src/stage.rs`'s.

## Contracts
- The bundle's identifier is `BUNDLE_ID` (org.romacs.browser), its helper
  app's `HELPER_APP_ID` (org.romacs.browser.helper). Changing either is a
  new app to macOS: its keychain items and permissions are left behind.
- A stage is used whole or not at all: its manifest is written last, and a
  stage that lost a file is passed over, never removed while it may run.
- The helper's browser process holds its stage's lock file shared for its
  life (`crates/romacs-browser/src/bin/romacs-browser/loader.rs`).

## Tests
- `cargo test --offline -p romacs-browser-proto` stages stand-in runtimes;
  `cargo test --offline -p romacs-browser --test macos_helper` runs a real
  staged bundle given `ROMACS_TEST_CEF`.

## Decisions
- 2026-12-13: the bundle is unsigned. CEF's sandbox runs anyway
  (`romacs-browser-sandbox` turns it off), and the helper uses a mock
  keychain, so no prompt comes with each build. Its cookie key is a
  constant: dropping the mock keychain later makes every profile's cookies
  unreadable, and logs users out.

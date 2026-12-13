//! The browser helper's parts that need no libcef, so they build and test
//! anywhere: its argument contract ([`args`]), the ABI it checks for
//! ([`abi`]), its control channel ([`control`]), the CDP messages it frames
//! ([`cdp`]), its input hold ([`hold`]), its viewport arithmetic ([`view`]),
//! the display a framed helper's Chromium draws for ([`display`]), the
//! socket its paints go out on ([`frames`]), the names of what a page asks
//! permission for ([`permissions`]), and the Widevine CDM it points
//! Chromium at ([`widevine`]). The binary (`src/bin/romacs-browser`)
//! is what links libcef and drives it.

pub mod abi;
pub mod adblock;
pub mod args;
pub mod cdp;
pub mod control;
#[cfg(target_os = "linux")]
pub mod display;
pub mod frames;
pub mod hold;
pub mod permissions;
pub mod view;
pub mod widevine;

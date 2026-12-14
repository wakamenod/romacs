#![doc = include_str!("../README.md")]

pub mod rc;
pub mod string;
pub mod window_info;

#[rustfmt::skip]
mod bindings;
pub use bindings::*;

pub use rc::Rc as _;

pub use cef_dll_sys as sys;

#[cfg(not(any(
    all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64"),
)))]
compile_error!("Romacs carries the CEF bindings for x86-64 and aarch64 Linux and aarch64 macOS only");

pub const SEEK_SET: i32 = 0;
pub const SEEK_CUR: i32 = 1;
pub const SEEK_END: i32 = 2;

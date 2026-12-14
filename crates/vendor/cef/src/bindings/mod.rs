#[cfg(target_os = "linux")]
mod linux_gnu;
#[cfg(target_os = "linux")]
pub use linux_gnu::*;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod macos_aarch64;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use macos_aarch64::*;

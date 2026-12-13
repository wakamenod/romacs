use std::ffi::{OsStr, OsString};
use std::path::Path;
#[cfg(any(target_os = "linux", test))]
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PixelPolicy {
    Logical,
    Physical,
}

impl PixelPolicy {
    pub(super) fn effective_scale(self, compositor_scale: f64) -> f64 {
        match self {
            Self::Logical => compositor_scale,
            // Fontconfig already accounts for X11 DPI.
            Self::Physical => 1.0,
        }
    }
}

#[derive(Debug)]
/// The backend and display name selected at native GUI startup.
pub struct DisplaySelection {
    name: OsString,
    backend: Backend,
}

/// Wayland and X11 are Linux's; tests of the selection rule (`select`)
/// build them everywhere.
#[derive(Debug)]
enum Backend {
    #[cfg(any(target_os = "linux", test))]
    Wayland(PathBuf),
    #[cfg(any(target_os = "linux", test))]
    X11,
    /// macOS's one window server, through winit's AppKit backend.
    #[cfg(target_os = "macos")]
    AppKit,
}

impl DisplaySelection {
    /// Select the native display for this launch. An explicit socket is
    /// authoritative even when opening it will fail.
    ///
    /// # Errors
    /// A relative explicit socket needs `XDG_RUNTIME_DIR`. Without an
    /// explicit socket, either a Wayland socket or an X11 name must exist.
    #[cfg(target_os = "linux")]
    pub fn from_env(explicit_wayland: Option<&OsStr>) -> Result<Self, String> {
        use std::os::unix::fs::FileTypeExt;

        let runtime = std::env::var_os("XDG_RUNTIME_DIR");
        let resolve = |name: &OsStr| {
            let path = Path::new(name);
            if path.is_absolute() {
                Some(path.to_owned())
            } else {
                runtime.as_ref().map(|dir| Path::new(dir).join(path))
            }
        };
        let explicit = explicit_wayland
            .map(|name| {
                resolve(name)
                    .map(|path| (name, path))
                    .ok_or("XDG_RUNTIME_DIR is required for a relative Wayland socket")
            })
            .transpose()?;
        if explicit.is_some() {
            return select(explicit, None, None);
        }
        let wayland = std::env::var_os("WAYLAND_DISPLAY");
        let available = wayland.as_deref().and_then(|name| {
            let path = resolve(name)?;
            std::fs::metadata(&path)
                .ok()?
                .file_type()
                .is_socket()
                .then_some((name, path))
        });
        let x11 = std::env::var_os("DISPLAY");
        select(None, available, x11.as_deref())
    }

    /// macOS has one window server, whatever the environment says (an
    /// XQuartz `DISPLAY` included): AppKit's. A Wayland socket, which only
    /// a Linux compositor serves, is refused.
    ///
    /// # Errors
    /// An explicit Wayland socket is given.
    #[cfg(target_os = "macos")]
    pub fn from_env(explicit_wayland: Option<&OsStr>) -> Result<Self, String> {
        if let Some(socket) = explicit_wayland {
            return Err(format!("Cannot use Wayland socket {}: macOS has no Wayland compositor", socket.to_string_lossy()));
        }
        Ok(Self { name: "macos".into(), backend: Backend::AppKit })
    }

    #[must_use]
    pub fn name(&self) -> &OsStr {
        &self.name
    }

    #[must_use]
    pub fn wayland_socket(&self) -> Option<&Path> {
        match &self.backend {
            #[cfg(any(target_os = "linux", test))]
            Backend::Wayland(path) => Some(path),
            #[cfg(any(target_os = "linux", test))]
            Backend::X11 => None,
            #[cfg(target_os = "macos")]
            Backend::AppKit => None,
        }
    }

    #[must_use]
    pub fn pgtk_display_class(&self) -> &'static str {
        match self.backend {
            #[cfg(any(target_os = "linux", test))]
            Backend::Wayland(_) => "GdkWaylandDisplay",
            #[cfg(any(target_os = "linux", test))]
            Backend::X11 => "GdkX11Display",
            // GDK's class on macOS.
            #[cfg(target_os = "macos")]
            Backend::AppKit => "GdkQuartzDisplay",
        }
    }

    pub(crate) fn pixel_policy(&self) -> PixelPolicy {
        match self.backend {
            #[cfg(any(target_os = "linux", test))]
            Backend::Wayland(_) => PixelPolicy::Logical,
            #[cfg(any(target_os = "linux", test))]
            Backend::X11 => PixelPolicy::Physical,
            // AppKit lays windows out in points, as Wayland does in logical
            // pixels: a Retina screen's scale is 2.
            #[cfg(target_os = "macos")]
            Backend::AppKit => PixelPolicy::Logical,
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn select(
    explicit: Option<(&OsStr, PathBuf)>,
    available_wayland: Option<(&OsStr, PathBuf)>,
    x11: Option<&OsStr>,
) -> Result<DisplaySelection, String> {
    if let Some((name, socket)) = explicit.or(available_wayland) {
        return Ok(DisplaySelection {
            name: name.to_owned(),
            backend: Backend::Wayland(socket),
        });
    }
    if let Some(name) = x11.filter(|name| !name.is_empty()) {
        return Ok(DisplaySelection {
            name: name.to_owned(),
            backend: Backend::X11,
        });
    }
    Err("No display available: WAYLAND_DISPLAY must name a socket or DISPLAY must be set".into())
}

#[cfg(test)]
#[path = "tests/display_selection_test.rs"]
mod tests;

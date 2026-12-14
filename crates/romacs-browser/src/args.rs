//! The helper's command line.
//!
//! A session starts the helper as `romacs-browser --control-fd N --profile
//! DIR` and one of `--headless` and `--frames-fd M`. Every other argument,
//! such as the `--type=...` switches Chromium starts its subprocesses with,
//! is CEF's. A subprocess has none of ours.

use std::ffi::OsString;
use std::path::PathBuf;

/// The switches `--headless` gives CEF: Chromium's headless Ozone platform,
/// with GL drawn by ANGLE on `SwiftShader`, on the CPU. Without the second,
/// the GPU process looks for an X display it must not use, fails, and is
/// restarted until Chromium gives up on it.
pub const HEADLESS: [&str; 2] = ["--ozone-platform=headless", "--use-angle=swiftshader"];

/// Where the browser process's pages are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// With no display at all ([`HEADLESS`]): pages paint nowhere.
    Headless,
    /// On the GPU, against the helper's own Wayland endpoint, each paint
    /// sent on the frame socket with this descriptor.
    Frames(i32),
}

/// What a session asks of the browser process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    /// The control socket's descriptor.
    pub control_fd: i32,
    /// CEF's root cache directory: the profile, locked while in use.
    pub profile: PathBuf,
    pub mode: Mode,
}

/// A command line split between the helper and CEF.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    /// The session's arguments; `None` in a subprocess.
    pub ours: Option<Args>,
    /// The program name and every argument that is not ours.
    pub cef: Vec<OsString>,
}

/// Split ARGV, the program name first.
///
/// # Errors
/// One of `--control-fd` and `--profile` without the other, or without its
/// value, a descriptor that is not a number, or not exactly one of
/// `--headless` and `--frames-fd`.
pub fn parse(argv: impl IntoIterator<Item = OsString>) -> Result<Invocation, String> {
    let mut argv = argv.into_iter();
    let mut cef: Vec<OsString> = argv.next().into_iter().collect();
    let (mut control_fd, mut profile, mut headless, mut frames_fd) = (None, None, false, None);
    while let Some(arg) = argv.next() {
        match arg.to_str() {
            Some("--control-fd") => control_fd = Some(descriptor("--control-fd", argv.next())?),
            Some("--frames-fd") => frames_fd = Some(descriptor("--frames-fd", argv.next())?),
            Some("--profile") => profile = Some(PathBuf::from(argv.next().ok_or("--profile needs a directory")?)),
            Some("--headless") => headless = true,
            _ => cef.push(arg),
        }
    }
    let ours = match (control_fd, profile) {
        (Some(control_fd), Some(profile)) => Some(Args { control_fd, profile, mode: mode(headless, frames_fd)? }),
        (None, None) if !headless && frames_fd.is_none() => None,
        _ => return Err("the browser process needs both --control-fd N and --profile DIR".into()),
    };
    Ok(Invocation { ours, cef })
}

/// The languages pages are told the user reads (`Accept-Language`,
/// `navigator.languages`), for the last `--lang=LOCALE` among CEF's
/// switches CEF: LOCALE, its language alone, then English, as Chrome
/// lists them; None without one.
#[must_use]
pub fn accept_languages(cef: &[OsString]) -> Option<String> {
    let locale = cef.iter().rev().find_map(|arg| arg.to_str()?.strip_prefix("--lang="))?.trim();
    if locale.is_empty() || locale.contains([',', ' ']) {
        return None;
    }
    let mut list = vec![locale];
    if let Some((language, _)) = locale.split_once(['-', '_']) {
        list.push(language);
    }
    if !list.contains(&"en") {
        list.extend(["en-US", "en"]);
    }
    list.dedup();
    Some(list.join(","))
}

/// The descriptor VALUE gives SWITCH.
fn descriptor(switch: &str, value: Option<OsString>) -> Result<i32, String> {
    let value = value.ok_or_else(|| format!("{switch} needs a descriptor"))?;
    value.to_str().and_then(|n| n.parse::<i32>().ok()).filter(|n| *n >= 0)
        .ok_or_else(|| format!("{switch}: {} is not a descriptor", value.to_string_lossy()))
}

fn mode(headless: bool, frames_fd: Option<i32>) -> Result<Mode, String> {
    match (headless, frames_fd) {
        (true, None) => Ok(Mode::Headless),
        (false, Some(fd)) => Ok(Mode::Frames(fd)),
        (true, Some(_)) => Err("--headless draws nowhere, so it takes no --frames-fd".into()),
        (false, None) => Err("the browser process needs --frames-fd N to send its paints to, or --headless".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(line: &str) -> Result<Invocation, String> { parse(line.split(' ').map(OsString::from)) }

    #[test]
    fn a_session_command_line_is_ours() {
        let invocation = split("helper --control-fd 3 --profile /p --headless --lang=fr").expect("parsed");
        assert_eq!(invocation.ours, Some(Args { control_fd: 3, profile: "/p".into(), mode: Mode::Headless }));
        assert_eq!(invocation.cef, ["helper", "--lang=fr"]);
        let framed = split("helper --frames-fd 4 --control-fd 3 --profile /p").expect("parsed");
        assert_eq!(framed.ours, Some(Args { control_fd: 3, profile: "/p".into(), mode: Mode::Frames(4) }));
    }

    #[test]
    fn the_pages_languages_follow_the_locale() {
        let languages = |line: &str| accept_languages(&split(line).expect("parsed").cef);
        assert_eq!(languages("helper --lang=ja-JP").as_deref(), Some("ja-JP,ja,en-US,en"));
        assert_eq!(languages("helper --lang=fr --lang=en-GB").as_deref(), Some("en-GB,en"));
        assert_eq!(languages("helper --lang=en").as_deref(), Some("en"));
        assert_eq!(languages("helper --type=gpu"), None);
        assert_eq!(languages("helper --lang="), None);
    }

    #[test]
    fn a_subprocess_command_line_is_all_cef() {
        let invocation = split("helper --type=renderer --lang=fr").expect("parsed");
        assert_eq!(invocation.ours, None);
        assert_eq!(invocation.cef, ["helper", "--type=renderer", "--lang=fr"]);
    }

    #[test]
    fn half_a_session_command_line_is_refused() {
        assert!(split("helper --control-fd 3").is_err());
        assert!(split("helper --profile /p").is_err());
        assert!(split("helper --control-fd x --profile /p").is_err());
        assert!(split("helper --headless").is_err());
        assert!(split("helper --frames-fd 4").is_err());
    }

    #[test]
    fn a_session_names_exactly_one_place_to_draw() {
        assert!(split("helper --control-fd 3 --profile /p").is_err());
        assert!(split("helper --control-fd 3 --profile /p --headless --frames-fd 4").is_err());
        assert!(split("helper --control-fd 3 --profile /p --frames-fd -1").is_err());
    }
}

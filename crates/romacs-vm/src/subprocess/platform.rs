//! What differs between Linux and macOS under the process mechanics: the
//! signal table (gnulib `sig2str`'s names and `signal-process`'s), the
//! terminal modes a pty child clears, and how a send raises no SIGPIPE.
//!
//! macOS has no real-time signals and numbers its 31 signals BSD's way
//! (EMT, INFO; no PWR, STKFLT or POLL), as GNU's build there names them. It
//! has no `MSG_NOSIGNAL`: every socket Romacs makes there carries `SO_NOSIGPIPE`
//! instead (host/platform.rs), so a send needs no flag.
use rustix::termios::{InputModes, OutputModes};

/// IUCLC, which macOS's termios lacks: nothing to clear there.
#[cfg(target_os = "linux")]
pub(super) const IUCLC: InputModes = InputModes::IUCLC;
#[cfg(target_os = "macos")]
pub(super) const IUCLC: InputModes = InputModes::empty();

/// OLCUC, which macOS's termios lacks: nothing to clear there.
#[cfg(target_os = "linux")]
pub(super) const OLCUC: OutputModes = OutputModes::OLCUC;
#[cfg(target_os = "macos")]
pub(super) const OLCUC: OutputModes = OutputModes::empty();

/// TIOCSCTTY as ioctl's request type.
#[cfg(target_os = "linux")]
pub(super) const TIOCSCTTY: libc::c_ulong = libc::TIOCSCTTY;
#[cfg(target_os = "macos")]
pub(super) const TIOCSCTTY: libc::c_ulong = libc::TIOCSCTTY as libc::c_ulong;

/// The flags a send takes so that a closed peer raises no SIGPIPE.
#[cfg(target_os = "linux")]
pub(super) const NO_SIGPIPE: rustix::net::SendFlags = rustix::net::SendFlags::NOSIGNAL;
#[cfg(target_os = "macos")]
pub(super) const NO_SIGPIPE: rustix::net::SendFlags = rustix::net::SendFlags::empty();

/// gnulib sig2str's name for SIGNUM on GNU/Linux: the first name its table
/// gives the number, or RTMIN+N / RTMAX-N in the real-time range.
#[cfg(target_os = "linux")]
pub(crate) fn signal_name(signum: i32) -> Option<String> {
    const NAMES: [&str; 32] = ["EXIT", "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "BUS", "FPE", "KILL", "USR1", "SEGV",
        "USR2", "PIPE", "ALRM", "TERM", "STKFLT", "CHLD", "CONT", "STOP", "TSTP", "TTIN", "TTOU", "URG", "XCPU", "XFSZ",
        "VTALRM", "PROF", "WINCH", "POLL", "PWR", "SYS"];
    if let Some(name) = usize::try_from(signum).ok().and_then(|i| NAMES.get(i)) { return Some((*name).into()); }
    let (min, max) = (libc::SIGRTMIN(), libc::SIGRTMAX());
    if !(min..=max).contains(&signum) { return None; }
    Some(if signum <= min + (max - min) / 2 {
        if signum == min { "RTMIN".into() } else { format!("RTMIN+{}", signum - min) }
    } else if signum == max { "RTMAX".into() } else { format!("RTMAX-{}", max - signum) })
}

/// gnulib sig2str's name for SIGNUM on macOS: the first name its table
/// gives the number.
#[cfg(target_os = "macos")]
pub(crate) fn signal_name(signum: i32) -> Option<String> {
    const NAMES: [&str; 32] = ["EXIT", "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "EMT", "FPE", "KILL", "BUS", "SEGV",
        "SYS", "PIPE", "ALRM", "TERM", "URG", "STOP", "TSTP", "CONT", "CHLD", "TTIN", "TTOU", "IO", "XCPU", "XFSZ",
        "VTALRM", "PROF", "WINCH", "INFO", "USR1", "USR2"];
    usize::try_from(signum).ok().and_then(|i| NAMES.get(i)).map(|name| (*name).into())
}

/// `SIGNUM_BOUND`: the largest signal number.
#[cfg(target_os = "linux")]
pub(crate) fn signal_bound() -> i32 { libc::SIGRTMAX() }

/// `SIGNUM_BOUND`: the largest signal number, `NSIG` - 1.
#[cfg(target_os = "macos")]
pub(crate) fn signal_bound() -> i32 { libc::SIGUSR2 }

/// Signal names GNU's `signal-process` accepts (sysdep.c sys_siglist order).
#[cfg(target_os = "linux")]
pub(crate) fn signal_number(name: &str) -> Option<i32> {
    let name = name.strip_prefix("SIG").or_else(|| name.strip_prefix("sig")).unwrap_or(name);
    Some(match name.to_ascii_uppercase().as_str() {
        "HUP" => libc::SIGHUP, "INT" => libc::SIGINT, "QUIT" => libc::SIGQUIT, "ILL" => libc::SIGILL,
        "ABRT" | "IOT" => libc::SIGABRT, "TRAP" => libc::SIGTRAP, "EMT" => return None,
        "FPE" => libc::SIGFPE, "KILL" => libc::SIGKILL, "BUS" => libc::SIGBUS, "SEGV" => libc::SIGSEGV,
        "SYS" => libc::SIGSYS, "PIPE" => libc::SIGPIPE, "ALRM" => libc::SIGALRM, "TERM" => libc::SIGTERM,
        "URG" => libc::SIGURG, "STOP" => libc::SIGSTOP, "TSTP" => libc::SIGTSTP, "CONT" => libc::SIGCONT,
        "CHLD" | "CLD" => libc::SIGCHLD, "TTIN" => libc::SIGTTIN, "TTOU" => libc::SIGTTOU, "IO" | "POLL" => libc::SIGIO,
        "XCPU" => libc::SIGXCPU, "XFSZ" => libc::SIGXFSZ, "VTALRM" => libc::SIGVTALRM, "PROF" => libc::SIGPROF,
        "WINCH" => libc::SIGWINCH, "USR1" => libc::SIGUSR1, "USR2" => libc::SIGUSR2, "PWR" => libc::SIGPWR,
        _ => return None,
    })
}

/// Signal names GNU's `signal-process` accepts on macOS, with the numbers
/// macOS gives them.
#[cfg(target_os = "macos")]
pub(crate) fn signal_number(name: &str) -> Option<i32> {
    let name = name.strip_prefix("SIG").or_else(|| name.strip_prefix("sig")).unwrap_or(name);
    Some(match name.to_ascii_uppercase().as_str() {
        "HUP" => libc::SIGHUP, "INT" => libc::SIGINT, "QUIT" => libc::SIGQUIT, "ILL" => libc::SIGILL,
        "ABRT" | "IOT" => libc::SIGABRT, "TRAP" => libc::SIGTRAP, "EMT" => libc::SIGEMT,
        "FPE" => libc::SIGFPE, "KILL" => libc::SIGKILL, "BUS" => libc::SIGBUS, "SEGV" => libc::SIGSEGV,
        "SYS" => libc::SIGSYS, "PIPE" => libc::SIGPIPE, "ALRM" => libc::SIGALRM, "TERM" => libc::SIGTERM,
        "URG" => libc::SIGURG, "STOP" => libc::SIGSTOP, "TSTP" => libc::SIGTSTP, "CONT" => libc::SIGCONT,
        "CHLD" | "CLD" => libc::SIGCHLD, "TTIN" => libc::SIGTTIN, "TTOU" => libc::SIGTTOU, "IO" => libc::SIGIO,
        "XCPU" => libc::SIGXCPU, "XFSZ" => libc::SIGXFSZ, "VTALRM" => libc::SIGVTALRM, "PROF" => libc::SIGPROF,
        "WINCH" => libc::SIGWINCH, "INFO" => libc::SIGINFO, "USR1" => libc::SIGUSR1, "USR2" => libc::SIGUSR2,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A signal's name that `signal-process` takes gives its number back
    /// (Linux's STKFLT and real-time names it does not take).
    #[test]
    fn each_signal_name_gives_its_number_back() {
        for signum in 1..=signal_bound() {
            let Some(name) = signal_name(signum) else { continue };
            if let Some(number) = signal_number(&name) { assert_eq!(number, signum, "{name}") }
        }
        assert_eq!(signal_name(libc::SIGKILL).as_deref(), Some("KILL"));
        assert_eq!(signal_number("SIGTERM"), Some(libc::SIGTERM));
    }
}

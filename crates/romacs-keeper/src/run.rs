//! The keeper's command line, and how a session finds and starts one.
//!
//! `romacs-keeper --socket PATH [--foreground]` starts a keeper listening
//! at PATH. Without `--foreground` it detaches first: it starts itself
//! again (`--detached`) in its own session, with no controlling terminal,
//! directory `/` and an empty environment, and the starting process
//! returns once the socket listens. Under systemd the
//! session starts it `--foreground` in a transient user unit of its own, so
//! the end of the session's unit does not take it along.
//!
//! One keeper serves one socket: a lock beside the socket is held for the
//! keeper's life, and a second keeper for the same path exits at once.

use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};

use crate::server::{fresh, Build, Keeper};
use crate::table::Table;

/// The directory a session's sockets live under, as romacs-server.el
/// names it: RUNTIME (`$XDG_RUNTIME_DIR`), else `romacsUID` under
/// TEMPORARY (`$TMPDIR`), else under /tmp, as GNU's server.el falls back:
/// on macOS a directory of the user's own.
#[must_use]
pub fn runtime_base(runtime: Option<PathBuf>, temporary: Option<PathBuf>, uid: u32) -> PathBuf {
    runtime.unwrap_or_else(|| temporary.unwrap_or_else(|| PathBuf::from("/tmp")).join(format!("romacs{uid}")))
}

/// [`runtime_base`] from this process's own environment and effective
/// uid, as `user-uid` gives it to `romacs-server-directory`: what a
/// program outside the session finds the session's sockets under.
#[must_use]
pub fn runtime_dir() -> PathBuf {
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    runtime_base(var("XDG_RUNTIME_DIR"), var("TMPDIR"), rustix::process::geteuid().as_raw())
}

/// The native socket of the Romacs server NAME, under [`runtime_dir`]
/// (`romacs-server-directory`, lisp/session/romacs-server.el).
#[must_use]
pub fn server_socket(name: &str) -> PathBuf { runtime_dir().join("romacs").join(name).join("server.sock") }

/// Refuse a server socket under a directory another user could have made
/// or changed: without `$XDG_RUNTIME_DIR`, each directory from the
/// runtime directory down to SOCKET's must be a real directory, the
/// effective uid's, mode 700, as romacs-server.el makes them. One not
/// there yet passes: nothing listens under it.
///
/// # Errors
/// Which directory is not private, or why it could not be looked at.
pub fn verify_private_dirs(socket: &Path) -> Result<(), String> {
    if std::env::var_os("XDG_RUNTIME_DIR").is_some() { return Ok(()) }
    let base = runtime_dir();
    let uid = rustix::process::geteuid().as_raw();
    for dir in [base.clone(), base.join("romacs"), socket.parent().map(Path::to_path_buf).unwrap_or_default()] {
        let st = match rustix::fs::lstat(&dir) {
            Ok(st) => st,
            Err(rustix::io::Errno::NOENT) => return Ok(()),
            Err(error) => return Err(format!("{}: {error}", dir.display())),
        };
        let directory = rustix::fs::FileType::from_raw_mode(st.st_mode) == rustix::fs::FileType::Directory;
        if !directory || st.st_uid != uid || st.st_mode & 0o077 != 0 {
            return Err(format!("{} is not a private directory of this user", dir.display()));
        }
    }
    Ok(())
}

/// Refuse a server that runs as another user, where its socket is not
/// under `$XDG_RUNTIME_DIR`, the system's own private directory. STREAM
/// is the connection to it.
///
/// # Errors
/// The server's uid, or why it could not be read.
pub fn verify_peer(stream: BorrowedFd<'_>) -> Result<(), String> {
    if std::env::var_os("XDG_RUNTIME_DIR").is_some() { return Ok(()) }
    let uid = crate::sys::peer_uid(stream).map_err(|e| format!("server credentials: {e}"))?;
    if uid == rustix::process::geteuid().as_raw() { Ok(()) } else { Err(format!("the server runs as uid {uid}")) }
}

/// Where the keeper of session NAME listens, under the runtime directory.
/// Any depth will do: [`crate::address`] binds and connects to it.
#[must_use]
pub fn socket_path(runtime: &Path, name: &str) -> PathBuf { runtime.join("romacs").join(name).join("keeper.sock") }

/// Take the lock that makes this the one keeper of SOCKET; `None` when
/// another holds it. The table keeps the descriptor, across an exec too.
fn lock(socket: &Path) -> std::io::Result<Option<OwnedFd>> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(socket.with_extension("lock"))?;
    // An exclusive flock, without waiting.
    Ok(file.try_lock().is_ok().then(|| file.into()))
}

/// Leave the starting process: start this program again with ARGS and
/// `--detached`, with no environment, directory `/` and no standard
/// streams but its output, a pipe on which it reports that it listens.
/// Returns once it has, or has died trying.
fn detach(args: &[String]) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let program = std::env::args_os().next().unwrap_or_else(|| "romacs-keeper".into());
    let mut child = std::process::Command::new(crate::sys::own_executable()).arg0(program).args(args).arg("--detached")
        .env_clear().current_dir("/").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().map_err(|e| format!("cannot start a detached keeper: {e}"))?;
    let mut answer = String::new();
    let _ = child.stdout.take().map(|mut report| report.read_to_string(&mut answer));
    if answer == "ready" { Ok(()) } else { Err("the detached keeper did not start".into()) }
}

/// In the process [`detach`] started: lead a new session, without a
/// terminal, and take the standard output as the report pipe, leaving
/// all three standard streams on one read-write `/dev/null`.
fn detached() -> std::io::Result<std::fs::File> {
    let _ = rustix::process::setsid();
    let report = std::io::stdout().as_fd().try_clone_to_owned()?;
    let null = std::fs::OpenOptions::new().read(true).write(true).open("/dev/null")?;
    rustix::stdio::dup2_stdin(&null)?;
    rustix::stdio::dup2_stdout(&null)?;
    rustix::stdio::dup2_stderr(&null)?;
    Ok(std::fs::File::from(report))
}

fn serve(table: Table, build: Build) -> Result<(), String> {
    let path = PathBuf::from(String::from_utf8_lossy(&table.socket_path).into_owned());
    let mut keeper = Keeper::new(table, build).map_err(|e| e.to_string())?;
    keeper.run();
    let _ = std::fs::remove_file(path);
    Ok(())
}

fn start(socket: &Path, detaching: bool, idle_ms: Option<u64>, build: Build) -> Result<(), String> {
    let mut report = if detaching { Some(detached().map_err(|e| e.to_string())?) } else { None };
    let mut ready = || { if let Some(mut report) = report.take() { let _ = report.write_all(b"ready"); } };
    if let Some(parent) = socket.parent() { std::fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    let Some(lock) = lock(socket).map_err(|e| e.to_string())? else {
        // Another keeper serves this socket, or is about to.
        ready();
        return Ok(());
    };
    let mut table = fresh(socket).map_err(|e| format!("{}: {e}", socket.display()))?;
    table.lock = Some(lock);
    if let Some(idle_ms) = idle_ms { table.idle_ms = idle_ms; }
    ready();
    serve(table, build)
}

/// Run the keeper as its arguments say.
///
/// Call it only as the process's entry point, before the program opens
/// any descriptor of its own: on `--resume` it takes ownership of the
/// inherited descriptor numbers the table names, and closes every other
/// descriptor above the standard streams ([`crate::exec`]).
#[must_use]
pub fn main(build: Build) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let fd = |name: &str| value(name).and_then(|v| v.parse::<RawFd>().ok());
    let result = if args.first().is_some_and(|a| a == "--check-table") {
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes).map_err(|e| e.to_string()).and_then(|_| Table::check(&bytes, build.table))
    } else if let Some(table) = fd("--resume") {
        crate::exec::resume(table, fd("--fallback"), build).and_then(|table| serve(table, build))
    } else if let Some(socket) = value("--socket") {
        let flag = |name: &str| args.iter().any(|a| a == name);
        if flag("--foreground") || flag("--detached") {
            start(Path::new(&socket), flag("--detached"), value("--idle-ms").and_then(|v| v.parse().ok()), build)
        } else {
            detach(&args)
        }
    } else {
        Err("usage: romacs-keeper --socket PATH [--foreground] [--idle-ms N]".into())
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("romacs-keeper: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    /// The runtime directory, else romacsUID under the temporary one, else
    /// under /tmp, as GNU's server.el falls back.
    #[test]
    fn a_runtime_base_falls_back_as_gnus_server_does() {
        let base = |runtime: Option<&str>, temporary: Option<&str>| super::runtime_base(runtime.map(PathBuf::from), temporary.map(PathBuf::from), 501);
        assert_eq!(base(Some("/run/user/501"), Some("/var/t")), PathBuf::from("/run/user/501"));
        assert_eq!(base(None, Some("/var/t/")), PathBuf::from("/var/t/romacs501"));
        assert_eq!(base(None, None), PathBuf::from("/tmp/romacs501"));
    }
}

#![forbid(unsafe_code)]
#[cfg(unix)]
mod relay;
#[cfg(unix)]
mod reconnect;

fn main() {
    #[cfg(unix)]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.iter().any(|arg| arg == "--inspect") {
            std::process::exit(inspect(&args));
        }
        if args.iter().any(|arg| arg == "--reconnect") {
            match reconnecting(&args) {
                Some(config) => reconnect::main(config),
                None => {
                    eprintln!("usage: romacs-mcp (--socket ABSOLUTE-PATH | --server NAME) --reconnect --session ID [--reply-timeout SECONDS] [--restart-pending FILE]");
                    std::process::exit(1);
                }
            }
        }
        relay::main();
    }
    #[cfg(not(unix))]
    {
        eprintln!("romacs-mcp: Unix sockets are unsupported on this platform");
        std::process::exit(1);
    }
}

/// `--inspect (--socket PATH | --server NAME)`: ask a session for a snapshot
/// of its call stack and print the answer. The endpoint beside the session's
/// socket is served off its evaluator, so this answers while MCP cannot.
#[cfg(unix)]
fn inspect(args: &[String]) -> i32 {
    use std::io::Write;
    let (mut socket, mut named) = (None, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => (socket, named) = (args.next().map(std::path::PathBuf::from), false),
            "--server" => (socket, named) = (args.next().and_then(|name| server_socket(name)), true),
            _ => {}
        }
    }
    let Some(socket) = socket else {
        eprintln!("usage: romacs-mcp --inspect (--socket ABSOLUTE-PATH | --server NAME)");
        return 2;
    };
    let answer = inspect_answer(&socket, named);
    match answer {
        Ok(answer) if !answer.is_empty() => { let _ = std::io::stdout().write_all(&answer); 0 }
        Ok(_) => { eprintln!("romacs-mcp: the session gave no answer"); 1 }
        Err(error) => { eprintln!("romacs-mcp: {error}"); 1 }
    }
}

/// What the session beside SOCKET says about its call stack, checked as
/// [`connect`] checks it when `--server` NAMED it. Bounded by the
/// session's own deadlines, and past them by these.
#[cfg(unix)]
pub(crate) fn inspect_answer(socket: &std::path::Path, named: bool) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Write};
    if named { romacs_keeper::run::verify_private_dirs(socket).map_err(std::io::Error::other)?; }
    // Beside the socket itself: SOCKET may be a route, retargeted at any time.
    let canonical = std::fs::canonicalize(socket)?;
    let mut stream = std::os::unix::net::UnixStream::connect(canonical.with_file_name("inspect.sock"))?;
    if named { romacs_keeper::run::verify_peer(std::os::fd::AsFd::as_fd(&stream)).map_err(std::io::Error::other)?; }
    stream.set_read_timeout(Some(std::time::Duration::from_secs(8)))?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(8)))?;
    stream.write_all(b"inspect\n")?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer)?;
    Ok(answer)
}

/// The native socket of the Romacs server NAME, where romacs-server.el
/// puts it: `romacs/NAME/server.sock' under `$XDG_RUNTIME_DIR', else under
/// romacsUID in `$TMPDIR', else in /tmp, UID the effective uid
/// (`romacs-server--runtime-directory', `romacs_keeper::run::runtime_base`).
/// None for a name the server would not take.
#[cfg(unix)]
pub(crate) fn server_socket(name: &str) -> Option<std::path::PathBuf> {
    let valid = (1..=32).contains(&name.len()) && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    let var = |name| std::env::var_os(name).map(std::path::PathBuf::from);
    let runtime = runtime_base(var("XDG_RUNTIME_DIR"), var("TMPDIR"), rustix::process::geteuid().as_raw());
    valid.then(|| runtime.join("romacs").join(name).join("server.sock"))
}

/// RUNTIME, else `romacsUID` under TEMPORARY, else under /tmp.
#[cfg(unix)]
fn runtime_base(runtime: Option<std::path::PathBuf>, temporary: Option<std::path::PathBuf>, uid: u32) -> std::path::PathBuf {
    runtime.unwrap_or_else(|| temporary.unwrap_or_else(|| std::path::PathBuf::from("/tmp")).join(format!("romacs{uid}")))
}

/// A connection to the server at SOCKET. One `--server` NAMED, under the
/// shared temporary directory where there is no `$XDG_RUNTIME_DIR`, is
/// refused unless every directory down to it is this user's alone and the
/// server runs as this user (`romacs_keeper::run::verify_private_dirs`
/// and `verify_peer`, as `romacs --server` checks them): another user
/// could have made the directory first, and listen there.
#[cfg(unix)]
pub(crate) fn connect(socket: &std::path::Path, named: bool) -> Result<std::os::unix::net::UnixStream, String> {
    if named { romacs_keeper::run::verify_private_dirs(socket)?; }
    let stream = std::os::unix::net::UnixStream::connect(socket).map_err(|e| e.to_string())?;
    if named { romacs_keeper::run::verify_peer(std::os::fd::AsFd::as_fd(&stream))?; }
    Ok(stream)
}

/// `--socket PATH | --server NAME', `--reconnect --session ID [--reply-timeout S] [--restart-pending FILE]',
/// in any order.
#[cfg(unix)]
fn reconnecting(args: &[String]) -> Option<reconnect::Config> {
    let (mut socket, mut session, mut restart_pending, mut named) = (None, None, None, false);
    let mut reply_timeout = std::time::Duration::from_secs(120);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => (socket, named) = (args.next().map(std::path::PathBuf::from), false),
            "--server" => (socket, named) = (server_socket(args.next()?), true),
            "--session" => session = args.next().cloned(),
            "--reply-timeout" => reply_timeout = std::time::Duration::from_secs_f64(
                args.next()?.parse::<f64>().ok().filter(|s| *s > 0.0)?),
            "--restart-pending" => restart_pending = args.next().map(std::path::PathBuf::from),
            "--reconnect" => {}
            _ => return None,
        }
    }
    let socket = socket.filter(|s| s.is_absolute())?;
    Some(reconnect::Config { socket, named, session: session.filter(|s| !s.is_empty())?, reply_timeout, restart_pending })
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::PathBuf;

    #[test]
    fn the_runtime_directory_falls_back_to_temporary_then_tmp() {
        let (runtime, temporary) = (Some(PathBuf::from("/run/user/7")), Some(PathBuf::from("/var/folders/x/T")));
        assert_eq!(super::runtime_base(runtime, temporary.clone(), 7), PathBuf::from("/run/user/7"));
        assert_eq!(super::runtime_base(None, temporary, 7), PathBuf::from("/var/folders/x/T/romacs7"));
        assert_eq!(super::runtime_base(None, None, 7), PathBuf::from("/tmp/romacs7"));
    }
}

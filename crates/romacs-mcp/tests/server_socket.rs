//! `--server NAME` finds the socket where romacs-server.el puts it: with
//! no `$XDG_RUNTIME_DIR', under romacsUID in `$TMPDIR', UID the effective
//! uid. The fixture lays out a server's directory there, as
//! `romacs-server--make-directory' does, and answers the inspect endpoint
//! beside its socket.
#![cfg(unix)]
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::Command;

#[test]
fn a_server_is_found_under_tmpdir_without_a_runtime_dir() {
    // Short: a socket's path is capped at 104 bytes on macOS.
    let temporary = PathBuf::from(format!("/tmp/mcp-server-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temporary);
    let directory = temporary.join(format!("romacs{}", rustix::process::geteuid().as_raw())).join("romacs").join("work");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&directory).unwrap();
    let _server = UnixListener::bind(directory.join("server.sock")).unwrap();
    let inspect = UnixListener::bind(directory.join("inspect.sock")).unwrap();
    let answer = std::thread::spawn(move || {
        let (mut stream, _) = inspect.accept().unwrap();
        let mut asked = String::new();
        let _ = BufReader::new(&stream).read_line(&mut asked);
        let _ = stream.write_all(b"the stack\n");
        asked
    });
    let output = Command::new(env!("CARGO_BIN_EXE_romacs-mcp"))
        .args(["--inspect", "--server", "work"])
        .env_remove("XDG_RUNTIME_DIR")
        .env("TMPDIR", &temporary)
        .output()
        .unwrap();
    // A relay that looked elsewhere never asked: end the fixture's wait.
    if !output.status.success() { let _ = std::os::unix::net::UnixStream::connect(directory.join("inspect.sock")); }
    let asked = answer.join().unwrap();
    let _ = std::fs::remove_dir_all(&temporary);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(asked, "inspect\n");
    assert_eq!(output.stdout, b"the stack\n");
}

//! `--server NAME` finds the socket where romacs-server.el puts it: with
//! no `$XDG_RUNTIME_DIR', under /tmp/romacsUID, UID the effective uid,
//! whatever `$TMPDIR' is. The fixture lays out a server's directory there,
//! as `romacs-server--make-directory' does, and answers the inspect
//! endpoint beside its socket.
#![cfg(unix)]
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The directories of PATH's that do not exist yet, made private: what
/// to remove after, innermost first.
fn make_private(path: &Path) -> Vec<PathBuf> {
    let missing: Vec<PathBuf> = path.ancestors().take_while(|p| !p.exists()).map(Path::to_path_buf).collect();
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path).unwrap();
    missing
}

#[test]
fn a_server_is_found_under_tmp_whatever_tmpdir_is() {
    let name = format!("mcp-test-{}", std::process::id());
    let directory = PathBuf::from(format!("/tmp/romacs{}/romacs/{name}", rustix::process::geteuid().as_raw()));
    let made = make_private(&directory);
    let temporary = std::env::temp_dir().join(format!("mcp-server-tmpdir-{}", std::process::id()));
    std::fs::create_dir_all(&temporary).unwrap();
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
        .args(["--inspect", "--server", &name])
        .env_remove("XDG_RUNTIME_DIR")
        .env("TMPDIR", &temporary)
        .output()
        .unwrap();
    // A relay that looked elsewhere never asked: end the fixture's wait.
    if !output.status.success() { let _ = std::os::unix::net::UnixStream::connect(directory.join("inspect.sock")); }
    let asked = answer.join().unwrap();
    let _ = std::fs::remove_dir_all(&directory);
    made.iter().skip(1).for_each(|dir| { let _ = std::fs::remove_dir(dir); });
    let _ = std::fs::remove_dir_all(&temporary);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(asked, "inspect\n");
    assert_eq!(output.stdout, b"the stack\n");
}

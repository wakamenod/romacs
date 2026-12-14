# crates/romacs-keeper

The keeper, the process that holds a session's descriptors and parents its
children, and the library its clients and the session link.

## Boundary

- It holds the rule a program outside the session follows to reach a
  Romacs server: its socket (`run::server_socket`, as
  `lisp/session/romacs-server.el` names it) and the checks before a
  connection where there is no `$XDG_RUNTIME_DIR` (`run::verify_private_dirs`,
  `run::verify_peer`). `crates/romacs-mcp` and `crates/romacs-vm-gui/src/client.rs`
  call these, and keep no copy.

## Traps

- On macOS a listener whose backlog is full refuses a connect
  (`ConnectionRefused`) where Linux says `WouldBlock`, so a full keeper is
  not told from a gone one there (`address::connect_nonblocking`).

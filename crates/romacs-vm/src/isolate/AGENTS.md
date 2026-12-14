# crates/romacs-vm/src/isolate
The spawner's and the worker's sides of a worker VM (`isolate-spawn`):
its start (`crates/romacs-vm/src/isolate/start.rs`), the frames over its
socket, zygotes and their forked children, and how each ends with its
spawner. The system calls are in `crates/romacs-vm/src/host/isolate.rs`.

## Contracts
- A worker ends with its spawner on both systems: Linux by the
  parent-death signal, macOS by SIGIO on its control socket, which hangs
  up when the spawner dies (`host::end_with_spawner`), and by its parent
  gone, looked for each second, as another process may hold the
  spawner's end open (`host::end_if_orphaned`). On macOS the spawner
  also ends a zygote's released children once the zygote is gone
  (`crates/romacs-vm/src/isolate/orphans.rs`).
- A packet is whole or not sent: Linux's seqpacket pair, macOS's stream
  pair framed by length (`crates/romacs-vm/src/host/packet_stream.rs`).
- A signal goes through a process handle, never a bare pid that may have
  been reused: a pidfd on Linux, a kqueue that watches the pid's exit on
  macOS. Lisp names a signal (`'SIGUSR1`); its number differs by system.
- macOS's handle is checked, then the pid signalled
  (`host::pidfd_send_signal`), and a received handle is opened by pid
  (`host::pidfd_received`). A worker the spawner spawned stays its
  unreaped child, so its pid cannot be reused; a zygote's child can be
  reaped by the zygote in between, and its pid reused: a window of a few
  instructions, closed only by a signal by process identity.
- macOS: a group signal reaches the group only while its leader lives;
  after, `ESRCH`, where Linux's `PIDFD_SIGNAL_PROCESS_GROUP` still
  signals the group.

## Tests
- `cargo test -p romacs-vm --test isolates` and `--test isolate_zygotes`,
  on Linux and on macOS.
- `cargo test -p romacs-vm --lib packet_stream` for the macOS framing.

## Traps
- macOS: a kqueue is not inherited by fork. Its number is free in the
  child and may already name another descriptor there, so a handle the
  zygote held is forgotten in its child, never closed
  (`host::release_inherited_pidfd`). A zygote holding a worker or a
  subprocess of its own does not fork (`Vm::isolate_fork_refusal`, at
  each fork), so no child inherits another handle. A kqueue cannot cross
  SCM_RIGHTS either: a report carries the pid, and the receiver opens
  its own handle.
- macOS: SIGIO comes at each change of a worker's control socket. Reads
  and writes restart (`SA_RESTART`), but poll, connect and nanosleep end
  with `EINTR`, more often than on Linux: a worker's own waits retry it.
  A thread watching the socket would spare them, but a zygote forks only
  alone.
- macOS: CoreFoundation aborts a forked child that uses it ("You MUST
  exec()"). Nothing a worker runs reaches it today: the clipboard exists
  only with a display, and fonts go through Fontconfig. A primitive that
  would reach it refuses in a forked child (`host::forked_child`).
  A thread a framework started makes `host::other_threads` refuse the fork.
- macOS has no proportional set size: a worker's memory is its footprint,
  and pages its siblings share count in each.

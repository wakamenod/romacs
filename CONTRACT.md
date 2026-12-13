# The service boundary contract

Status: **active contract.** The generic NDJSON / JSON-RPC external service
registry and client live in `lisp/session/romacs-service.el` (pure core in
`lisp/session/romacs-service-core.el`, status view `M-x romacs-services` in
`lisp/session/romacs-services-ui.el`). The rules below generalize three
processes Romacs already runs in production: the browser helper
(`crates/romacs-browser`), the agent host (`romacs-agent-host`,
`crates/romacs-mcp/src/host.rs`) and the keeper (`crates/romacs-keeper`).

## Principle

The Romacs machine is Rust and Emacs Lisp: one self-contained build, with no
foreign compiler or runtime needed to build or install it. Other ecosystems
(Haskell and Pandoc, Python, Elixir on the BEAM, Go, C++) plug in as
**optional external services**. Elisp stays the glue: it drives the service,
holds the policy users customize, builds the UI and composes the results.

A service never becomes part of the machine. Romacs builds, boots and passes
its checks without any service present.

## Two boundaries, no third

| Boundary | For | Mechanism |
|---|---|---|
| In-process C ABI | Synchronous, pure library calls behind a stable C ABI (a codec, a math or parsing library) | libffi: `crates/romacs-vm/src/foreign/`, used from Lisp through `lisp/romacs-foreign.el` |
| Out-of-process service | Anything with its own runtime, state, threads, crashes or long calls | A Romacs Service: a process speaking records over a unix socket (below) |

Pick the C ABI only when the call is short, cannot block, holds no state
between calls that Lisp does not own, and the library is already on the
system. A foreign call runs on the calling VM: a crash in it ends the
process and a slow one stalls the VM (`AGENTS.md`: a stall is a defect).
Everything else is a service. A language runtime (GHC's RTS, the BEAM, a
Python interpreter) is never loaded in process.

## What a service must satisfy

### 1. Optional, discovered at run time

- Romacs boots and works without the service. A command that needs it
  finds it at run time, in order: a live socket, an option naming the
  program, then `PATH` and the XDG data directories.
- Absent means a clear message naming what is missing and how to get it,
  never an error at load, a hang or a degraded editor. This is the browser's
  model today: Romacs ships no CEF and looks for one where
  `romacs-browser-cef-path` says (`crates/romacs-browser-proto/src/stage.rs`).
- The program and its search path are options, so users and agents can
  point at their own build.

### 2. Transport and framing

- **Socket:** a private `AF_UNIX` stream socket. Standard location
  (`romacs-service-socket-dir`, created mode `0700` by
  `romacs-service-ensure-socket-dir`):
  `$XDG_RUNTIME_DIR/romacs/services/NAME.sock`, the socket owned by the
  user. No TCP listener.
- **Stdio** is allowed for one-shot tools (convert this file, answer this
  query, exit): a request on stdin, a reply on stdout, the exit status as
  the outcome. Pandoc used as a converter is this case.
- **Framing, one rule:**
  - `romacs-record` records (`crates/romacs-record`) whenever descriptors
    or bulk payloads cross: pixels as DMA-BUF planes, large data as a sealed
    memfd region (on macOS an unlinked POSIX shared memory object, whose
    size the kernel fixes once) named by offset and length. Its `hello` is
    the handshake; its classes carry version ranges, and a class whose
    range does not overlap is refused by name while the others keep
    working.
  - NDJSON (one JSON object per line) otherwise, as the agent host speaks.
    A new service's first line is a `hello` object: protocol name, version
    range, the capabilities the side offers and its longest line. (The
    agent host predates this and opens with `attach`.)
  - Nothing else: no ad hoc binary formats, no HTTP inside the socket.
- **Bounded:** every frame has a maximum size: `romacs-record` caps each
  payload (`MAX_PAYLOAD`, 16 MiB), and an NDJSON service states its longest
  line in its hello. A larger frame is a protocol error, not an allocation.
- **Errors are data:** a failed request gets a reply carrying the request's
  id, an error symbol and a message, which Lisp signals as a condition. A
  service never answers a bad request by closing the socket.

### 3. Supervision and lifecycle

- A service owns its runtime and its state. It may outlive a Romacs
  restart, as the agent host outlives every server that attaches to it.
- A service runs one of three ways:
  - user-managed: a `systemd --user` unit or a program the user starts;
    Romacs only connects;
  - a supervised daemon, started by Romacs when its socket does not
    answer. `romacs-service-register` names how with `:supervise`:
    `external` is the user-managed case above; `child` is a process of
    this editor, ended with it; `keeper` is a kept handle of the session's
    keeper (`crates/romacs-keeper`), which parents it, keeps it across
    editor restarts and reports its exit. No second supervisor is written
    for services;
  - one-shot over stdio, run as an ordinary process.
- A crashing, hung or slow service never crashes or stalls the main VM.
  Reads are asynchronous, waits are bounded and quit (`C-g`) reaches them.
  Lisp receives the death as an event (a process sentinel or a
  disconnect), names it to the user, and may restart the service.
- A service that restarts starts a new epoch: handles from the old one
  are void, and Lisp reconciles rather than assumes.

### 4. Ownership and sequential semantics

- A service never touches VM memory, buffers or Lisp objects. It sees
  messages and the handles it gave out.
- Lisp sends requests and receives replies and events. It applies their
  effects (buffer edits, display updates, option changes) itself, on the
  owner of the state, at a clean boundary: a process filter, a timer or a
  command. Elisp's sequential guarantee (`AGENTS.md`, Ownership and
  sequential semantics) holds unchanged.
- Bulk results arrive as data Lisp inserts, or as a region or descriptor
  the display runtime reads, as browser frames do. A service never draws
  into a Romacs surface directly.

### 5. Packaging and distribution

- Building or installing Romacs never requires GHC, the BEAM, a Python
  interpreter, Go or a C++ toolchain beyond what the build already uses.
  `flake.nix` gains no foreign runtime for a service.
- A service ships on its own: a single static binary (Pandoc), a
  self-contained release (an Elixir `mix release`), or a tool the user
  installs. Its version is its own; the hello reconciles it with Romacs's.
- The Lisp side of a service is ordinary Romacs Lisp, in `lisp/` beside
  its subsystem, and loads whether or not the service is installed.

## Rust, Lisp, or a service

| The work | Goes to |
|---|---|
| Per-key paths, the VM, buffers, display, text and search primitives | Rust |
| Local infrastructure that must be small, fast and always present (records, sockets, process supervision, parsing on the typing path) | Rust |
| Commands, modes, UI, user policy, composing services | Elisp |
| A short pure call into a stable C library already on the system | The C ABI (libffi) |
| A domain whose value is a large foreign ecosystem: document import and export (Pandoc), scientific and ML work (Python), distributed sync and chat (Elixir on the BEAM) | An external service |
| A program with its own process model or a crash-prone native runtime (a browser engine) | An external service, as the browser helper is |

When work could go to Rust or a service, Rust wins if it is on a hot path,
must be present on every install, or needs to read Lisp state directly.

## Proof points today

- **Browser helper** (`crates/romacs-browser`, records in
  `crates/romacs-browser-proto`): the one process that loads libcef, a
  CEF runtime Romacs finds at run time and does not ship. It talks
  `romacs-record` over two sockets, DMA-BUF frames beside the records.
  When it exits, waiting calls end with an error and pages get a dead
  event; the next `open` starts a new helper
  (`crates/romacs-vm-gui/src/browser_service.rs`).
- **Agent host** (`crates/romacs-mcp/src/host.rs`): supervises one agent
  harness, speaks NDJSON over a socket, journals every line and outlives
  every Romacs server that attaches to it.
- **Keeper** (`crates/romacs-keeper`): the long-lived parent that holds a
  session's descriptors and children across restarts.
- **Jabber (`romacs-jabber`, external Elixir/BEAM repo):** the first
  foreign-ecosystem service following this contract — an OTP release
  speaking NDJSON JSON-RPC 2.0 over a private `AF_UNIX` socket, paired
  with thin Romacs-native UI buffers and `isolate-spawn` for heavy
  transcript styling.

## Shared client & registry

- **Pure state & protocol core** (`lisp/session/romacs-service-core.el`):
  service specs, private socket/program discovery, bounded NDJSON/JSON-RPC
  2.0 framing, `hello` protocol-range and `max_line` negotiation,
  exponential backoff, actionable missing-service messages, and the pure
  connection state machine.
- **Registry, transport & supervision** (`lisp/session/romacs-service.el`):
  `romacs-service-register`, `romacs-service-connect`,
  `romacs-service-request`, `romacs-service-handshake-request` (for async
  `:on-hello` gates), `romacs-service-notify`, `romacs-service-close`,
  `romacs-service-restart`, `romacs-service-status`,
  `romacs-service-set-supervise` (a new mode, applied once the service is
  stopped or failed, after stopping the daemon the old mode ran), non-blocking
  `AF_UNIX` line framing, handshake and enqueue-time request deadlines,
  and three supervision modes: `external` (user-managed, outliving editor
  restarts), `child` (non-blocking, owned by this editor process) and
  `keeper`. A mode's library adds it to `romacs-service-supervisors`;
  a `keeper` service's library requires `romacs-service-keeper`.
- **Private socket directory** (`lisp/session/romacs-service-socket.el`):
  the verified mode `0700` socket directory, every component a real
  directory.
- **Keeper supervision** (`lisp/session/romacs-service-keeper.el`): a
  `keeper` service's daemon is a kept `romacs-keeper` handle of kind
  `"service"` whose note is the service's name and socket. A restarted
  editor adopts the running handle its predecessor left instead of
  spawning a second daemon; liveness is the handle's `running` status in
  the keeper incarnation that gave the handle out, and ended handles found
  on the way are closed. `romacs-service-close` leaves the handle running,
  as the editor's exit does; with STOP-PROCESS, and on
  `romacs-service-restart`, it is closed with `SIGTERM`, and a close the
  keeper refuses signals unless the keeper then lists the handle as gone.
  A restart connects once the keeper confirms the old daemon's exit, or
  answers as another incarnation; each poll waits no longer than what is
  left of `romacs-service-keeper-exit-wait`, and a daemon still running
  then, a keeper that cannot list, or a session detached from its keeper
  fails the service (`stop-timeout`, `stop-failed`) instead. A second
  restart waits on the same daemon, and requests made meanwhile stay
  queued for the connection the wait makes. Every wait
  on the keeper is bounded (ten seconds) and `C-g` ends it, a second one
  under `inhibit-quit` (`crates/romacs-keeper/src/client.rs`). A quit
  while the keeper is asked about a service leaves it `failed` with
  `interrupted`. A link a quit broke is healed on the next call and
  reconciled with the keeper's rows: descriptors of handles or slots the
  keeper closed meanwhile are let go, and lost exits are reported again,
  never one Lisp was already told of.
- **Status view** (`lisp/session/romacs-services-ui.el`): `M-x romacs-services`
  on `romacs-list-mode` showing live phase, version/epoch, pending/queued
  counts, and connect/close/restart commands; below them, read-only
  `built-in` rows for the daemons Romacs runs itself
  (`romacs-services-builtin-functions`: keeper, mail, agent hosts), read
  from state their owners keep.
- **Tests** (`test/romacs/lisp/romacs-service-tests.el`): pure core tests
  plus real `AF_UNIX` integration tests.

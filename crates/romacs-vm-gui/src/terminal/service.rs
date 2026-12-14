//! The GUI session's side of its terminals: implements `romacs_vm::TerminalHost`
//! over Protocol v4 helper processes with non-blocking attach.

use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::NamedColor;
use romacs_keeper::spawn::{self, End, Spec};
use romacs_record::{Decoder, Hello, Writer, channel, record};
use romacs_vm::{
    KITTY_DISAMBIGUATE, KITTY_REPORT_ALL_KEYS, KITTY_REPORT_ALTERNATE, KITTY_REPORT_EVENTS, KITTY_REPORT_TEXT,
    TerminalAttachStatus, TerminalBatch, TerminalCursorShape, TerminalHost, TerminalInputState, TerminalPublication,
    TerminalSideband,
};

use crate::host_wait::HostWake;
use super::commands::Commands;
use super::projection::Projection;
use super::proto::{self, Damage, Incoming, State, kind};
use super::wire_sideband::{CommandMarks, SideState};

#[derive(Clone)]
struct PendingSessions {
    owners: Arc<Mutex<BTreeSet<u64>>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl PendingSessions {
    fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { owners: Arc::new(Mutex::new(BTreeSet::new())), wake }
    }

    fn mark(&self, owner: u64) {
        self.owners.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(owner);
        (self.wake)();
    }

    fn take(&self) -> Vec<u64> {
        std::mem::take(&mut *self.owners.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
            .into_iter()
            .collect()
    }
}

fn kitty_flags_of(mode: TermMode) -> u8 {
    let mut flags = 0;
    if mode.contains(TermMode::DISAMBIGUATE_ESC_CODES) { flags |= KITTY_DISAMBIGUATE; }
    if mode.contains(TermMode::REPORT_EVENT_TYPES) { flags |= KITTY_REPORT_EVENTS; }
    if mode.contains(TermMode::REPORT_ALTERNATE_KEYS) { flags |= KITTY_REPORT_ALTERNATE; }
    if mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) { flags |= KITTY_REPORT_ALL_KEYS; }
    if mode.contains(TermMode::REPORT_ASSOCIATED_TEXT) { flags |= KITTY_REPORT_TEXT; }
    flags
}

fn mouse_mode_of(mode: TermMode) -> u8 {
    let mut bits = 0;
    if mode.contains(TermMode::MOUSE_REPORT_CLICK) { bits |= 1; }
    if mode.contains(TermMode::MOUSE_DRAG) { bits |= 2; }
    if mode.contains(TermMode::MOUSE_MOTION) { bits |= 4; }
    if mode.contains(TermMode::SGR_MOUSE) { bits |= 8; }
    bits
}

fn input_state_of(state: &State, attach_state: TerminalAttachStatus) -> TerminalInputState {
    let mode = TermMode::from_bits_truncate(state.mode);
    TerminalInputState {
        running: state.running,
        application_cursor: mode.contains(TermMode::APP_CURSOR),
        bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
        alternate_screen: mode.contains(TermMode::ALT_SCREEN),
        screen_gen: state.screen_gen,
        shell_foreground: state.running && state.shell_foreground,
        focus_events: mode.contains(TermMode::FOCUS_IN_OUT),
        mouse_mode: mouse_mode_of(mode),
        kitty_flags: kitty_flags_of(mode),
        cursor_shape: TerminalCursorShape::from_wire(state.cursor_shape),
        attach_state,
    }
}

struct Shared {
    state: State,
    /// The helper's command marks, as its last publication that sent them.
    marks: Vec<CommandMarks>,
    unacked: Option<u64>,
    dirty: bool,
    projection: Option<Projection>,
    pending: Option<TerminalBatch>,
    gone: bool,
    fulls: u64,
    deltas: u64,
    version: u16,
    attach_state: TerminalAttachStatus,
    attach_error: Option<String>,
}

struct Owned(Option<spawn::Child>);

impl Drop for Owned {
    fn drop(&mut self) {
        if let Some(child) = self.0.take() {
            reap(child);
        }
    }
}

struct Session {
    commands: Commands,
    _control: UnixStream,
    shared: Arc<Mutex<Shared>>,
    _child: Option<Owned>,
}

impl Session {
    fn send_input(&self, screen: Option<(bool, u64)>, bytes: &[u8]) -> Result<bool, String> {
        let shared = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !shared.state.running {
            return Err("Terminal session has exited".into());
        }
        if let Some((alternate, screen_gen)) = screen {
            if TermMode::from_bits_truncate(shared.state.mode).contains(TermMode::ALT_SCREEN) != alternate
                || shared.state.screen_gen != screen_gen
            {
                return Ok(false);
            }
            drop(shared);
            if !bytes.is_empty() {
                let mut payload = Vec::with_capacity(8 + bytes.len());
                payload.extend_from_slice(&screen_gen.to_le_bytes());
                payload.extend_from_slice(bytes);
                self.commands.send(kind::INPUT_GEN, payload)?;
            }
            return Ok(true);
        }
        drop(shared);
        if !bytes.is_empty() {
            self.commands.send(kind::INPUT, bytes.to_vec())?;
        }
        Ok(true)
    }
}

/// The session's sideband for a publication of SIDE, its commands COMMANDS.
fn sideband_of(side: &mut SideState, commands: Vec<romacs_vm::TerminalCommand>) -> TerminalSideband {
    TerminalSideband {
        cwd_host: side.cwd_host.clone(),
        status: side.status.clone(),
        progress: side.progress,
        resume: side.resume.clone(),
        completions: std::mem::take(&mut side.completions),
        notifications: std::mem::take(&mut side.notifications),
        commands,
    }
}

fn apply_damage(shared: &Mutex<Shared>, damage: Damage) -> Result<(), ()> {
    let (base, mut state) = (damage.base, damage.state.clone());
    let mut projection = {
        let mut shared = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if shared.unacked.is_some() {
            return Err(());
        }
        shared.projection.take().unwrap_or_default()
    };
    let result = projection.apply(damage);
    let mut shared = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    shared.projection = Some(projection);
    let grids = result?;
    if let Some(marks) = state.side.marks.take() {
        shared.marks = marks;
    }
    let commands = shared.projection.as_ref().map_or_else(Vec::new, |projection| projection.commands(&shared.marks));
    let mode = TermMode::from_bits_truncate(state.mode);
    let color = |which: NamedColor| state.colors.iter().find_map(|&(i, rgb)| (usize::from(i) == which as usize).then_some(rgb));
    shared.pending = Some(TerminalBatch {
        base,
        revision: state.revision,
        alternate_screen: mode.contains(TermMode::ALT_SCREEN),
        screen_gen: state.screen_gen,
        cursor_shape: TerminalCursorShape::from_wire(state.cursor_shape),
        default_colors: [color(NamedColor::Foreground), color(NamedColor::Background)],
        palette: state.colors.clone().into(),
        title: state.title.clone(),
        cwd: state.cwd.clone(),
        bell: state.bell,
        clipboard: state.clipboard.clone(),
        sideband: sideband_of(&mut state.side, commands),
        grids,
    });
    if base == 0 {
        shared.fulls += 1;
    } else {
        shared.deltas += 1;
    }
    shared.unacked = Some(state.revision);
    shared.state = state;
    Ok(())
}

#[derive(Default)]
struct Reader {
    parts: Vec<u8>,
    incoming: Option<Incoming>,
    waiting_reset: bool,
}

impl Reader {
    fn feed(&mut self, kind: u16, bytes: &[u8]) -> Result<Option<Damage>, ()> {
        if self.waiting_reset && matches!(kind, kind::ROWS | kind::COMMIT) {
            return Ok(None);
        }
        match kind {
            kind::PART | kind::DAMAGE => {
                if self.parts.len() + bytes.len() > proto::MAX_DAMAGE_BYTES || self.incoming.is_some() {
                    return Err(());
                }
                self.parts.extend_from_slice(bytes);
                if kind == kind::DAMAGE {
                    let incoming = Incoming::start(&std::mem::take(&mut self.parts)).map_err(drop)?;
                    if !self.waiting_reset || incoming.resets() {
                        self.waiting_reset = false;
                        self.incoming = Some(incoming);
                    }
                }
            }
            kind::ROWS => self.incoming.as_mut().ok_or(())?.push(bytes).map_err(drop)?,
            kind::COMMIT if bytes.is_empty() => {
                return self.incoming.take().ok_or(())?.finish().map(Some).map_err(drop);
            }
            _ => return Err(()),
        }
        Ok(None)
    }

    fn handle(&mut self, kind: u16, bytes: &[u8], shared: &Mutex<Shared>, commands: &Commands) -> Result<bool, ()> {
        if let Ok(published) = self.feed(kind, bytes).and_then(|d| d.map_or(Ok(false), |d| apply_damage(shared, d).map(|()| true))) {
            return Ok(published);
        }
        let already = self.waiting_reset;
        *self = Self { waiting_reset: true, ..Self::default() };
        if already {
            return Ok(false);
        }
        let mut shared = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        shared.pending = None;
        shared.unacked = None;
        commands.send(kind::REFRESH, Vec::new()).map_err(drop)?;
        Ok(false)
    }
}

fn handshake(
    control: &UnixStream,
    pty: Option<OwnedFd>,
    columns: u16,
    rows: u16,
) -> Result<(UnixStream, Decoder, u16), String> {
    let (ours, theirs) = UnixStream::pair().map_err(|e| format!("Terminal socket pair failed: {e}"))?;
    channel::send_all(control, b"c", &[theirs.as_fd()]).map_err(|e| format!("Terminal helper control send failed: {e}"))?;
    // On macOS a socket whose sender closes it while it is in flight can
    // reach the helper already at end of file (XNU's collection of in-flight
    // descriptors), so THEIRS stays open until the helper's hello shows it
    // arrived.
    #[cfg(target_os = "linux")]
    drop(theirs);
    let mut wire = Vec::new();
    Hello { epoch: 0, pid: std::process::id(), classes: vec![proto::session_class()] }
        .record()
        .encode_into(&mut wire);
    (&ours).write_all(&wire).map_err(|e| format!("Terminal hello write failed: {e}"))?;
    ours.set_read_timeout(Some(Duration::from_secs(10))).map_err(|e| format!("Terminal timeout setup failed: {e}"))?;
    let (mut decoder, mut buffer) = (Decoder::default(), [0u8; 4096]);
    let hello = loop {
        if let Some(record) = decoder.pop().map_err(|e| format!("Malformed terminal helper hello: {e}"))? {
            break record;
        }
        match channel::receive(&ours, &mut buffer, &mut Vec::new()) {
            Ok(count @ 1..) => decoder.push(&buffer[..count]),
            Ok(0) => return Err("Terminal helper closed during handshake".into()),
            Err(e) => return Err(format!("Terminal helper handshake read failed: {e}")),
        }
    };
    #[cfg(target_os = "macos")]
    drop(theirs);
    let helper = Hello::read(&hello).map_err(|e| format!("Invalid terminal helper hello: {e}"))?;
    let version = romacs_record::hello::agree(&proto::session_class(), &helper.classes)
        .version()
        .map_err(|e| format!("Incompatible terminal helper protocol: {e}"))?;
    ours.set_read_timeout(None).map_err(|e| format!("Terminal socket config failed: {e}"))?;
    let mut open = Vec::new();
    record::encode(0, proto::CLASS, kind::OPEN, &Writer::default().u16(columns).u16(rows).finish(), &mut open);
    let master: Vec<_> = pty.iter().map(AsFd::as_fd).collect();
    channel::send_all(&ours, &open, &master).map_err(|e| format!("Terminal open send failed: {e}"))?;
    drop(pty);
    Ok((ours, decoder, version))
}

fn spawn_session_reader(
    id: u64,
    control: UnixStream,
    pty: Option<OwnedFd>,
    size: (u16, u16),
    shared: Arc<Mutex<Shared>>,
    pending: PendingSessions,
    commands: Commands,
) -> std::io::Result<()> {
    std::thread::Builder::new().name(format!("term-read-{id}")).spawn(move || {
        let (stream, mut decoder, version) = match handshake(&control, pty, size.0, size.1) {
            Ok(connected) => connected,
            Err(err) => {
                commands.fail();
                mark_attach_failed(id, err, &shared, &pending);
                return;
            }
        };
        if let Ok(writer_stream) = stream.try_clone() {
            let mut guard = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.version = version;
            guard.attach_state = TerminalAttachStatus::Connected;
            drop(guard);
            commands.connect(writer_stream);
            read_loop(id, stream, &mut decoder, &shared, &pending, &commands);
        } else {
            commands.fail();
            mark_attach_failed(id, "Failed to clone terminal socket".into(), &shared, &pending);
            return;
        }
        mark_gone(id, &shared, &pending);
    })?;
    Ok(())
}

fn read_loop(
    id: u64,
    stream: UnixStream,
    decoder: &mut Decoder,
    shared: &Mutex<Shared>,
    pending: &PendingSessions,
    commands: &Commands,
) {
    let (mut buffer, mut reader) = (vec![0u8; 1 << 16], Reader::default());
    'read: loop {
        loop {
            match decoder.pop() {
                Ok(Some(record)) => match reader.handle(record.kind, &record.payload, shared, commands) {
                    Ok(true) => pending.mark(id),
                    Ok(false) => {}
                    Err(()) => break 'read,
                },
                Ok(None) => break,
                Err(_) => break 'read,
            }
        }
        match channel::receive(&stream, &mut buffer, &mut Vec::new()) {
            Ok(count @ 1..) => decoder.push(&buffer[..count]),
            _ => break,
        }
    }
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

fn mark_attach_failed(id: u64, error: String, shared: &Mutex<Shared>, pending: &PendingSessions) {
    let mut guard = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.attach_state = TerminalAttachStatus::Failed;
    guard.attach_error = Some(error);
    (guard.gone, guard.dirty) = (true, true);
    guard.state.running = false;
    drop(guard);
    pending.mark(id);
}

fn mark_gone(id: u64, shared: &Mutex<Shared>, pending: &PendingSessions) {
    let mut guard = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    (guard.gone, guard.dirty) = (true, true);
    guard.state.running = false;
    drop(guard);
    pending.mark(id);
}

/// This process's umask, for the helper's, from /proc/self/status.
#[cfg(target_os = "linux")]
fn umask() -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("Umask:").and_then(|m| u32::from_str_radix(m.trim(), 8).ok())))
        .unwrap_or(0o022)
}

/// This process's umask, for the helper's: macOS has no /proc, so it is
/// read as romacs-vm reads it there.
#[cfg(target_os = "macos")]
fn umask() -> u32 { romacs_vm::host::umask().unwrap_or(0o022) }

fn reap(child: spawn::Child) {
    std::thread::spawn(move || {
        for _ in 0..40 {
            if spawn::wait(&child.pidfd).is_some_and(spawn::Status::ended) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = spawn::signal(&child.pidfd, None, libc::SIGKILL);
        std::thread::sleep(Duration::from_millis(50));
        let _ = spawn::wait(&child.pidfd);
    });
}

fn default_program() -> std::path::PathBuf {
    let own = std::env::current_exe().unwrap_or_default();
    let beside = |dir: Option<&std::path::Path>| dir.map(|d| d.join("romacs-vm-gui")).filter(|h| h.is_file());
    let host = if own.file_name().is_some_and(|n| n == "romacs-vm-gui") {
        None
    } else {
        beside(own.parent()).or_else(|| beside(own.parent().and_then(std::path::Path::parent)))
    };
    host.unwrap_or(own)
}

/// The session's terminals, each backed by a Protocol v4 helper process.
pub struct Service {
    sessions: HashMap<u64, Session>,
    next_id: u64,
    pending: PendingSessions,
    own_wake: Option<HostWake>,
    program: std::path::PathBuf,
}

impl Default for Service {
    fn default() -> Self {
        Self::new()
    }
}

impl Service {
    /// Standalone service with its own `HostWake` (for tests without a GUI loop).
    #[must_use]
    pub fn new() -> Self {
        let wake = HostWake::default();
        Self {
            sessions: HashMap::new(),
            next_id: 0,
            pending: PendingSessions::new(wake.waker()),
            own_wake: Some(wake),
            program: default_program(),
        }
    }

    /// GUI service waking the editor's shared `HostWake`.
    #[must_use]
    pub fn with_wake(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            sessions: HashMap::new(),
            next_id: 0,
            pending: PendingSessions::new(wake),
            own_wake: None,
            program: default_program(),
        }
    }

    /// Standalone readiness channel for tests using [`Self::new`].
    #[must_use]
    pub fn ready(&self) -> crossbeam_channel::Receiver<()> {
        self.own_wake.as_ref().map_or_else(crossbeam_channel::never, HostWake::ready)
    }

    fn session(&mut self, id: u64) -> Result<&mut Session, String> {
        self.sessions.get_mut(&id).ok_or_else(|| format!("Unknown terminal session {id}"))
    }

    /// Non-blocking attach: starts handshake and reading on the session thread.
    fn attach(&mut self, control: UnixStream, pty: Option<OwnedFd>, columns: u16, rows: u16, child: Option<Owned>) -> Result<u64, String> {
        if columns < 2 || rows == 0 {
            return Err("Terminal dimensions require at least two columns and one row".into());
        }
        let id = self.next_id.checked_add(1).ok_or("Terminal session identifiers exhausted")?;
        let state = State { columns, rows, running: true, ..State::default() };
        let shared = Arc::new(Mutex::new(Shared {
            state,
            marks: Vec::new(),
            unacked: None,
            dirty: false,
            projection: None,
            pending: None,
            gone: false,
            fulls: 0,
            deltas: 0,
            version: proto::VERSION,
            attach_state: TerminalAttachStatus::Pending,
            attach_error: None,
        }));
        let commands = Commands::start_pending(id).map_err(|e| e.to_string())?;
        let reader_control = match control.try_clone() {
            Ok(cloned) => cloned,
            Err(e) => {
                commands.fail();
                return Err(e.to_string());
            }
        };
        if let Err(e) = spawn_session_reader(id, reader_control, pty, (columns, rows), shared.clone(), self.pending.clone(), commands.clone()) {
            commands.fail();
            return Err(e.to_string());
        }
        self.sessions.insert(id, Session { commands, _control: control, shared, _child: child });
        self.next_id = id;
        Ok(id)
    }

    /// Ask the helper to send a fresh baseline revision.
    ///
    /// # Errors
    /// Returns an error if SESSION is unknown or queueing the refresh fails.
    pub fn refresh(&mut self, session: u64) -> Result<(), String> {
        let session = self.session(session)?;
        let mut shared = session.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        shared.unacked = None;
        shared.pending = None;
        drop(shared);
        session.commands.send(kind::REFRESH, Vec::new())
    }

    /// Current projected plain text of SESSION (for service-level diagnostics/tests).
    ///
    /// # Errors
    /// Returns an error if SESSION is unknown.
    pub fn projected_text(&mut self, session: u64) -> Result<String, String> {
        let session = self.session(session)?;
        let shared = session.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let alt = TermMode::from_bits_truncate(shared.state.mode).contains(TermMode::ALT_SCREEN);
        Ok(shared.projection.as_ref().map_or_else(String::new, |p| p.text(alt)))
    }
}

impl TerminalHost for Service {
    fn create(&mut self, shell: &str, directory: &str, columns: u16, rows: u16) -> Result<u64, String> {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        if columns < 2 || rows == 0 {
            return Err("Terminal dimensions require at least two columns and one row".into());
        }
        let env = romacs_vm::host::inherited_env()
            .into_iter()
            .map(|(name, value)| [name.into_vec(), b"=".to_vec(), value.into_vec()].concat())
            .collect();
        let spec = Spec {
            argv: vec![self.program.as_os_str().as_bytes().to_vec(), b"--terminal-helper".to_vec(), shell.as_bytes().to_vec()],
            env,
            cwd: directory.as_bytes().to_vec(),
            umask: umask(),
            setsid: true,
            fds: vec![(0, End::Null), (1, End::Null), (2, End::Null), (3, End::Socket)],
            ..Spec::default()
        };
        let mut child = spawn::spawn(&spec).map_err(|e| format!("Cannot start the terminal's helper {}: {e}", self.program.display()))?;
        let control = UnixStream::from(child.fds.remove(0));
        self.attach(control, None, columns, rows, Some(Owned(Some(child))))
    }

    fn adopt(&mut self, control: OwnedFd, pty: Option<OwnedFd>, columns: u16, rows: u16) -> Result<u64, String> {
        self.attach(UnixStream::from(control), pty, columns, rows, None)
    }

    fn send(&mut self, session: u64, bytes: &[u8]) -> Result<(), String> {
        self.session(session)?.send_input(None, bytes).map(drop)
    }

    fn send_on_screen(&mut self, session: u64, alternate: bool, screen_gen: u64, bytes: &[u8]) -> Result<bool, String> {
        self.session(session)?.send_input(Some((alternate, screen_gen)), bytes)
    }

    fn resize(&mut self, session: u64, columns: u16, rows: u16) -> Result<(), String> {
        if columns < 2 || rows == 0 {
            return Err("Terminal dimensions require at least two columns and one row".into());
        }
        let session = self.session(session)?;
        if !session.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).state.running {
            return Ok(());
        }
        session.commands.send(kind::OPEN, Writer::default().u16(columns).u16(rows).finish())
    }

    fn input_state(&mut self, session: u64) -> Result<TerminalInputState, String> {
        let shared = self.session(session)?.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(input_state_of(&shared.state, shared.attach_state))
    }

    fn changed_sessions(&mut self) -> Vec<u64> {
        self.pending.take()
    }

    fn publication(&mut self, session: u64) -> Result<TerminalPublication, String> {
        let session = self.session(session)?;
        let mut shared = session.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(batch) = shared.pending.take() {
            return Ok(TerminalPublication::Delta(Box::new(batch)));
        }
        if shared.gone && std::mem::take(&mut shared.dirty) {
            return Ok(TerminalPublication::Disconnected);
        }
        Ok(TerminalPublication::Pending)
    }

    fn published(&mut self, session: u64, revision: u64, applied: bool) -> Result<(), String> {
        let session = self.session(session)?;
        let mut shared = session.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if shared.unacked != Some(revision) {
            return Err("Terminal publication acknowledgment lost its revision".into());
        }
        let kind = if applied { kind::ACK } else { kind::REFRESH };
        if !shared.gone {
            session.commands.send(kind, Writer::default().u64(revision).finish())?;
        }
        shared.unacked = None;
        Ok(())
    }

    fn transport_counts(&mut self, session: u64) -> Option<(u64, u64)> {
        let shared = self.sessions.get(&session)?.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Some((shared.fulls, shared.deltas))
    }

    fn helper_version(&mut self, session: u64) -> Option<u16> {
        Some(self.sessions.get(&session)?.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).version)
    }

    fn attach_error(&mut self, session: u64) -> Option<String> {
        self.sessions.get(&session)?.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).attach_error.clone()
    }

    fn close(&mut self, session: u64) -> Result<(), String> {
        let session = self.sessions.remove(&session).ok_or_else(|| format!("Unknown terminal session {session}"))?;
        let _ = session.commands.send(kind::CLOSE, Vec::new());
        Ok(())
    }
}

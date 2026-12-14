//! Ordered wire for terminal input and publication acknowledgments, with
//! deferred connection so session attach never blocks the evaluator thread.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Condvar, Mutex};

use crossbeam_channel::{Receiver, Select, Sender, TryRecvError, TrySendError, bounded};
use romacs_record::record;
use rustix::net::{SendFlags, send};

use super::proto::{CLASS, kind};

/// A send that never waits, and raises no SIGPIPE: `MSG_NOSIGNAL` on Linux.
/// macOS has no such flag; the process ignores SIGPIPE there, as Rust's
/// runtime leaves it, which the stream's other writes rely on everywhere.
#[cfg(target_os = "linux")]
const TRY_SEND: SendFlags = SendFlags::DONTWAIT.union(SendFlags::NOSIGNAL);
#[cfg(target_os = "macos")]
const TRY_SEND: SendFlags = SendFlags::DONTWAIT;

const EXITED: &str = "Terminal session has exited";
const INLINE_KEY_BYTES: usize = 64;
const MAX_INPUT_CHUNK: usize = 1 << 20;
const MAX_RECORD_PAYLOAD: usize = 15 << 20;

fn packet(kind: u16, payload: &[u8]) -> Vec<u8> {
    let mut wire = Vec::new();
    record::encode(0, CLASS, kind, payload, &mut wire);
    wire
}

enum Command {
    Record(u16, Vec<u8>),
    Flush,
}

struct Wire {
    stream: UnixStream,
    tail: Vec<u8>,
}

impl Wire {
    fn write(&mut self, command: Command) -> std::io::Result<bool> {
        if !self.tail.is_empty() {
            self.stream.write_all(&self.tail)?;
            self.tail.clear();
        }
        match command {
            Command::Record(kind, bytes) => {
                if kind == kind::INPUT || kind == kind::INPUT_GEN {
                    let (header, data) = if kind == kind::INPUT_GEN {
                        bytes.split_at_checked(8).unwrap_or((&[], &bytes))
                    } else {
                        (&[][..], bytes.as_slice())
                    };
                    if data.len() <= MAX_INPUT_CHUNK {
                        self.stream.write_all(&packet(kind, &bytes))?;
                    } else {
                        for chunk in data.chunks(MAX_INPUT_CHUNK) {
                            let mut payload = Vec::with_capacity(header.len() + chunk.len());
                            payload.extend_from_slice(header);
                            payload.extend_from_slice(chunk);
                            self.stream.write_all(&packet(kind, &payload))?;
                        }
                    }
                    return Ok(true);
                }
                self.stream.write_all(&packet(kind, &bytes))?;
                Ok(kind != kind::CLOSE)
            }
            Command::Flush => Ok(true),
        }
    }
}

enum WireState {
    Pending,
    Connected(Wire),
    Closed,
}

#[derive(Clone)]
pub(crate) struct Commands {
    input: Sender<Command>,
    control: Sender<Command>,
    wire: Arc<(Mutex<WireState>, Condvar)>,
}

impl Commands {
    fn channels(state: WireState) -> (Self, Receiver<Command>, Receiver<Command>) {
        let (input, keys) = bounded(64);
        let (control, updates) = bounded(4);
        let wire = Arc::new((Mutex::new(state), Condvar::new()));
        (Self { input, control, wire }, keys, updates)
    }

    /// Start a command writer waiting for [`Self::connect`] or [`Self::fail`].
    pub(crate) fn start_pending(id: u64) -> std::io::Result<Self> {
        let (commands, keys, updates) = Self::channels(WireState::Pending);
        let wire = Arc::clone(&commands.wire);
        std::thread::Builder::new().name(format!("term-send-{id}")).spawn(move || {
            if wait_connected(&wire) {
                drain(&wire.0, &keys, &updates);
            }
            let mut guard = wire.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let WireState::Connected(w) = &*guard {
                let _ = w.stream.shutdown(std::net::Shutdown::Both);
            }
            *guard = WireState::Closed;
        })?;
        Ok(commands)
    }

    /// Attach the connected conversation stream after the handshake finishes.
    pub(crate) fn connect(&self, stream: UnixStream) {
        let mut guard = self.wire.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*guard, WireState::Pending) {
            *guard = WireState::Connected(Wire { stream, tail: Vec::new() });
            self.wire.1.notify_all();
        }
    }

    /// Abort a pending connection when the helper handshake failed.
    pub(crate) fn fail(&self) {
        let mut guard = self.wire.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*guard, WireState::Pending) {
            *guard = WireState::Closed;
            self.wire.1.notify_all();
        }
    }

    pub(crate) fn send(&self, kind: u16, bytes: Vec<u8>) -> Result<(), String> {
        if kind == kind::INPUT {
            if bytes.len() <= INLINE_KEY_BYTES && self.try_key(kind, &bytes)? {
                return Ok(());
            }
            return queue(&self.input, Command::Record(kind, bytes));
        }
        if kind == kind::INPUT_GEN {
            if bytes.len() < 8 {
                return Err("Malformed generated terminal input".into());
            }
            if bytes.len() <= INLINE_KEY_BYTES + 8 && self.try_key(kind, &bytes)? {
                return Ok(());
            }
            return queue(&self.input, Command::Record(kind, bytes));
        }
        if bytes.len() > MAX_RECORD_PAYLOAD {
            return Err("Terminal command payload exceeds record limit".into());
        }
        let tx = match kind {
            kind::ACK | kind::REFRESH | kind::CLOSE => &self.control,
            _ => &self.input,
        };
        queue(tx, Command::Record(kind, bytes))
    }

    /// Write a short key directly on the editor thread when the wire is idle.
    fn try_key(&self, kind: u16, bytes: &[u8]) -> Result<bool, String> {
        let Ok(mut state) = self.wire.0.try_lock() else { return Ok(false) };
        let WireState::Connected(wire) = &mut *state else { return Ok(false) };
        if !self.input.is_empty() || !self.control.is_empty() || !wire.tail.is_empty() {
            return Ok(false);
        }
        let mut bytes = packet(kind, bytes);
        match send(&wire.stream, &bytes, TRY_SEND) {
            Ok(0) | Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => Ok(false),
            Ok(n) => {
                if n < bytes.len() {
                    bytes.drain(..n);
                    wire.tail = bytes;
                    queue(&self.input, Command::Flush)?;
                }
                Ok(true)
            }
            Err(_) => Err(EXITED.into()),
        }
    }
}

fn wait_connected(wire: &(Mutex<WireState>, Condvar)) -> bool {
    let mut guard = wire.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    while matches!(*guard, WireState::Pending) {
        guard = wire.1.wait(guard).unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    matches!(*guard, WireState::Connected(_))
}

fn drain(wire: &Mutex<WireState>, keys: &Receiver<Command>, updates: &Receiver<Command>) {
    let mut ready = Select::new_biased();
    ready.recv(updates);
    ready.recv(keys);
    loop {
        ready.ready();
        let mut guard = wire.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let WireState::Connected(w) = &mut *guard else { break };
        let mut command = updates.try_recv();
        if matches!(command, Err(TryRecvError::Empty)) {
            command = keys.try_recv();
        }
        match command {
            Ok(command) => if !matches!(w.write(command), Ok(true)) { break },
            Err(TryRecvError::Empty) => {}
            _ => break,
        }
    }
}

fn queue(tx: &Sender<Command>, command: Command) -> Result<(), String> {
    tx.try_send(command).map_err(|error| match error {
        TrySendError::Full(_) => "Terminal command queue is full".into(),
        TrySendError::Disconnected(_) => EXITED.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn idle_key_writes_inline_and_pending_queues_until_connect() {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(std::time::Duration::from_secs(1))).unwrap();
        let commands = Commands::start_pending(1).unwrap();
        commands.send(kind::INPUT, b"a".to_vec()).unwrap();
        commands.connect(stream);
        let expected = packet(kind::INPUT, b"a");
        let mut got = vec![0; expected.len()];
        peer.read_exact(&mut got).unwrap();
        assert_eq!(got, expected);
        commands.send(kind::CLOSE, vec![]).unwrap();
        let mut tail = Vec::new();
        peer.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, packet(kind::CLOSE, &[]));
    }

    #[test]
    fn queued_resizes_cannot_starve_control_acks() {
        let (stream, _) = UnixStream::pair().unwrap();
        let (commands, keys, updates) = Commands::channels(WireState::Connected(Wire { stream, tail: Vec::new() }));
        for _ in 0..64 {
            commands.send(kind::OPEN, vec![1]).unwrap();
        }
        commands.send(kind::ACK, vec![3]).unwrap();
        assert!(matches!(updates.try_recv(), Ok(Command::Record(kind::ACK, payload)) if payload == [3]));
        assert_eq!(keys.len(), 64);
    }

    #[test]
    fn oversized_input_is_chunked_without_panicking_record_encode() {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let commands = Commands::start_pending(2).unwrap();
        commands.connect(stream);
        let total = 17 << 20;
        let big = vec![b'x'; total];
        let reader = std::thread::spawn(move || {
            let mut decoder = romacs_record::Decoder::default();
            let mut buf = vec![0u8; 64 << 10];
            let (mut received, mut chunks) = (0usize, 0usize);
            while received < total {
                let n = peer.read(&mut buf).unwrap();
                assert!(n > 0, "EOF after {received} bytes");
                decoder.push(&buf[..n]);
                while let Ok(Some(rec)) = decoder.pop() {
                    if rec.kind == kind::INPUT {
                        received += rec.payload.len();
                        chunks += 1;
                    }
                }
            }
            (received, chunks)
        });
        commands.send(kind::INPUT, big).unwrap();
        let (received, chunks) = reader.join().unwrap();
        commands.send(kind::CLOSE, vec![]).unwrap();
        assert_eq!(received, total);
        assert!(chunks >= 17, "expected >= 17 bounded chunks, got {chunks}");
    }
}

//! `romacs-agent-host --dir DIR --socket SOCKET -- PROGRAM ARG...`: the
//! supervisor of one agent session (lisp/agents/romacs-agent.el). It runs the
//! harness (Claude Code's stream-json CLI, or any program speaking lines),
//! owns its stdin and stdout, and outlives every Romacs server: a server
//! attaches over SOCKET, is sent the journal from a sequence number on and
//! then each new line, and writes lines to the harness. When the server
//! exits, crashes or is replaced, the harness and its turn go on; the next
//! server attaches and replays. A session whose DIR is removed is gone: its
//! harness is ended, and the host exits with it.
//!
//! DIR/journal.jsonl holds every line, one record each: `{"seq":N,"t":SECS,
//! "out":LINE}` for the harness's output, `"in"` for what was written to it,
//! and a last `{"seq":N,"t":SECS,"exit":STATUS}`. Output JSON is kept
//! compact with sorted object keys and its scalar spellings. The copy
//! repairs lone surrogate escapes. A refused line is kept as a string.
//! A record that ends a turn (a
//! `result`) is synced to disk. DIR/host.json names the host's and the
//! harness's pids. One server is attached at a time: another is refused
//! unless it steals the attachment, which closes the first's connection.
//!
//! The socket speaks lines: the server's first is `{"attach":{"from":N,
//! "steal":BOOL}}`, then `{"write":LINE}` for each line to the harness and
//! `{"note":OBJECT}` for a record of the server's own: journaled in its
//! place among the harness's lines, never written to it. With `"journal":LINE`
//! beside a write, that line is journaled in its place: a message carrying
//! image bytes is kept as a reference, as a replay reads every record.
//!
//! `--note JSON` journals `{"seq":N,"t":SECS,"note":JSON}` as the run's
//! first record, before anything the harness writes: never written to
//! the harness, it marks where this run starts (a server folding a
//! harness's startup state from the journal starts over there).
//!
//! `--input FILE` gives a harness that reads its whole stdin (one run per
//! turn, its prompt on stdin) FILE as that input: journaled as an `"in"`
//! record, written, and the stdin closed, with no server needed; FILE is
//! then removed. That record is always `{"prompt":TEXT,"images":JSON}`, made
//! here with TEXT a string: a prompt is never read as JSON, so its words cannot
//! pose as attachments. `--input-images JSON` gives what the user attached,
//! and `--input-tag JSON` the request it answers, kept as `"romacsRequest"`
//! beside them: what finds the prompt in the records again.
//!
//! Once a line written to the harness has reached its stdin, whole, the host
//! journals `{"seq":M,"t":SECS,"written":SEQ}`, SEQ being that line's `"in"`
//! record: a reader knows the harness was given it, even after a restart.
//! A line whose write failed has none, and nor may one the harness took
//! just before it exited: its exit settles every request `written` would
//! have, as an answer no longer waiting on the harness.  Nothing is
//! journaled after the exit. `--detach` starts it detached ([`host_detach`]).
#![forbid(unsafe_code)]

mod host_detach;
mod host_ring;

use serde_json::{Value as Json, json};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const USAGE: &str = "usage: romacs-agent-host [--detach] --dir DIR --socket SOCKET [--input FILE] [--input-images JSON] [--input-tag JSON] [--note JSON] [--seq-floor N] [--ring [--log PATH]] (-- PROGRAM [ARG...] | --notes-only)";

struct Config {
    dir: PathBuf,
    socket: PathBuf,
    input: Option<PathBuf>,
    note: Option<Json>,
    input_images: Option<Json>,
    input_tag: Option<Json>,
    /// Memory-only ring mode (`--ring`): zero `out` records on disk, atomic
    /// `status.json`, and ring replay on attach or `{"ring":true}`.
    ring: bool,
    /// Harness log path (`--log PATH`) scanned incrementally on demand.
    log: Option<PathBuf>,
    /// The seq a run numbers on from at least (`--seq-floor N`): the
    /// session's last, wherever its records are.
    seq_floor: u64,
    /// No harness (`--notes-only`): it keeps the notes the server that
    /// attaches sends, and ends with that attachment.  A session's records
    /// are written by its host alone, this one when no harness runs.
    notes_only: bool,
    argv: Vec<String>,
}

fn parse(args: Vec<String>) -> Result<Config, String> {
    let mut args = args.into_iter();
    let (mut dir, mut socket, mut input, mut note) = (None, None, None, None);
    let (mut input_images, mut input_tag) = (None, None);
    let (mut ring, mut log, mut seq_floor, mut notes_only) = (false, None, 0u64, false);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dir" => dir = args.next().map(PathBuf::from),
            "--socket" => socket = args.next().map(PathBuf::from),
            "--input" => input = Some(args.next().map(PathBuf::from).ok_or(USAGE)?),
            "--input-images" => input_images = Some(args.next().and_then(|t| serde_json::from_str(&t).ok()).ok_or(USAGE)?),
            "--input-tag" => input_tag = Some(args.next().and_then(|t| serde_json::from_str(&t).ok()).ok_or(USAGE)?),
            "--note" => note = Some(args.next().and_then(|t| serde_json::from_str::<Json>(&t).ok()).ok_or(USAGE)?),
            "--ring" => ring = true,
            "--log" => log = Some(args.next().map(PathBuf::from).ok_or(USAGE)?),
            "--seq-floor" => seq_floor = args.next().and_then(|t| t.parse().ok()).ok_or(USAGE)?,
            "--notes-only" => notes_only = true,
            "--" => break,
            _ => return Err(USAGE.into()),
        }
    }
    let argv: Vec<String> = args.collect();
    match (dir, socket) {
        (Some(dir), Some(socket)) if (argv.is_empty() == notes_only) && socket.is_absolute() =>
            Ok(Config { dir, socket, input, note, input_images, input_tag, ring, log, seq_floor, notes_only, argv }),
        _ => Err(USAGE.into()),
    }
}

/// The journal and the attached server, under one lock: a record is
/// journaled and sent in the same order for every reader.
struct Shared {
    seq: u64,
    store: Store,
    attached: Option<(u64, UnixStream)>,
    next_attachment: u64,
    /// The harness's stdin, its own lock: a slow harness never holds up
    /// journaling or the exit.
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    /// The harness's exit is journaled: nothing more is, so a late writer
    /// never numbers a record after it, where the session's next host may
    /// be numbering its own.
    closed: bool,
}

/// How long a write to the attached server may block before it is
/// detached: a stalled reader never holds up the journal or the exit.
const ATTACHED_WRITE: std::time::Duration = std::time::Duration::from_secs(2);

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// One journal record of LINE under KEY, kept as JSON when it is JSON.
/// The bytes of a harness's output read at a time, and the most of its
/// lines journaled and sent in one write.
const OUTPUT_READ: usize = 1 << 16;
const OUTPUT_BATCH: usize = 4096;

/// The same record for the store and the attached server.
struct Record {
    seq: u64,
    kind: &'static str,
    text: String,
}

impl Record {
    fn json(seq: u64, kind: &'static str, time: f64, value: &Json) -> Self {
        Self { seq, kind, text: json!({"seq": seq, "t": time, kind: value}).to_string() }
    }
}

fn record(seq: u64, kind: &'static str, line: &str) -> Record {
    record_at(seq, kind, line, now())
}

fn record_at(seq: u64, kind: &'static str, line: &str, time: f64) -> Record {
    if kind == "out" {
        if let Some(payload) = romacs_json::compact::copy(line.as_bytes()).ok()
            .and_then(|bytes| String::from_utf8(bytes).ok()) {
            let text = format!(r#"{{"out":{payload},"seq":{seq},"t":{}}}"#, json!(time));
            return Record { seq, kind, text };
        }
        return Record::json(seq, kind, time, &json!(line));
    }
    let value = serde_json::from_str::<Json>(line).unwrap_or_else(|_| Json::String(line.to_owned()));
    Record::json(seq, kind, time, &value)
}

/// Join whole records for a single write.
fn record_lines(records: &[Record]) -> String {
    let mut lines = String::with_capacity(records.iter().map(|record| record.text.len() + 1).sum());
    for record in records {
        lines.push_str(&record.text);
        lines.push('\n');
    }
    lines
}

/// How long a record waits before it is tried again while it cannot be
/// kept, and how long before the attached server is told storage fails.
const STORE_RETRY: std::time::Duration = std::time::Duration::from_millis(100);
const STORE_FAILING: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether harness output LINE is a thinking-token counter: a count the next
/// one supersedes, which no reader folds, sent but not kept.
fn counter(line: &str) -> bool {
    line.contains("\"subtype\":\"thinking_tokens\"") && line.contains("\"type\":\"system\"")
}

/// Whether harness output LINE is a part of a tool call's input as Claude
/// streams it: the call's whole record says it again, and no reader folds
/// the parts (they only mark their message as streamed, which holds back
/// text and thinking alone, whose own deltas mark it).
fn input_delta(line: &str) -> bool {
    line.contains("\"input_json_delta\"") && line.contains("\"stream_event\"")
        && serde_json::from_str::<Json>(line).is_ok_and(|event| event["type"] == "stream_event"
            && event["event"]["type"] == "content_block_delta" && event["event"]["delta"]["type"] == "input_json_delta")
}

/// Where a session's records are kept: its journal file, or a ring in
/// memory (`--ring`).
enum Store {
    /// CUT, when set, is where a failed write's line began, not yet cut
    /// back to: nothing is appended before it is.  LEN is where the next
    /// line begins: the file's length, kept here, not asked of the file a
    /// line at a time (a flood's lines are many).  RING, a harness's host's
    /// hot tail (none for a notes-only host's), is what a cold attach replays.
    Journal { file: File, path: PathBuf, cut: Option<u64>, len: u64, ring: Option<host_ring::RingStore> },
    Ring(host_ring::RingStore),
}

/// RECORDS as a ring keeps them.
fn ring_batch(records: &[Record]) -> Vec<host_ring::RingRecord<'_>> {
    records.iter().map(|r| host_ring::RingRecord { seq: r.seq, kind: r.kind, text: &r.text }).collect()
}

impl Store {
    /// The journal FILE at PATH, appended to from its end: its length
    /// known, or none (a failed write is cut back to where it began).
    fn journal(file: File, path: PathBuf) -> Result<Store, String> {
        let len = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?.len();
        Ok(Store::Journal { file, path, cut: None, len, ring: None })
    }

    fn open(dir: &Path) -> Result<Store, String> {
        let path = dir.join("journal.jsonl");
        let file = OpenOptions::new().create(true).append(true).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Store::journal(file, path)
    }

    /// Keep RECORDS with their metadata, in order, all or none: one write of
    /// the journal; on disk before this returns when SYNC.
    fn keep(&mut self, records: &[Record], sync: bool) -> Result<(), String> {
        match self {
            Store::Journal { file, cut, len, ring, .. } => {
                // A write that fails part way (a full disk) is undone, so its
                // retry appends a whole line, never one after a fragment; a
                // cut that failed too is made before anything more is written.
                if let Some(start) = *cut {
                    file.set_len(start).map_err(|e| e.to_string())?;
                    *cut = None;
                    *len = start;
                }
                let start = *len;
                let lines = record_lines(records);
                if let Err(error) = file.write_all(lines.as_bytes()) {
                    if file.set_len(start).is_err() { *cut = Some(start); }
                    return Err(error.to_string());
                }
                *len = start + lines.len() as u64;
                if sync { let _ = file.sync_data(); }
                // Kept already: a status that fails is said, never kept again.
                if let Some(ring) = ring && let Err(error) = ring.keep(&ring_batch(records)) {
                    eprintln!("romacs-agent-host: status: {error}");
                }
                Ok(())
            }
            Store::Ring(ring) => ring.keep(&ring_batch(records)),
        }
    }

    fn publish_status(&self) -> Result<(), String> {
        match self {
            Store::Ring(ring) | Store::Journal { ring: Some(ring), .. } => ring.publish_status(),
            Store::Journal { .. } => Ok(()),
        }
    }

    /// The attachment's acknowledgement; a journal's hot tail's says it replayed a `coldSummary` (COLD).
    fn ack_json(&self, id: u64, harness: bool, cold: bool) -> Json {
        match self {
            Store::Ring(ring) => ring.ack_json(id, harness, "ring"),
            Store::Journal { ring: Some(ring), .. } if harness && cold => ring.ack_json(id, true, "coldSummary"),
            _ if harness => json!({"attached": id}),
            _ => json!({"attached": id, "notesOnly": true}),
        }
    }

    fn chat_snapshot(&mut self) -> Option<(Vec<String>, Json)> {
        match self {
            Store::Ring(ring) => Some(ring.chat_snapshot()),
            _ => None,
        }
    }

    /// The seq to number on from, its last record's or FLOOR if higher, and
    /// its prompts' last request id, 0 for none.
    fn tip(&self, floor: u64) -> (u64, u64) {
        let (seq, request) = match self {
            Store::Journal { path, .. } => host_ring::journal_tip(path),
            Store::Ring(ring) => (ring.last_numbered(), 0),
        };
        (seq.max(floor), request)
    }

    /// Call EACH with every kept record from seq FROM on, in order; false
    /// when EACH does or the journal cannot be read.  A journal's hot tail
    /// serves a cold attach (FROM 0, its summary alone) and one past its last
    /// record; the journal the rest.
    fn replay(&mut self, from: u64, mut each: impl FnMut(&str) -> bool) -> bool {
        match self {
            Store::Journal { file, path, ring, .. } => {
                if let Some(ring) = ring.as_mut().filter(|ring| from == 0 || from > ring.last_numbered()) {
                    return ring.replay(from, each);
                }
                let _ = file.flush();
                let Ok(read) = File::open(&*path) else { return false };
                for line in BufReader::new(read).lines() {
                    let Ok(line) = line else { return false };
                    let seq = serde_json::from_str::<Json>(&line).ok().and_then(|r| r.get("seq")?.as_u64()).unwrap_or(0);
                    if seq >= from && !each(&line) { return false; }
                }
                true
            }
            Store::Ring(ring) => ring.replay(from, each),
        }
    }
}

impl Shared {
    /// Keep RECORD and send it to the attached server: kept first (on disk
    /// when SYNC), so whatever is
    /// sent can be replayed.
    fn append(&mut self, record: Record, sync: bool) {
        self.append_all(&[record], sync);
    }

    /// Keep RECORDS with their metadata, then send them to the attached server
    /// in one write: kept first, as `append' keeps one.
    fn append_all(&mut self, records: &[Record], sync: bool) {
        if records.is_empty() || self.closed { return; }
        {
            // Timed from the first try: each waits its busy timeout too.
            let since = std::time::Instant::now();
            let mut said = false;
            let mut told = false;
            // Kept before it is sent, whatever fails: a busy database, a full
            // disk or an I/O error holds up the harness's output (its pipe
            // fills) until the record is kept, never sends one it could not
            // replay.
            while let Err(error) = self.store.keep(records, sync) {
                if !said { said = true; eprintln!("romacs-agent-host: store: {error}"); }
                std::thread::sleep(STORE_RETRY);
                if since.elapsed() >= STORE_FAILING && !told {
                    told = true;
                    self.send(&json!({"storage": "failing"}).to_string());
                }
            }
        }
        if self.attached.is_some() { self.send_lines(&record_lines(records)); }
    }

    /// Send TEXT, a line, to the attached server.
    fn send(&mut self, text: &str) {
        self.send_lines(&format!("{text}\n"));
    }

    /// Send LINE, whole lines, to the attached server.
    fn send_lines(&mut self, line: &str) {
        if let Some((_, stream)) = &mut self.attached
            && stream.write_all(line.as_bytes()).is_err() {
            // Closed, so the server sees its attachment end and attaches again.
            let _ = stream.shutdown(std::net::Shutdown::Both);
            self.attached = None;
        }
    }

    /// Journal the attached server ID's NOTE; a server whose attachment
    /// was stolen journals nothing more.
    fn note(&mut self, id: u64, note: &Json) -> bool {
        if self.attached.as_ref().map(|(attached, _)| *attached) != Some(id) { return false; }
        self.seq += 1;
        let entry = Record::json(self.seq, "note", now(), note);
        // Romacs's own record: as durable as a turn's end.
        self.append(entry, true);
        true
    }

    /// Journal and send the harness's output LINES, as they came: in one
    /// write, a flood's lines that were there together.
    fn output(&mut self, lines: &[String]) {
        let mut records = Vec::with_capacity(lines.len());
        let mut sync = false;
        for line in lines {
            // A ring drops its thinking-token counters and its tools' input
            // deltas, which no reader folds: numbered, they would leave a
            // seq kept nowhere, which a resumed host would number again.
            if matches!(self.store, Store::Ring(_)) && (counter(line) || input_delta(line)) { continue; }
            self.seq += 1;
            sync |= line.contains("\"type\":\"result\"") || line.contains("\"method\":\"turn/completed\"");
            records.push(record(self.seq, "out", line));
        }
        self.append_all(&records, sync);
    }
}

/// Attach STREAM: replay the journal from FROM, then make it the attached
/// server. Done under the lock, so no record is lost or sent twice.
/// Attach a server to the session on STREAM, after replaying what it has
/// not seen; a notes-only host (no HARNESS) says so in its acknowledgement,
/// so a server that wants a supervisor lets it go and looks again.
fn attach(shared: &Arc<Mutex<Shared>>, mut stream: UnixStream, request: &Json, harness: bool) -> Option<u64> {
    let from = request.pointer("/attach/from").and_then(Json::as_u64).unwrap_or(0);
    let steal = request.pointer("/attach/steal").and_then(Json::as_bool).unwrap_or(false);
    let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
    if shared.attached.is_some() && !steal {
        let _ = writeln!(stream, "{}", json!({"refused": "attached", "pid": std::process::id()}));
        return None;
    }
    if stream.set_write_timeout(Some(ATTACHED_WRITE)).is_err() { return None; }
    if !shared.store.replay(from, |line| writeln!(stream, "{line}").is_ok()) { return None; }
    let id = shared.next_attachment + 1;
    // Kept: the server may now act as this session's (its relays' route).
    // Told first, then published: a server gone before it hears this is
    // never the attached one.
    let acknowledgement = shared.store.ack_json(id, harness, from == 0);
    if writeln!(stream, "{acknowledgement}").is_err() { return None; }
    let clone = stream.try_clone().ok()?;
    shared.next_attachment = id;
    // A stolen attachment is closed: its server hears it ended, lets its
    // relays go to the route that now leads to the thief, and does not go on
    // taking the session's calls.
    if let Some((_, stolen)) = shared.attached.replace((id, clone)) {
        let _ = stolen.shutdown(std::net::Shutdown::Both);
    }
    Some(id)
}

/// A server's request: the line for the harness and the line for the journal.
/// A `journal` that is no string refuses the request: falling back to `write`
/// would journal the very bytes it was to keep out.
fn lines_of(request: &Json) -> Option<(String, String)> {
    let write = request.get("write")?.as_str()?.to_owned();
    let journal = match request.get("journal") {
        None => write.clone(),
        Some(journal) => journal.as_str()?.to_owned(),
    };
    Some((write, journal))
}

/// The record of a per-turn prompt TEXT, with the IMAGES attached to it
/// and the request TAG it answers, when given.
fn input_record(seq: u64, text: &str, images: Option<&Json>, tag: Option<&Json>) -> Record {
    let mut input = json!({"prompt": text, "images": images.cloned().unwrap_or_else(|| json!([]))});
    if let Some(tag) = tag { input["romacsRequest"] = tag.clone(); }
    Record::json(seq, "in", now(), &input)
}

impl Shared {
    /// Journal the harness's exit with CODE, the journal's last record.
    fn exit(&mut self, code: i32) {
        self.seq += 1;
        let entry = Record::json(self.seq, "exit", now(), &json!(code));
        self.append(entry, true);
        self.closed = true;
    }

    /// Journal that the line of `"in"` record SEQ reached the harness.
    fn written(&mut self, seq: u64) {
        self.seq += 1;
        let entry = Record::json(self.seq, "written", now(), &json!(seq));
        self.append(entry, false);
    }
}

/// Serve one connection: its attach line, then the lines it writes.
/// Serve one attachment: its notes journaled, and with a HARNESS its
/// other lines too, written to the harness; a notes-only host takes notes
/// alone.
/// Answer a read-only `{"ring":true}` request with the current turn's ring
/// records and metadata without disturbing the active server attachment.
fn serve_ring(shared: &Arc<Mutex<Shared>>, mut stream: UnixStream) {
    if stream.set_write_timeout(Some(ATTACHED_WRITE)).is_err() { return; }
    let snapshot = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).store.chat_snapshot();
    match snapshot {
        Some((lines, meta)) => {
            for line in &lines {
                if writeln!(stream, "{line}").is_err() { return; }
            }
            let _ = writeln!(stream, "{meta}");
        }
        None => { let _ = writeln!(stream, r#"{{"ring":false}}"#); }
    }
    let _ = stream.flush();
}

fn serve(shared: Arc<Mutex<Shared>>, stream: UnixStream, harness: bool) {
    let Ok(reading) = stream.try_clone() else { return };
    let mut lines = BufReader::new(reading).lines();
    let Some(Ok(first)) = lines.next() else { return };
    let Ok(first_json) = serde_json::from_str::<Json>(&first) else { return };
    if first_json.get("ring").and_then(Json::as_bool) == Some(true) {
        serve_ring(&shared, stream);
        return;
    }
    let Some(id) = attach(&shared, stream, &first_json, harness) else { return };
    for line in lines.map_while(Result::ok) {
        let Ok(request) = serde_json::from_str::<Json>(&line) else { continue };
        if let Some(note) = request.get("note") {
            if !shared.lock().unwrap_or_else(|e| e.into_inner()).note(id, note) { return; }
            continue;
        }
        if !harness { continue; }
        let Some((text, journaled)) = lines_of(&request) else { continue };
        // The harness's stdin first, then the journal briefly: lines are
        // journaled in the order they are written, and a writer blocked on
        // a full stdin never holds the journal (the output, the exit).
        let stdin = shared.lock().unwrap_or_else(|e| e.into_inner()).stdin.clone();
        let mut stdin = stdin.lock().unwrap_or_else(|e| e.into_inner());
        let seq = {
            let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
            // A server whose attachment was stolen writes nothing more, nor
            // one whose harness's exit is journaled: a line written now
            // would have no record.
            if shared.closed || shared.attached.as_ref().map(|(attached, _)| *attached) != Some(id) { return; }
            shared.seq += 1;
            let entry = record(shared.seq, "in", &journaled);
            shared.append(entry, false);
            shared.seq
        };
        let written = stdin.as_mut().map(|stdin| writeln!(stdin, "{text}").and_then(|()| stdin.flush()));
        // Still holding the stdin: the next line's records come after these.
        if matches!(written, Some(Ok(()))) {
            shared.lock().unwrap_or_else(|e| e.into_inner()).written(seq);
        } else {
            eprintln!("romacs-agent-host: harness stdin closed");
        }
    }
    let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
    if shared.attached.as_ref().map(|(attached, _)| *attached) == Some(id) { shared.attached = None; }
}

/// Bind SOCKET, replacing only a socket no one listens on.
fn listen(socket: &Path) -> Result<UnixListener, String> {
    if socket.exists() {
        if UnixStream::connect(socket).is_ok() { return Err(format!("{} is live", socket.display())); }
        std::fs::remove_file(socket).map_err(|e| format!("{}: {e}", socket.display()))?;
    }
    if let Some(parent) = socket.parent() { create_private(parent)?; }
    UnixListener::bind(socket).map_err(|e| format!("{}: {e}", socket.display()))
}

fn create_private(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| format!("{}: {e}", dir.display()))
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, text).and_then(|()| std::fs::rename(&temporary, path)).map_err(|e| format!("{}: {e}", path.display()))
}

/// How long a host waits for its session's lock: another host of it (a
/// notes-only one, a run ending) holds it for no longer.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The session's lock, held for the host's life: one host writes a
/// session's records at a time.  Its file is opened close-on-exec, so no
/// child holds it.
fn lock_session(dir: &Path) -> Result<File, String> {
    let path = dir.join("host.lock");
    let file = OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let end = std::time::Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < end =>
                std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(std::fs::TryLockError::WouldBlock) => return Err(format!("{}: another host holds it", path.display())),
            Err(std::fs::TryLockError::Error(e)) => return Err(format!("{}: {e}", path.display())),
        }
    }
}

/// How long a notes-only host waits for its server to attach.
const NOTES_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

fn output_line(line: &[u8]) -> String {
    let text = match std::str::from_utf8(line) {
        Ok(text) => std::borrow::Cow::Borrowed(text),
        Err(_) => String::from_utf8_lossy(line),
    };
    text.trim_end_matches(['\n', '\r']).to_owned()
}

fn host_run_id() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{}-{nanos}", std::process::id())
}

fn resolve_harness(config: &Config) -> String {
    if let Some(h) = config.note.as_ref().and_then(|n| n.get("harness")).and_then(Json::as_str) {
        return h.to_owned();
    }
    if let Ok(text) = std::fs::read_to_string(config.dir.join("manifest.json"))
        && let Ok(doc) = serde_json::from_str::<Json>(&text)
        && let Some(h) = doc.get("harness").and_then(Json::as_str)
    {
        return h.to_owned();
    }
    "claude".to_owned()
}

fn open_store(config: &Config) -> Result<(Store, String), String> {
    let host_run = host_run_id();
    let store = if config.ring {
        let base = host_ring::initial_seq(&config.dir, config.seq_floor);
        Store::Ring(host_ring::RingStore::open_unwritten(&config.dir, config.log.clone(), base, 0, resolve_harness(config), host_run.clone()))
    } else {
        Store::open(&config.dir)?
    };
    Ok((store, host_run))
}

/// `host.json`, then the first `status.json`; a journal host holds its hot
/// tail from SEQ on, its request ids above REQUEST.
fn write_host_meta(config: &Config, harness_pid: u32, (seq, request): (u64, u64), host_run: &str, store: &mut Store) -> Result<(), String> {
    let pid = std::process::id();
    let mut meta = json!({"pid": pid, "harness": harness_pid,
        "socket": config.socket, "started": now(), "argv": config.argv, "hostRun": host_run});
    if let Some(start_time) = romacs_keeper::process_start(pid) { meta["startTime"] = json!(start_time); }
    if config.ring {
        meta["ring"] = json!(true);
        if let Some(log) = &config.log { meta["log"] = json!(log); }
    } else if let Store::Journal { ring, .. } = store {
        meta["coldAttach"] = json!(true);
        *ring = Some(host_ring::RingStore::open_unwritten(&config.dir, None, seq, request, resolve_harness(config), host_run.to_owned()));
    }
    write_atomic(&config.dir.join("host.json"), &meta.to_string())?;
    store.publish_status()
}

fn run(config: Config) -> Result<i32, String> {
    // A notes-only host writes to a session that is there: one whose
    // directory was removed is gone, and is not made again for a note.
    if config.notes_only && !config.dir.is_dir() {
        return Err(format!("{}: the session is gone", config.dir.display()));
    }
    create_private(&config.dir)?;
    // Before the socket and the store: a second host of the session waits
    // here, and never answers for it or numbers its records meanwhile.
    let _lock = lock_session(&config.dir)?;
    let listener = listen(&config.socket)?;
    let (mut store, host_run) = open_store(&config)?;
    // A journal begun anew (its records in an old SQLite store) numbers on
    // from the editor's last seq: the session's seqs go on, never start again.
    let (seq, request) = store.tip(config.seq_floor);
    if config.notes_only { return run_notes(&config, listener, store, seq); }
    let stderr = OpenOptions::new().create(true).append(true).open(config.dir.join("harness.stderr")).map_err(|e| e.to_string())?;
    let mut child = Command::new(&config.argv[0]).args(&config.argv[1..])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(stderr)
        .spawn().map_err(|e| format!("{}: {e}", config.argv[0]))?;
    write_host_meta(&config, child.id(), (seq, request), &host_run, &mut store)?;
    let stdout = child.stdout.take().ok_or("harness stdout")?;
    let mut stdin = child.stdin.take();
    let mut shared = Shared { seq, store, attached: None, next_attachment: 0, stdin: Arc::new(Mutex::new(None)), closed: false };
    // The run's first record: its output is read only from here on.
    if let Some(note) = &config.note {
        shared.seq += 1;
        let entry = Record::json(shared.seq, "note", now(), note);
        shared.append(entry, true);
    }
    let input = match &config.input {
        Some(file) => {
            let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
            shared.seq += 1;
            let entry = input_record(shared.seq, &text, config.input_images.as_ref(), config.input_tag.as_ref());
            shared.append(entry, true);
            let _ = std::fs::remove_file(file);
            Some((shared.seq, text, stdin.take()))
        }
        None => None,
    };
    shared.stdin = Arc::new(Mutex::new(stdin));
    let shared = Arc::new(Mutex::new(shared));
    if let Some((seq, text, mut writer)) = input {
        // Its own thread: a harness slow to read never holds up the host.
        // Journaled `written`, then closed: such a harness reads to its end.
        let writing = shared.clone();
        std::thread::spawn(move || {
            if writer.as_mut().is_some_and(|w| w.write_all(text.as_bytes()).and_then(|()| w.flush()).is_ok()) {
                writing.lock().unwrap_or_else(|e| e.into_inner()).written(seq);
            }
            drop(writer);
        });
    }
    let accepting = shared.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            let shared = accepting.clone();
            std::thread::spawn(move || serve(shared, stream, true));
        }
    });
    // Output is read on its own thread; the harness's exit is watched
    // here, since a descendant that inherited its stdout may keep that
    // open long after the harness itself ended.
    let (drained_tx, drained) = std::sync::mpsc::channel();
    let reading = shared.clone();
    std::thread::spawn(move || {
        let mut reader = BufReader::with_capacity(OUTPUT_READ, stdout);
        let mut line = Vec::new();
        let mut batch: Vec<String> = Vec::new();
        'reading: loop {
            // A line, then those already read in behind it, whole: kept and
            // sent together, a flood in few writes; a line alone at once.
            loop {
                line.clear();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break 'reading,
                    Ok(_) => batch.push(output_line(&line)),
                }
                if batch.len() >= OUTPUT_BATCH || !reader.buffer().contains(&b'\n') { break; }
            }
            reading.lock().unwrap_or_else(|e| e.into_inner()).output(&batch);
            batch.clear();
        }
        if !batch.is_empty() { reading.lock().unwrap_or_else(|e| e.into_inner()).output(&batch); }
        let _ = drained_tx.send(());
    });
    let status = wait_while_kept(&mut child, &config.dir)?;
    // What the harness wrote before it ended, unless a descendant holds
    // its stdout open.
    let _ = drained.recv_timeout(std::time::Duration::from_secs(1));
    let code = status.code().unwrap_or(128 + std::os::unix::process::ExitStatusExt::signal(&status).unwrap_or(0));
    shared.lock().unwrap_or_else(|e| e.into_inner()).exit(code);
    let _ = std::fs::remove_file(&config.socket);
    Ok(0)
}

/// A host with no harness: it keeps the notes its server sends while that
/// server is attached, and ends with the attachment (or when none comes).
fn run_notes(config: &Config, listener: UnixListener, store: Store, seq: u64) -> Result<i32, String> {
    write_atomic(&config.dir.join("host.json"), &json!({"pid": std::process::id(), "harness": null,
        "socket": config.socket, "started": now(), "argv": [], "notesOnly": true}).to_string())?;
    let shared = Arc::new(Mutex::new(Shared { seq, store, attached: None, next_attachment: 0, stdin: Arc::new(Mutex::new(None)), closed: false }));
    let accepting = shared.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            let shared = accepting.clone();
            std::thread::spawn(move || serve(shared, stream, false));
        }
    });
    let start = std::time::Instant::now();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(50));
        let shared = shared.lock().unwrap_or_else(|e| e.into_inner());
        let had = shared.next_attachment > 0;
        if shared.attached.is_none() && (had || start.elapsed() > NOTES_WAIT) { break; }
    }
    // Gone first, so no server attaches to a host about to end.
    let _ = std::fs::remove_file(&config.socket);
    Ok(0)
}

/// How often the host looks at its harness and its session's directory.
const WATCH: std::time::Duration = std::time::Duration::from_millis(250);

/// The harness's exit status. A session whose directory was removed is
/// gone (a test's tree deleted while its harness waits, a session the
/// editor removed): nothing reads what its harness does, so it is ended,
/// and the host with it, rather than kept forever by a harness waiting on
/// its stdin.
fn wait_while_kept(child: &mut std::process::Child, dir: &Path) -> Result<std::process::ExitStatus, String> {
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(status);
        }
        // Gone only when it is confirmed gone: an error reading it (a
        // moment's I/O trouble) is no end of the session.
        if std::fs::metadata(dir).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
            let _ = child.kill();
        }
        std::thread::sleep(WATCH);
    }
}

fn main() {
    use host_detach::Mode;
    let (mode, args) = host_detach::mode(std::env::args().skip(1).collect());
    let result = match mode {
        // Parsed first: a bad command line fails the starter, not a detached host.
        Mode::Detach => parse(args.clone()).and_then(|_| host_detach::detach(args)).map(|()| 0),
        Mode::Detached => { host_detach::become_session(); parse(args).and_then(run) }
        Mode::Run => parse(args).and_then(run),
    };
    let code = result.unwrap_or_else(|error| {
        eprintln!("romacs-agent-host: {error}");
        1
    });
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_session(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("romacs-splice-{name}-{}", std::process::id()));
        create_private(&dir).unwrap();
        dir
    }

    fn last_seq(path: &Path) -> u64 {
        host_ring::journal_tip(path).0
    }

    fn test_shared(store: Store) -> Shared {
        Shared { seq: store.tip(0).0, store, attached: None, next_attachment: 0,
                 stdin: Arc::new(Mutex::new(None)), closed: false }
    }

    fn attached_lines(shared: Shared, from: u64, count: usize) -> Vec<String> {
        let shared = Arc::new(Mutex::new(shared));
        let (server, client) = UnixStream::pair().unwrap();
        client.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        assert_eq!(attach(&shared, server, &json!({"attach":{"from":from}}), true), Some(1));
        let mut lines = BufReader::new(client).lines();
        let records = lines.by_ref().take(count).map(Result::unwrap).collect();
        assert_eq!(lines.next().unwrap().unwrap(), r#"{"attached":1}"#);
        records
    }

    fn splice_shapes() -> Vec<(String, String)> {
        let valid = [
            (r#" {"z":"\/ \u00E9 \uABCD \u0000","nested":{"b":{}, "a":[ ]},"\u0061":1,"a":2} "#,
             r#"{"a":2,"nested":{"a":[],"b":{}},"z":"\/ \u00E9 \uABCD \u0000"}"#),
            (r#"{"z":-9223372036854775809,"u":18446744073709551617,"a":1.2500e+003,"n":-0}"#,
             r#"{"a":1.2500e+003,"n":-0,"u":18446744073709551617,"z":-9223372036854775809}"#),
            (r#"{"\ud800":"discarded","\uFFFD":"\ud800x\uDC00\uD83D\uDE00","a":1}"#,
             r#"{"a":1,"\uFFFD":"�x�\uD83D\uDE00"}"#),
            (r#"{"a":0,"\ud800":1}"#, r#"{"a":0,"�":1}"#),
        ];
        let mut cases: Vec<_> = valid.into_iter().map(|(wire, kept)| (wire.to_owned(), kept.to_owned())).collect();
        for bad in ["1e400", "-1e999999", "null true", "01", "NaN", "1e+", "\u{feff}{}", "\"\0\"",
                    r#""\u00GG""#, r#""\ud800\x""#, "[1,]", "plain text", ""] {
            cases.push((bad.to_owned(), json!(bad).to_string()));
        }
        for bad in ["9".repeat(400), format!("{}{}", "[".repeat(127), "]".repeat(127))] {
            let expected = json!(bad).to_string();
            cases.push((bad, expected));
        }
        cases
    }

    #[test]
    fn splice_shapes_survive_live_attach_and_the_journal() {
        let dir = test_session("shapes");
        let cases = splice_shapes();
        let raw: Vec<_> = cases.iter().map(|(line, _)| line.clone()).collect();
        let (server, client) = UnixStream::pair().unwrap();
        client.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        let mut shared = test_shared(Store::open(&dir).unwrap());
        shared.attached = Some((42, server));
        shared.output(&raw);
        shared.attached = None;
        let live: Vec<_> = BufReader::new(client).lines().map(Result::unwrap).collect();
        assert_eq!(live.len(), cases.len());
        for (i, (line, (_, payload))) in live.iter().zip(&cases).enumerate() {
            let parsed: Json = serde_json::from_str(line).unwrap();
            assert_eq!(line, &format!(r#"{{"out":{payload},"seq":{},"t":{}}}"#, i + 1, parsed["t"]));
        }
        assert_eq!(std::fs::read_to_string(dir.join("journal.jsonl")).unwrap(), live.join("\n") + "\n");
        drop(shared);
        assert_eq!(attached_lines(test_shared(Store::open(&dir).unwrap()), 1, live.len()), live);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_utf8_in_harness_output_is_replaced_before_recording() {
        let dir = test_session("utf8");
        let input = dir.join("feed");
        std::fs::write(&input, b"{\"text\":\"before \xff after\"}\r\n").unwrap();
        let config = Config {
            dir: dir.clone(), socket: dir.join("k"), input: None, note: None,
            input_images: None, input_tag: None, ring: false, log: None, seq_floor: 0,
            notes_only: false, argv: vec!["cat".into(), input.to_str().unwrap().into()],
        };
        assert_eq!(run(config).unwrap(), 0);
        let text = std::fs::read_to_string(dir.join("journal.jsonl")).unwrap();
        let line: Json = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(line["out"], json!({"text": "before � after"}));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_new_journal_numbers_on_from_the_seq_floor() {
        let dir = test_session("floor");
        let input = dir.join("feed");
        std::fs::write(&input, b"{\"text\":\"after the import\"}\n").unwrap();
        let config = Config {
            dir: dir.clone(), socket: dir.join("k"), input: None, note: None,
            input_images: None, input_tag: None, ring: false, log: None, seq_floor: 80,
            notes_only: false, argv: vec!["cat".into(), input.to_str().unwrap().into()],
        };
        assert_eq!(run(config).unwrap(), 0);
        let text = std::fs::read_to_string(dir.join("journal.jsonl")).unwrap();
        let line: Json = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(line["seq"], json!(81));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_harness_whose_session_directory_was_removed_is_ended() {
        let dir = std::env::temp_dir().join(format!("romacs-agent-host-gone-{}", std::process::id()));
        create_private(&dir).unwrap();
        // A harness that waits on its stdin, as an idle agent does.
        let mut child = Command::new("cat").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
        let _stdin = child.stdin.take();
        let removed = dir.clone();
        std::thread::spawn(move || { std::thread::sleep(WATCH * 2); std::fs::remove_dir_all(&removed).unwrap(); });
        let started = std::time::Instant::now();
        let status = wait_while_kept(&mut child, &dir).unwrap();
        assert!(!status.success(), "ended by the host, not by itself: {status:?}");
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "ended within a few looks");
    }

    #[test]
    fn json_lines_are_kept_as_json_and_others_as_strings() {
        let kept: Json = serde_json::from_str(&record(3, "out", r#"{"type":"result"}"#).text).unwrap();
        assert_eq!(kept["out"]["type"], "result");
        let text: Json = serde_json::from_str(&record(4, "out", "plain text").text).unwrap();
        assert_eq!((text["seq"].as_u64(), text["out"].as_str()), (Some(4), Some("plain text")));
    }

    #[test]
    fn a_resumed_journal_numbers_on() {
        let dir = std::env::temp_dir().join(format!("romacs-agent-host-test-{}", std::process::id()));
        create_private(&dir).unwrap();
        let path = dir.join("journal.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", record(1, "out", "a").text, record(2, "in", "b").text)).unwrap();
        assert_eq!(last_seq(&path), 2);
        assert_eq!(last_seq(&dir.join("none")), 0);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn a_kept_attachment_is_acknowledged_after_the_replay_and_a_second_is_refused() {
        let dir = std::env::temp_dir().join(format!("romacs-agent-host-attach-{}", std::process::id()));
        create_private(&dir).unwrap();
        let path = dir.join("journal.jsonl");
        std::fs::write(&path, format!("{}\n", record(1, "out", "a").text)).unwrap();
        let journal = OpenOptions::new().append(true).open(&path).unwrap();
        let shared = Arc::new(Mutex::new(Shared { seq: 1, store: Store::journal(journal, path.clone()).unwrap(), attached: None, next_attachment: 0,
                                                  stdin: Arc::new(Mutex::new(None)), closed: false }));
        let request: Json = serde_json::from_str(r#"{"attach":{"from":1,"steal":false}}"#).unwrap();
        let (server, ours) = UnixStream::pair().unwrap();
        assert_eq!(attach(&shared, server, &request, true), Some(1));
        let mut lines = BufReader::new(ours.try_clone().unwrap()).lines();
        let replayed: Json = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(replayed["seq"], 1);
        let kept: Json = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(kept["attached"], 1);
        let (other, theirs) = UnixStream::pair().unwrap();
        assert_eq!(attach(&shared, other, &request, true), None);
        let refused: Json = serde_json::from_str(&BufReader::new(theirs).lines().next().unwrap().unwrap()).unwrap();
        assert_eq!(refused["refused"], "attached");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn a_notes_only_host_journals_notes_alone() {
        let dir = std::env::temp_dir().join(format!("romacs-agent-host-notes-{}", std::process::id()));
        create_private(&dir).unwrap();
        let path = dir.join("journal.jsonl");
        std::fs::write(&path, "").unwrap();
        let journal = OpenOptions::new().append(true).open(&path).unwrap();
        let shared = Arc::new(Mutex::new(Shared { seq: 0, store: Store::journal(journal, path.clone()).unwrap(), attached: None, next_attachment: 0,
                                                  stdin: Arc::new(Mutex::new(None)), closed: false }));
        let (server, mut ours) = UnixStream::pair().unwrap();
        let serving = std::thread::spawn(move || serve(shared, server, false));
        writeln!(ours, r#"{{"attach":{{"from":1,"steal":false}}}}"#).unwrap();
        writeln!(ours, r#"{{"write":"{{\"type\":\"control_request\"}}"}}"#).unwrap();
        writeln!(ours, r#"{{"note":{{"type":"plan"}}}}"#).unwrap();
        ours.shutdown(std::net::Shutdown::Write).unwrap();
        serving.join().unwrap();
        // Its acknowledgement says what it is.
        let acknowledged: Json = BufReader::new(ours).lines().map_while(Result::ok)
            .filter_map(|l| serde_json::from_str::<Json>(&l).ok()).find(|r| r.get("attached").is_some()).unwrap();
        assert_eq!(acknowledged["notesOnly"], true);
        let journaled = std::fs::read_to_string(&path).unwrap();
        let records: Vec<Json> = journaled.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(records.len(), 1, "{journaled}");
        assert_eq!(records[0]["note"]["type"], "plan");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn a_notes_only_host_journals_notes_past_the_floor() {
        // A session whose earlier records are elsewhere (an old chat's, in
        // SQLite): its notes go on from them, its status as its last run left it.
        let dir = std::env::temp_dir().join(format!("romacs-agent-host-notes-floor-{}", std::process::id()));
        create_private(&dir).unwrap();
        let status = r#"{"hostRun":"1-2","seq":7,"seqReserved":0,"state":"exited","turns":3}"#;
        std::fs::write(dir.join("status.json"), status).unwrap();
        let socket = dir.join("host.sock");
        let config = parse(["--dir", dir.to_str().unwrap(), "--socket", socket.to_str().unwrap(), "--seq-floor", "40",
                            "--notes-only"].map(String::from).to_vec()).unwrap();
        let (store, _) = open_store(&config).unwrap();
        let seq = store.tip(config.seq_floor).0;
        let shared = Arc::new(Mutex::new(Shared { seq, store, attached: None, next_attachment: 0,
                                                  stdin: Arc::new(Mutex::new(None)), closed: false }));
        let (server, mut ours) = UnixStream::pair().unwrap();
        let serving = std::thread::spawn(move || serve(shared, server, false));
        writeln!(ours, r#"{{"attach":{{"from":1,"steal":false}}}}"#).unwrap();
        writeln!(ours, r#"{{"note":{{"type":"plan","on":false}}}}"#).unwrap();
        ours.shutdown(std::net::Shutdown::Write).unwrap();
        serving.join().unwrap();
        let sent: Vec<Json> = BufReader::new(ours).lines().map_while(Result::ok)
            .filter_map(|l| serde_json::from_str::<Json>(&l).ok()).collect();
        let note = sent.iter().find(|r| r.get("note").is_some()).unwrap();
        assert_eq!((note["seq"].as_u64(), &note["note"]["type"]), (Some(41), &json!("plan")));
        let journaled: Json = serde_json::from_str(std::fs::read_to_string(dir.join("journal.jsonl")).unwrap().trim()).unwrap();
        assert_eq!((journaled["seq"].as_u64(), &journaled["note"]["type"]), (Some(41), &json!("plan")));
        assert_eq!(std::fs::read_to_string(dir.join("status.json")).unwrap(), status);
        for file in ["status.json", "journal.jsonl"] { let _ = std::fs::remove_file(dir.join(file)); }
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn a_notes_only_host_never_makes_a_removed_session_again() {
        let dir = std::env::temp_dir().join(format!("romacs-agent-host-gone-session-{}", std::process::id()));
        let socket = std::env::temp_dir().join(format!("romacs-agent-host-gone-{}.sock", std::process::id()));
        let config = parse(["--dir", dir.to_str().unwrap(), "--socket", socket.to_str().unwrap(), "--notes-only"]
            .map(String::from).to_vec()).unwrap();
        assert!(run(config).unwrap_err().contains("the session is gone"));
        assert!(!dir.exists());
    }

    #[test]
    fn a_stolen_attachment_is_closed() {
        let dir = std::env::temp_dir().join(format!("romacs-agent-host-steal-{}", std::process::id()));
        create_private(&dir).unwrap();
        let path = dir.join("journal.jsonl");
        std::fs::write(&path, "").unwrap();
        let journal = OpenOptions::new().append(true).open(&path).unwrap();
        let shared = Arc::new(Mutex::new(Shared { seq: 0, store: Store::journal(journal, path.clone()).unwrap(), attached: None, next_attachment: 0,
                                                  stdin: Arc::new(Mutex::new(None)), closed: false }));
        let attach_request: Json = serde_json::from_str(r#"{"attach":{"from":1,"steal":false}}"#).unwrap();
        let steal_request: Json = serde_json::from_str(r#"{"attach":{"from":1,"steal":true}}"#).unwrap();
        let (first, ours) = UnixStream::pair().unwrap();
        // Before the steal closes the other end, which macOS then refuses.
        ours.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        assert_eq!(attach(&shared, first, &attach_request, true), Some(1));
        let (second, theirs) = UnixStream::pair().unwrap();
        assert_eq!(attach(&shared, second, &steal_request, true), Some(2));
        // The first server reads its acknowledgement, then the end (not a
        // connection left open: the read would time out).
        let mut lines = BufReader::new(ours).lines();
        let kept: Json = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(kept["attached"], 1);
        assert!(lines.next().is_none());
        let kept: Json = serde_json::from_str(&BufReader::new(theirs).lines().next().unwrap().unwrap()).unwrap();
        assert_eq!(kept["attached"], 2);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn a_server_gone_before_its_acknowledgement_is_never_attached() {
        let dir = std::env::temp_dir().join(format!("romacs-agent-host-gone-{}", std::process::id()));
        create_private(&dir).unwrap();
        let path = dir.join("journal.jsonl");
        std::fs::write(&path, "").unwrap();
        let journal = OpenOptions::new().append(true).open(&path).unwrap();
        let shared = Arc::new(Mutex::new(Shared { seq: 0, store: Store::journal(journal, path.clone()).unwrap(), attached: None, next_attachment: 0,
                                                  stdin: Arc::new(Mutex::new(None)), closed: false }));
        let request: Json = serde_json::from_str(r#"{"attach":{"from":1,"steal":false}}"#).unwrap();
        let (server, ours) = UnixStream::pair().unwrap();
        drop(ours);
        assert_eq!(attach(&shared, server, &request, true), None);
        assert!(shared.lock().unwrap().attached.is_none());
        let (next, theirs) = UnixStream::pair().unwrap();
        assert!(attach(&shared, next, &request, true).is_some());
        let kept: Json = serde_json::from_str(&BufReader::new(theirs).lines().next().unwrap().unwrap()).unwrap();
        assert!(kept["attached"].is_u64());
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn a_request_may_journal_another_line_than_it_writes() {
        let both = json!({"write": "bytes", "journal": "reference"});
        assert_eq!(lines_of(&both), Some(("bytes".into(), "reference".into())));
        assert_eq!(lines_of(&json!({"write": "line"})), Some(("line".into(), "line".into())));
        assert_eq!(lines_of(&json!({"journal": "no write"})), None);
        // Not a string: refused, never journaled as what was written.
        assert_eq!(lines_of(&json!({"write": "bytes", "journal": 7})), None);
        assert_eq!(lines_of(&json!({"write": "bytes", "journal": null})), None);
    }

    #[test]
    fn a_turn_s_images_are_journaled_beside_its_text() {
        let with: Json = serde_json::from_str(&input_record(3, "see", Some(&json!(["/a.png"])), None).text).unwrap();
        assert_eq!(with["in"], json!({"prompt": "see", "images": ["/a.png"]}));
        let without: Json = serde_json::from_str(&input_record(3, "see", None, None).text).unwrap();
        assert_eq!(without["in"], json!({"prompt": "see", "images": []}));
        // The request it answers, kept beside them: what finds it again.
        let tagged: Json = serde_json::from_str(&input_record(3, "see", None, Some(&json!("c-7"))).text).unwrap();
        assert_eq!(tagged["in"], json!({"prompt": "see", "images": [], "romacsRequest": "c-7"}));
    }

    #[test]
    fn a_prompt_shaped_like_a_record_stays_its_words() {
        let text = r#"{"text":"quoted","images":["/a.png"]}"#;
        let kept: Json = serde_json::from_str(&input_record(3, text, None, None).text).unwrap();
        assert_eq!(kept["in"]["prompt"], json!(text));
        assert_eq!(kept["in"]["images"], json!([]));
    }

    #[test]
    fn a_line_that_reached_the_harness_is_journaled_written() {
        // Written whole: its `in` record, then `written` naming it.  Its
        // write failed (no stdin): its `in` record alone.
        for (harness, expect_written) in [(true, true), (false, false)] {
            let dir = std::env::temp_dir().join(format!("romacs-agent-host-written-{}-{harness}", std::process::id()));
            create_private(&dir).unwrap();
            let path = dir.join("journal.jsonl");
            std::fs::write(&path, "").unwrap();
            let journal = OpenOptions::new().append(true).open(&path).unwrap();
            let mut child = harness.then(|| Command::new("cat").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap());
            let stdin = child.as_mut().and_then(|child| child.stdin.take());
            let shared = Arc::new(Mutex::new(Shared { seq: 0, store: Store::journal(journal, path.clone()).unwrap(), attached: None,
                                                      next_attachment: 0, stdin: Arc::new(Mutex::new(stdin)), closed: false }));
            let (server, mut ours) = UnixStream::pair().unwrap();
            let serving = std::thread::spawn(move || serve(shared, server, true));
            // A record missing fails the test, never hangs it.
            ours.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            writeln!(ours, r#"{{"attach":{{"from":1,"steal":false}}}}"#).unwrap();
            let mut lines = BufReader::new(ours.try_clone().unwrap()).lines();
            assert_eq!(serde_json::from_str::<Json>(&lines.next().unwrap().unwrap()).unwrap()["attached"], 1);
            writeln!(ours, r#"{{"write":"{{\"type\":\"user\"}}"}}"#).unwrap();
            let input: Json = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            assert_eq!((input["seq"].as_u64(), &input["in"]), (Some(1), &json!({"type": "user"})));
            if expect_written {
                let written: Json = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
                assert_eq!((written["seq"].as_u64(), written["written"].as_u64()), (Some(2), Some(1)));
            }
            ours.shutdown(std::net::Shutdown::Both).unwrap();
            serving.join().unwrap();
            assert_eq!(last_seq(&path), if expect_written { 2 } else { 1 });
            if let Some(mut child) = child { let _ = child.kill(); let _ = child.wait(); }
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_dir(&dir);
        }
    }

    #[test]
    fn a_write_after_the_exit_reaches_neither_journal_nor_harness() {
        let dir = std::env::temp_dir().join(format!("romacs-agent-host-closed-write-{}", std::process::id()));
        create_private(&dir).unwrap();
        let path = dir.join("journal.jsonl");
        std::fs::write(&path, "").unwrap();
        let received = dir.join("received");
        let journal = OpenOptions::new().append(true).open(&path).unwrap();
        // A descendant still holding the harness's stdin: what reaches it is kept.
        let mut child = Command::new("cat").stdin(Stdio::piped()).stdout(File::create(&received).unwrap()).spawn().unwrap();
        let shared = Arc::new(Mutex::new(Shared { seq: 0, store: Store::journal(journal, path.clone()).unwrap(), attached: None,
                                                  next_attachment: 0, stdin: Arc::new(Mutex::new(child.stdin.take())), closed: false }));
        let (server, mut ours) = UnixStream::pair().unwrap();
        let serving = { let shared = shared.clone(); std::thread::spawn(move || serve(shared, server, true)) };
        ours.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        writeln!(ours, r#"{{"attach":{{"from":1,"steal":false}}}}"#).unwrap();
        let mut lines = BufReader::new(ours.try_clone().unwrap()).lines();
        assert_eq!(serde_json::from_str::<Json>(&lines.next().unwrap().unwrap()).unwrap()["attached"], 1);
        shared.lock().unwrap().exit(0);
        let exit: Json = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(exit["exit"], 0);
        writeln!(ours, r#"{{"write":"late"}}"#).unwrap();
        // Its server's connection ends with it: nothing more is taken.
        serving.join().unwrap();
        assert_eq!(last_seq(&path), 1);
        shared.lock().unwrap().stdin.lock().unwrap().take();
        child.wait().unwrap();
        assert_eq!(std::fs::read_to_string(&received).unwrap(), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nothing_is_journaled_after_the_exit() {
        let dir = std::env::temp_dir().join(format!("romacs-agent-host-closed-{}", std::process::id()));
        create_private(&dir).unwrap();
        let path = dir.join("journal.jsonl");
        std::fs::write(&path, "").unwrap();
        let journal = OpenOptions::new().append(true).open(&path).unwrap();
        let mut shared = Shared { seq: 1, store: Store::journal(journal, path.clone()).unwrap(), attached: None, next_attachment: 0,
                                  stdin: Arc::new(Mutex::new(None)), closed: false };
        shared.exit(0);
        // A late writer's acknowledgement: not journaled after the exit.
        shared.written(1);
        assert_eq!(last_seq(&path), 2);
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn a_note_is_journaled_for_the_attached_server_alone() {
        let dir = std::env::temp_dir().join(format!("romacs-agent-host-note-{}", std::process::id()));
        create_private(&dir).unwrap();
        let path = dir.join("journal.jsonl");
        std::fs::write(&path, "").unwrap();
        let journal = OpenOptions::new().append(true).open(&path).unwrap();
        let (server, ours) = UnixStream::pair().unwrap();
        let mut shared = Shared { seq: 4, store: Store::journal(journal, path.clone()).unwrap(), attached: Some((1, server)), next_attachment: 1,
                                  stdin: Arc::new(Mutex::new(None)), closed: false };
        let note = json!({"type": "selection"});
        assert!(shared.note(1, &note));
        assert!(!shared.note(2, &note), "a stolen attachment notes nothing");
        let seen: Json = serde_json::from_str(&BufReader::new(ours).lines().next().unwrap().unwrap()).unwrap();
        assert_eq!((seen["seq"].as_u64(), &seen["note"]), (Some(5), &note));
        assert_eq!(last_seq(&path), 5);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn only_a_tools_input_delta_is_an_input_delta() {
        let event = |kind: &str, delta: &str| format!(r#"{{"type":"{kind}","event":{{"type":"content_block_delta","index":0,"delta":{delta}}}}}"#);
        assert!(input_delta(&event("stream_event", r#"{"type":"input_json_delta","partial_json":"{\"k\":\"stream_event\"}"}"#)));
        for line in [event("stream_event", r#"{"type":"text_delta","text":"\"input_json_delta\" of a \"stream_event\""}"#),
                     event("stream_event", r#"{"type":"signature_delta","signature":"x"}"#),
                     event("assistant", r#"{"type":"input_json_delta","partial_json":"x"}"#),
                     r#"{"type":"user","message":{"content":[{"type":"input_json_delta","x":"stream_event"}]}}"#.to_owned()] {
            assert!(!input_delta(&line), "{line}");
        }
    }

    #[test]
    fn lines_output_together_are_kept_and_sent_in_order_as_one() {
        // Each its own record, numbered in turn, kept in order, then sent
        // in order.
        let dir = std::env::temp_dir().join(format!("romacs-host-batch-{}", std::process::id()));
        let session = dir.join("aaaaaaaa-0000-4000-8000-000000000003");
        std::fs::create_dir_all(&session).unwrap();
        let lines = [r#"{"type":"assistant","n":1}"#, r#"{"type":"system","subtype":"thinking_tokens","tokens":5}"#,
                     r#"{"type":"assistant","n":2}"#, r#"{"type":"result","result":"done"}"#].map(String::from);
        let kept = 4;
        let store = Store::open(&session).unwrap();
        let (server, client) = UnixStream::pair().unwrap();
        let mut shared = Shared { seq: 0, store, attached: Some((1, server)), next_attachment: 1,
                                  stdin: Arc::new(Mutex::new(None)), closed: false };
        shared.output(&lines);
        assert_eq!(shared.store.tip(0).0, kept);
        let mut replayed = Vec::new();
        shared.store.replay(1, |line| { replayed.push(line.to_owned()); true });
        client.set_read_timeout(Some(std::time::Duration::from_secs(1))).unwrap();
        let sent: Vec<String> = BufReader::new(client).lines().take(kept as usize).map(Result::unwrap).collect();
        assert_eq!(sent, replayed);
        let seqs: Vec<u64> = sent.iter().map(|l| serde_json::from_str::<Json>(l).unwrap()["seq"].as_u64().unwrap()).collect();
        assert_eq!(seqs, (1..=kept).collect::<Vec<_>>());
        assert!(sent[0].contains(r#""n":1"#) && sent[kept as usize - 2].contains(r#""n":2"#));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_journal_line_cut_short_is_undone_before_the_next() {
        let path = std::env::temp_dir().join(format!("romacs-host-partial-{}.jsonl", std::process::id()));
        std::fs::write(&path, "{\"seq\":1}\n").unwrap();
        let file = OpenOptions::new().append(true).open(&path).unwrap();
        // A write that took part of its line, its cut failing too: the cut is
        // pending, and the next keep makes it before it appends.
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"seq\":2,\"out").unwrap();
        let mut store = Store::Journal { file, path: path.clone(), cut: Some(10), len: 0, ring: None };
        store.keep(&[Record { seq: 2, kind: "out", text: r#"{"seq":2}"#.to_owned() }], false).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"seq\":1}\n{\"seq\":2}\n");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_argv_follows_the_separator() {
        let config = parse(["--dir", "d", "--socket", "/s", "--", "claude", "-p"].map(String::from).to_vec()).unwrap();
        assert_eq!(config.argv, ["claude", "-p"]);
        assert!(parse(["--dir", "d", "--socket", "relative", "--", "x"].map(String::from).to_vec()).is_err());
        let noted = parse(["--dir", "d", "--socket", "/s", "--note", r#"{"type":"run"}"#, "--", "x"].map(String::from).to_vec()).unwrap();
        assert_eq!(noted.note, Some(json!({"type": "run"})));
        assert!(parse(["--dir", "d", "--socket", "/s", "--note", "not json", "--", "x"].map(String::from).to_vec()).is_err());
        let notes = parse(["--dir", "d", "--socket", "/s", "--notes-only"].map(String::from).to_vec()).unwrap();
        assert!(notes.notes_only && notes.argv.is_empty());
        assert!(parse(["--dir", "d", "--socket", "/s", "--notes-only", "--", "x"].map(String::from).to_vec()).is_err());
        assert!(parse(["--dir", "d", "--socket", "/s"].map(String::from).to_vec()).is_err());
    }

    #[test]
    fn one_host_of_a_session_at_a_time() {
        let dir = std::env::temp_dir().join(format!("romacs-agent-host-lock-{}", std::process::id()));
        create_private(&dir).unwrap();
        let held = lock_session(&dir).unwrap();
        let again = OpenOptions::new().write(true).open(dir.join("host.lock")).unwrap();
        assert!(matches!(again.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
        drop(held);
        // Waiting, as a second host does: a child another test is starting
        // can hold a copy of the lock between its fork and its exec.
        drop(again);
        assert!(lock_session(&dir).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Attach to SHARED from FROM, stealing: the seqs replayed, then the acknowledgement.
    fn attach_seqs(shared: &Arc<Mutex<Shared>>, from: u64) -> (Vec<u64>, Json) {
        let (server, client) = UnixStream::pair().unwrap();
        client.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        assert!(attach(shared, server, &json!({"attach": {"from": from, "steal": true}}), true).is_some());
        let mut seqs = Vec::new();
        for line in BufReader::new(client).lines() {
            let record: Json = serde_json::from_str(&line.unwrap()).unwrap();
            if record.get("attached").is_some() { return (seqs, record); }
            seqs.push(record["seq"].as_u64().unwrap());
        }
        panic!("no acknowledgement");
    }

    #[test]
    fn a_journal_host_s_cold_attach_replays_its_hot_tail_alone() {
        let dir = test_session("cold-tail");
        // An earlier run reserved seqs far ahead: the hot tail numbers on from the journal's last.
        std::fs::write(dir.join("status.json"), r#"{"seq":2,"seqReserved":4098,"turns":4}"#).unwrap();
        std::fs::write(dir.join("journal.jsonl"), format!("{}\n{}\n", record(1, "out", "{}").text, record(2, "out", "{}").text)).unwrap();
        let config = parse(["--dir", dir.to_str().unwrap(), "--socket", "/k", "--", "agy"].map(String::from).to_vec()).unwrap();
        let mut store = Store::open(&dir).unwrap();
        write_host_meta(&config, 0, store.tip(0), "run-t", &mut store).unwrap();
        let read = |file: &str| serde_json::from_str::<Json>(&std::fs::read_to_string(dir.join(file)).unwrap()).unwrap();
        assert_eq!((read("host.json")["coldAttach"].clone(), read("status.json")["seq"].clone()), (json!(true), json!(2)));
        let mut shared = test_shared(store);
        let input = |shared: &mut Shared, line: Json| { shared.seq += 1; let entry = record(shared.seq, "in", &line.to_string()); shared.append(entry, false); };
        let output = |shared: &mut Shared, line: Json| shared.output(&[line.to_string()]);
        shared.seq += 1;
        shared.append(Record::json(shared.seq, "note", now(), &json!({"type": "run", "harness": "agy"})), true);
        for (n, method) in [(1, "initialize"), (2, "session/new")] {
            input(&mut shared, json!({"jsonrpc": "2.0", "id": format!("{method}:{n}"), "method": method}));
            output(&mut shared, json!({"jsonrpc": "2.0", "id": format!("{method}:{n}"), "result": {"sessionId": "s"}}));
        }
        for n in 3..=8 {
            input(&mut shared, json!({"jsonrpc": "2.0", "id": format!("session/prompt:{n}"), "method": "session/prompt", "romacsRequest": n}));
            output(&mut shared, json!({"jsonrpc": "2.0", "method": "session/update", "params": {"n": n}}));
            if n < 8 { output(&mut shared, json!({"jsonrpc": "2.0", "id": format!("session/prompt:{n}"), "result": {"stopReason": "end_turn"}})); }
            // Settings changed while idle, turns before the summary's.
            for (at, update) in [(4, "current_mode_update"), (5, "config_option_update")] {
                let update = json!({"sessionUpdate": update, "configOptions": [{"id": "model"}]});
                if n == at { output(&mut shared, json!({"jsonrpc": "2.0", "method": "session/update", "params": {"update": update}})); }
            }
        }
        let shared = Arc::new(Mutex::new(shared));
        // Its handshake (the run's note, initialize's answer too), its last
        // finished turn and the one under way: not the turns before.
        // Its handshake, the latest settings, its last finished turn and the
        // one under way: not the turns before.
        let (cold, ack) = attach_seqs(&shared, 0);
        assert_eq!(cold, [3, 4, 5, 6, 7, 14, 18, 22, 23, 24, 25, 26]);
        assert_eq!((ack["coldSummary"].clone(), ack.get("ring"), ack["seq"].clone()), (json!(true), None, json!(26)));
        assert_eq!((ack["state"].clone(), ack["doneSeq"].clone(), ack["turns"].clone()), (json!("running"), json!(24), json!(9)));
        assert_eq!(ack["lastRequest"], 8);
        // A warm attach from before the tail reads the journal; one past its
        // end, nothing.  Neither is a summary, so its status is not the ack's.
        let (warm, ack) = attach_seqs(&shared, 1);
        assert_eq!((warm, ack.get("coldSummary")), ((1..=26).collect::<Vec<_>>(), None));
        assert_eq!(attach_seqs(&shared, 27).0, Vec::<u64>::new());
        // A journal it cannot read attaches no one: its records would be skipped.
        std::fs::remove_file(dir.join("journal.jsonl")).unwrap();
        let (server, _client) = UnixStream::pair().unwrap();
        assert!(attach(&shared, server, &json!({"attach": {"from": 1, "steal": true}}), true).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_run_s_request_ids_go_on_above_the_last_kept() {
        let dir = test_session("last-request");
        std::fs::write(dir.join("journal.jsonl"), format!("{}\n", record(1, "in", r#"{"id":"session/prompt:3","romacsRequest":7}"#).text)).unwrap();
        let config = parse(["--dir", dir.to_str().unwrap(), "--socket", "/k", "--", "agy"].map(String::from).to_vec()).unwrap();
        // An older host's status has none: the journal's; a newer one's is
        // kept on, as is its last turn's end.
        for (status, last, done) in [(None, 7, 0), (Some(r#"{"lastRequest":9,"doneSeq":5}"#), 9, 5)] {
            if let Some(text) = status { std::fs::write(dir.join("status.json"), text).unwrap(); }
            let mut store = Store::open(&dir).unwrap();
            write_host_meta(&config, 0, store.tip(0), "run-t", &mut store).unwrap();
            let status: Json = serde_json::from_str(&std::fs::read_to_string(dir.join("status.json")).unwrap()).unwrap();
            assert_eq!((status["lastRequest"].clone(), status["doneSeq"].clone()), (json!(last), json!(done)));
            let ack = store.ack_json(1, true, true);
            assert_eq!((ack["lastRequest"].clone(), ack["doneSeq"].clone()), (json!(last), json!(done)));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_agy_s_mode_and_its_other_options_are_kept_apart() {
        let dir = test_session("settings");
        let config = parse(["--dir", dir.to_str().unwrap(), "--socket", "/k", "--", "agy"].map(String::from).to_vec()).unwrap();
        let mut store = Store::open(&dir).unwrap();
        write_host_meta(&config, 0, store.tip(0), "run-t", &mut store).unwrap();
        let shared = Arc::new(Mutex::new(test_shared(store)));
        let options = |ids: &[&str]| ids.iter().map(|id| json!({"id": id, "currentValue": "v"})).collect::<Vec<_>>();
        let update = |ids: &[&str]| json!({"method": "session/update", "params": {"update": {"sessionUpdate": "config_option_update", "configOptions": options(ids)}}});
        let say = |line: Json| shared.lock().unwrap().output(&[line.to_string()]);
        // Both, then the model alone: the mode stays the first's.
        say(update(&["mode", "model"]));
        say(update(&["model"]));
        assert_eq!(attach_seqs(&shared, 0).0, [1, 2]);
        // The mode set by an answer (idle, the run's startup's too), then by
        // an update: the model stays.
        say(json!({"id": "session/set_config_option:4", "result": {"configOptions": options(&["mode"])}}));
        assert_eq!(attach_seqs(&shared, 0).0, [2, 3]);
        say(json!({"method": "session/update", "params": {"update": {"sessionUpdate": "current_mode_update"}}}));
        assert_eq!(attach_seqs(&shared, 0).0, [2, 3, 4]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ring_socket_serves_snapshots_without_disturbing_attachment_or_writing_journal() {
        let dir = test_session("ring-socket");
        let log = dir.join("claude.jsonl");
        std::fs::write(&log, "{\"type\":\"user\"}\n").unwrap();
        let store = Store::Ring(host_ring::RingStore::open_unwritten(&dir, Some(log), 0, 0, "claude".into(), "run-test".into()));
        store.publish_status().unwrap();
        let mut shared = test_shared(store);
        let (server, client) = UnixStream::pair().unwrap();
        client.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        shared.attached = Some((1, server));
        assert!(shared.note(1, &json!({"type": "run", "harness": "claude"})));
        shared.output(&[r#"{"type":"system","subtype":"init","session_id":"s1"}"#.to_owned()]);
        shared.seq += 1;
        shared.append(record(shared.seq, "in", r#"{"type":"user","message":{"role":"user","content":"hello"}}"#), false);
        shared.output(&[r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"world"}]}}"#.to_owned()]);
        let shared = Arc::new(Mutex::new(shared));

        // Read-only ring snapshot does not steal attachment 1.
        let (ring_srv, ring_cli) = UnixStream::pair().unwrap();
        ring_cli.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        serve_ring(&shared, ring_srv);
        let snap: Vec<Json> = BufReader::new(ring_cli).lines().map(|l| serde_json::from_str(&l.unwrap()).unwrap()).collect();
        assert_eq!(snap.len(), 3);
        assert_eq!(snap[2]["ring"], true);
        assert_eq!(snap[2]["state"], "running");
        assert_eq!(snap[2]["turnSeq"], 3);
        assert_eq!(snap[2]["logEnd"], 16);
        assert_eq!(shared.lock().unwrap().attached.as_ref().map(|(id, _)| *id), Some(1));

        // Original attachment is still alive and receives live output.
        shared.lock().unwrap().output(&[r#"{"type":"result","subtype":"success"}"#.to_owned()]);
        shared.lock().unwrap().attached = None;
        let live: Vec<Json> = BufReader::new(client).lines().map(|l| serde_json::from_str(&l.unwrap()).unwrap()).collect();
        assert_eq!(live.len(), 5);
        assert!(!dir.join("journal.jsonl").exists());
        assert!(dir.join("status.json").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

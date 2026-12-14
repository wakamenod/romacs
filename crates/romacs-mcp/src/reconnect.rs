//! `romacs-mcp --socket PATH --reconnect --session ID [--reply-timeout S] [--restart-pending FILE]`:
//! the relay an agent session's harness runs as its Romacs MCP server
//! (lisp/agents/romacs-agent.el). Unlike the plain relay it reads the lines it
//! copies, so the harness's MCP session outlives the Romacs server it
//! reaches:
//!
//! - it says which session it serves, and its own incarnation, first
//!   (`romacs/hello`), and keeps the harness's `initialize' and
//!   `notifications/initialized';
//! - when the server goes away, each call it had sent and not seen answered
//!   is answered `outcome unknown' (it may have run: the harness asks
//!   `romacs_call_outcome'), but a tool call is first asked of the next
//!   server, within `HOLD` or the reply timeout as a held call waits
//!   (`outcome`): one that never ran is sent again, one that did is
//!   answered its recorded outcome; a call made while no server listens,
//!   or queued to one that went away before taking it, is held and sent
//!   once a server does listen, and answered `not executed' (safe to
//!   repeat) if none has within `HOLD` (a harness started a moment ahead
//!   of its server, a resumed session's route relinked), or, while a
//!   restart of the server is under way (FILE, its pending record,
//!   exists), within the reply timeout: a restart however slow, never an
//!   hour's wait for a server that crashed or never started;
//! - a replayed call joins the held calls: calls in flight together are in
//!   no order the harness can rely on;
//! - held calls go in the order they came; one the harness cancels before a
//!   server takes it is dropped, never sent and never answered;
//! - a call unanswered past the reply timeout (the editor busy) is
//!   withdrawn with `romacs/cancel': answered `not executed' when the
//!   server says it was still queued, else `outcome unknown'; a reply that
//!   comes after is dropped, as the call's outcome is the server's record;
//! - it reconnects, says hello and replays the handshake, and copies lines
//!   again; a reply is forwarded only to a call still waiting for it;
//! - a server that ends each connection at once (a Romacs its session is
//!   not attached to closes its relays) is asked again less and less often,
//!   up to `REFUSED_MAX` apart, and at once when the socket path is
//!   replaced (the route relinked to the process attaching the session):
//!   an orphaned harness costs the editor nothing while it waits;
//! - a writer thread owns the server's socket behind a bounded queue, so a
//!   busy server that stops reading never stops the relay reading the
//!   harness: past the queue a call is refused `not executed';
//! - it answers `romacs_debug_inspect' itself, from the session's inspect
//!   endpoint, and answers `initialize' and `tools/list' itself when the
//!   server is silent, so a harness that starts against a frozen session
//!   can still ask where it is stuck, and says the list changed once the
//!   server answers. The tool's answer is diagnostics: a timed-out call
//!   keeps its own outcome;
//! - it answers `ping` itself when the server's answer is known
//!   (`handshake`): a request that names its protocol era, or one made at a
//!   handshake stage the server's own answers confirm, ready only once it
//!   gave a plain request a result. Anything else (an offer unanswered, a
//!   replay after a reconnect not yet answered, an initialized not yet
//!   confirmed, a line the server would not frame, an id already waiting)
//!   goes to the server, the line as the harness wrote it;
//! - a request under an id still waiting for its answer is refused; one
//!   that reuses the id of a call answered here, whose reply may yet come,
//!   goes to the server under an id of the relay's (`calls`), and its reply
//!   back under the harness's; a call the harness cancels is no longer
//!   waited on;
//! - ids beginning `romacs-relay-` are the relay's own: a harness request
//!   under one, or withdrawing one, is refused.
//! - an id is its JSON token, as the editor reads it (`id`): an integer
//!   past 64 bits is itself, never a float's rounding, and a float is the
//!   editor's to refuse.
//!
//! The harness never sees its MCP server end.
mod calls;
mod handshake;
mod id;
mod outcome;
mod raw;

use calls::{Call, Calls, Place};
use handshake::{Handshake, Tag};
use id::Id;
use outcome::{Looked, STOPPED, unknown};
use serde_json::{Value as Json, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Config {
    pub socket: PathBuf,
    /// Whether `--server` named SOCKET: then it is checked ([`crate::connect`]).
    pub named: bool,
    pub session: String,
    pub reply_timeout: Duration,
    /// The record a restart of the server keeps while it is under way.
    pub restart_pending: Option<PathBuf>,
}

/// How long a withdrawal waits for the server's answer.
const CANCEL_GRACE: Duration = Duration::from_secs(10);

/// A call sent upstream and not answered.
/// Lines waiting for the server; past it a call is refused.
const QUEUE: usize = 64;
/// How long a call is held for a server to listen, no restart under way:
/// a harness started ahead of its server, a route relinked on a resume.
const HOLD: Duration = Duration::from_secs(30);
/// How long `initialize' and `tools/list' wait for the server.
const DISCOVERY: Duration = Duration::from_secs(2);
/// The tool the relay answers itself.
const INSPECT_TOOL: &str = "romacs_debug_inspect";
/// Inspections at once; past them one is refused.
const INSPECTIONS: usize = 4;
/// How long an inspection may take, its connect included.
const INSPECT_LIMIT: Duration = Duration::from_secs(10);
/// The keeper's tick: how often it watches calls and the route.
const TICK: Duration = Duration::from_millis(250);
/// A connection the server ends sooner than this was refused.
const REFUSED_WITHIN: Duration = Duration::from_secs(1);
/// The longest wait between attempts at a server that keeps refusing.
const REFUSED_MAX: Duration = Duration::from_secs(30);

/// A line for the server. With a call, the writer sends it only while that
/// admission is still waiting.
struct Line {
    text: String,
    call: Option<(Id, u64)>,
}

/// The server connection: the queue to its writer, its number, and a handle
/// that shuts both halves down.
struct Upstream {
    number: u64,
    since: Instant,
    queue: SyncSender<Line>,
    control: UnixStream,
}

#[derive(Default)]
struct State {
    /// The server connection while there is one.
    upstream: Option<Upstream>,
    connections: u64,
    /// Admissions and writer tokens, one count.
    tokens: u64,
    calls: Calls,
    /// A call left this connection with the server's reply to it still to
    /// come: the calls after it go under wire ids of the relay's.
    rewire_next: bool,
    /// A withdrawal's id to the call it withdraws: its wire id, admission.
    cancels: HashMap<Id, (Id, u64)>,
    handshake: Handshake,
    /// The harness holds the relay's own tool list, not the server's.
    provisional: bool,
    /// The relay's `tools/list' probe, which ends that.
    probe: Option<Id>,
    /// The harness's own `tools/list' params, which the probe carries: a
    /// stateless client's protocol metadata travels in each request, and
    /// the server refuses a list asked without it. As written.
    list_params: Option<String>,
    probes: u64,
    /// Connections in a row the server ended within `REFUSED_WITHIN`.
    refusals: u32,
    /// When a restart of the server was last seen under way: a held call's
    /// `HOLD` runs from then, as the successor claims the restart's record
    /// before its server listens.
    restart_seen: Option<Instant>,
}

/// How long to wait before the next connection attempt, after FAILURES
/// connects in a row that found no server and REFUSALS connections in a
/// row it ended at once: no server, 100 ms doubling to 2 s; a refusing
/// one, 500 ms doubling to `REFUSED_MAX`.
fn retry_after(failures: u32, refusals: u32) -> Duration {
    let doubled = |base: u64, n: u32, max: Duration| Duration::from_millis(base.saturating_mul(1 << n.min(16))).min(max);
    if refusals > 0 { doubled(250, refusals, REFUSED_MAX) } else { doubled(50, failures.max(1), Duration::from_secs(2)) }
}

/// What the socket path is now: a link's or socket's inode and change
/// time. Relinking a route (rename(2)) or a new listener makes another.
fn path_identity(path: &std::path::Path) -> Option<(u64, i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).ok().map(|m| (m.ino(), m.ctime(), m.ctime_nsec()))
}

/// The relay's own ids, which no harness request takes.
const RESERVED: &str = "romacs-relay-";

fn internal_id(kind: &str, number: u64) -> Id { Id::name(&format!("{RESERVED}{kind}-{number}")) }

fn reserved(id: &Id) -> bool { id.as_str().strip_prefix('"').is_some_and(|id| id.starts_with(RESERVED)) }

/// The relay's request ID of METHOD, with PARAMS, a JSON object, if any.
fn request(id: &Id, method: &str, params: Option<&str>) -> String {
    let params = params.map_or(String::new(), |params| format!(r#","params":{params}"#));
    format!(r#"{{"jsonrpc":"2.0","id":{id},"method":{}{params}}}"#, Json::from(method))
}

/// The answer to ID, under its token as the harness wrote it: FIELD
/// (`result` or `error`) VALUE.
fn response(id: &Id, field: &str, value: &Json) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"{field}":{value}}}"#)
}

/// MESSAGE, of METHOD, under ID, takes or withdraws one of the relay's ids.
/// LINE, MESSAGE parsed, is a `notifications/cancelled' the server reads
/// as one: framed, and no id at all (`"id": null' is an invalid request).
fn cancellation(line: &str, message: &Json) -> bool {
    message.get("method").and_then(Json::as_str) == Some("notifications/cancelled") && message.get("id").is_none()
        && handshake::framed(line, message)
}

/// The wire id CALL, its MESSAGE, FRAMED or not, goes under: false when
/// none will do. While REWIRE (a call let go with its reply to come), a
/// fresh one of the relay's, never its own, which the late reply may take,
/// unless the server refuses the line whatever its id.
fn wire_for(rewire: bool, call: &mut Call, message: Option<&Json>, framed: bool) -> bool {
    if !rewire { return true; }
    if framed { call.rewire(internal_id("u", call.admission), handshake::FRAME_LIMIT); }
    call.wire != call.id || message.is_none_or(|m| handshake::refused(&call.text, m))
}

/// Where a cancellation names its request.
const CANCEL_TARGET: [&str; 2] = ["params", "requestId"];

/// The harness's cancellation LINE, under the call's WIRE id: as written
/// but for that, or, past the editor's frame limit (which would end the
/// connection), with nothing but it.
fn cancellation_for(line: &str, wire: &Id) -> String {
    raw::put(line, &CANCEL_TARGET, wire.as_str()).filter(|text| text.len() <= handshake::FRAME_LIMIT).unwrap_or_else(|| {
        format!(r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{wire}}}}}"#)
    })
}

const DUPLICATE: &str = "Duplicate in-flight request id";

fn trespasses(id: &Id, method: &str, message: Option<&Json>) -> bool {
    let withdrawn = message.and_then(|m| m.pointer("/params/id")).and_then(Json::as_str);
    reserved(id) || (method == "romacs/cancel" && withdrawn.is_some_and(|id| id.starts_with(RESERVED)))
}

/// The answer to a call that cannot be relayed: a tool call gets a tool
/// error the model reads, anything else a JSON-RPC error.
fn refusal(id: &Id, method: &str, text: &str) -> String {
    if method == "tools/call" { tool_answer(id, text, true) } else { response(id, "error", &json!({"code": -32000, "message": text})) }
}

fn tool_answer(id: &Id, text: &str, failed: bool) -> String {
    response(id, "result", &json!({"content": [{"type": "text", "text": text}], "isError": failed}))
}

/// The tool's description, as `tools/list' gives it.
fn inspect_tool() -> Json {
    json!({"name": INSPECT_TOOL,
           "description": "Read the session's Lisp call stack, even while its evaluator is too busy to answer \
                           any other tool. Diagnostics only: it says nothing about a call that timed out.",
           "inputSchema": {"type": "object", "properties": {}},
           "annotations": {"readOnlyHint": true}})
}

/// The server's reply LINE to CALL as the harness asked it: under its own
/// id, and a `tools/list' with the relay's own tool.
fn reply_for(call: &Call, line: &str) -> String {
    if call.wire == call.id && call.method != "tools/list" { return line.to_owned(); }
    let listed = if call.method == "tools/list" { with_inspect(line) } else { None }.unwrap_or_else(|| line.to_owned());
    raw::put(&listed, &["id"], call.id.as_str()).unwrap_or(listed)
}

/// The server's `tools/list` reply LINE with the relay's own tool, its
/// own tools as written.
fn with_inspect(line: &str) -> Option<String> {
    let tools = raw::field(raw::field(line, "result")?, "tools")?;
    let mut tools: Vec<&serde_json::value::RawValue> = serde_json::from_str(tools).ok()?;
    let inspect = serde_json::value::to_raw_value(&inspect_tool()).ok()?;
    tools.push(&inspect);
    raw::put(line, &["result", "tools"], &serde_json::to_string(&tools).ok()?)
}

/// The harness's request ID refused here, for WHY.
fn invalid(id: &Id, why: &str) -> String { response(id, "error", &json!({"code": -32600, "message": why})) }

/// `tools/list' answered with the server silent: the relay's tool alone.
fn local_list(id: &Id) -> String { response(id, "result", &json!({"tools": [inspect_tool()]})) }

/// `initialize' answered with the server silent.
fn local_initialize(id: &Id, version: Option<&Json>) -> String {
    let version = version.cloned().unwrap_or(json!("2025-06-18"));
    response(id, "result", &json!({"protocolVersion": version, "capabilities": {"tools": {"listChanged": true}},
                                   "serverInfo": {"name": "Romacs", "version": "1"}}))
}

fn list_changed() -> String {
    json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}).to_string()
}

const OVERSIZED: &str = "not executed: the request is longer than Romacs reads (131072 bytes); nothing was done.";
const NOT_EXECUTED: &str = "not executed: Romacs is not running or is restarting; nothing was done. Retry shortly.";
const WITHDRAWN: &str = "not executed: Romacs was busy past the reply timeout and the call was withdrawn before it \
                         ran; nothing was done. Retry when Romacs is idle.";

struct Relay {
    state: Mutex<State>,
    stdout: Mutex<std::io::Stdout>,
    config: Config,
    incarnation: String,
    inspections: AtomicUsize,
}

impl Relay {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> { self.state.lock().unwrap_or_else(|e| e.into_inner()) }

    fn to_harness(&self, line: &str) {
        let mut out = self.stdout.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }

    /// Queue a line for the server, without waiting.
    fn send(state: &State, text: String, call: Option<(Id, u64)>) -> bool {
        state.upstream.as_ref().is_some_and(|upstream| upstream.queue.try_send(Line { text, call }).is_ok())
    }

    /// The harness has the relay's list: ask the server for its own, to
    /// say when the list changed.
    fn probe(state: &mut State) {
        if !state.provisional || state.probe.is_some() { return; }
        state.probes += 1;
        let id = internal_id("probe", state.probes);
        if Self::send(state, request(&id, "tools/list", state.list_params.as_deref()), None) { state.probe = Some(id); }
    }

    /// The server is silent or gone: the relay's answer to a discovery call.
    fn settled(call: &Call) -> String {
        if call.method == "initialize" { local_initialize(&call.id, call.version.as_ref()) } else { local_list(&call.id) }
    }

    /// The harness has been given the relay's list. Only now, so that the
    /// change a probe reports always comes after the list it replaces.
    fn listed_locally(&self) {
        let mut state = self.lock();
        state.provisional = true;
        Self::probe(&mut state);
    }

    /// Answer the inspect tool, within its bounds, off the harness's thread:
    /// it waits on the session's endpoint, never on the server's connection.
    fn inspect(self: &Arc<Self>, id: Id) {
        if self.inspections.fetch_add(1, Ordering::SeqCst) >= INSPECTIONS {
            self.inspections.fetch_sub(1, Ordering::SeqCst);
            return self.to_harness(&tool_answer(&id, "too many inspections at once; try again", true));
        }
        let (done, answer) = std::sync::mpsc::channel();
        let relay = self.clone();
        std::thread::spawn(move || {
            let result = crate::inspect_answer(&relay.config.socket, relay.config.named);
            relay.inspections.fetch_sub(1, Ordering::SeqCst);
            let _ = done.send(result);
        });
        let relay = self.clone();
        std::thread::spawn(move || {
            let (text, failed) = match answer.recv_timeout(INSPECT_LIMIT) {
                Ok(Ok(answer)) => (String::from_utf8_lossy(&answer).into_owned(), false),
                Ok(Err(error)) => (format!("no inspect endpoint: {error}"), true),
                Err(_) => ("the inspect endpoint did not answer in time".to_owned(), true),
            };
            relay.to_harness(&tool_answer(&id, &text, failed));
        });
    }

    /// MESSAGE, LINE parsed, under ID, is a `ping` whose answer is known
    /// here: that answer.
    fn local_ping(state: &State, line: &str, id: &Id, message: &Json) -> Option<String> {
        if message.get("method").and_then(Json::as_str) != Some("ping") || !handshake::framed(line, message) {
            return None;
        }
        if state.calls.of(id).is_some() { return None; }
        let empty = json!({});
        Some(match handshake::pong(message.get("params").unwrap_or(&empty), state.handshake.stage())? {
            Ok(result) => response(id, "result", &result),
            Err(error) => response(id, "error", &error),
        })
    }

    /// The harness's LINE, MESSAGE parsed, of METHOD, under ID, answered
    /// here: one of the relay's ids, an id still waiting, a known `ping`.
    fn answer_here(state: &State, line: &str, id: &Id, method: &str, message: Option<&Json>) -> Option<String> {
        if trespasses(id, method, message) { return Some(invalid(id, "Request ID is reserved by the relay")); }
        // One call per id waits: the server would end the connection.
        if state.calls.active(id) { return Some(invalid(id, DUPLICATE)); }
        message.and_then(|m| Self::local_ping(state, line, id, m))
    }

    /// One line from the harness.
    fn from_harness(self: &Arc<Self>, line: &str) {
        let message = raw::read(line);
        let id = message.as_ref().and_then(|_| Id::of(line)).filter(|id| !id.is_null());
        let method = message.as_ref().and_then(|m| m.get("method")).and_then(Json::as_str).unwrap_or("").to_owned();
        let mut state = self.lock();
        if message.as_ref().is_some_and(|m| handshake::refused(line, m)) { return self.forward_refused(state, line, id, &method); }
        if let Some(answer) = id.as_ref().and_then(|id| Self::answer_here(&state, line, id, &method, message.as_ref())) {
            drop(state);
            return self.to_harness(&answer);
        }
        if method == "tools/call" && message.as_ref().and_then(|m| m.pointer("/params/name")).and_then(Json::as_str) == Some(INSPECT_TOOL) {
            drop(state);
            if let Some(id) = id { self.inspect(id); }
            return;
        }
        let framed = message.as_ref().is_some_and(|m| handshake::framed(line, m));
        if message.as_ref().is_some_and(|m| cancellation(line, m)) {
            return Self::cancelled(&mut state, line);
        }
        if method == "tools/list" { state.list_params = raw::field(line, "params").map(str::to_owned); }
        // A line read otherwise here than by the server may be its
        // handshake; one it cannot parse never is (`-32700').
        if message.is_none() && raw::editor_reads(line) { state.handshake.unsure(); }
        let Some(id) = id else {
            let queued = Self::send(&state, line.to_owned(), None);
            if method == "notifications/initialized" && framed && let Some(m) = &message {
                state.handshake.initialized(line, m, queued);
            }
            return;
        };
        self.admit(state, Call::new(id, method, line, message.as_ref()), message.as_ref(), framed);
    }

    /// The harness's LINE, of METHOD, under ID if any, the server refuses as
    /// it frames it: its to refuse, as written, no call waiting on it. Over
    /// its line limit the server ends the connection unanswered, the line
    /// never run: the harness is told so here.
    fn forward_refused(&self, state: std::sync::MutexGuard<'_, State>, line: &str, id: Option<Id>, method: &str) {
        Self::send(&state, line.to_owned(), None);
        drop(state);
        if line.len() > handshake::FRAME_LIMIT && let Some(id) = id.filter(|id| !id.bad()) {
            self.to_harness(&refusal(&id, method, OVERSIZED));
        }
    }

    /// The harness's `notifications/cancelled' LINE. The call it names is
    /// answered: one not yet sent never is, and one sent is cancelled under
    /// its wire id, its reply, if one comes, dropped.
    fn cancelled(state: &mut State, line: &str) {
        let target = Id::at(line, &CANCEL_TARGET);
        if target.as_ref().is_some_and(reserved) { return; }
        let Some(call) = target.and_then(|target| state.calls.of(&target)).and_then(|wire| state.calls.remove(&wire)) else {
            Self::send(state, line.to_owned(), None);
            return;
        };
        if call.method == "initialize" { state.handshake.cancelled(call.admission, call.written()); }
        if !call.written() { return; }
        state.rewire_next = true;
        Self::send(state, cancellation_for(line, &call.wire), None);
    }

    /// Send CALL, its MESSAGE, FRAMED when the server frames its line as it
    /// is, to the server, or hold it for the next, or answer it here.
    fn admit(self: &Arc<Self>, mut state: std::sync::MutexGuard<'_, State>, mut call: Call, message: Option<&Json>,
             framed: bool) {
        state.tokens += 1;
        (call.admission, call.token) = (state.tokens, state.tokens);
        if !wire_for(state.rewire_next, &mut call, message, framed) {
            drop(state);
            return self.to_harness(&invalid(&call.id, "Request cannot go under a fresh id"));
        }
        if state.calls.get(&call.wire).is_some() {
            drop(state);
            return self.to_harness(&invalid(&call.id, DUPLICATE));
        }
        let queued = Self::send(&state, call.text.clone(), Some((call.wire.clone(), call.token)));
        if call.method == "initialize" && let Some(m) = message {
            state.handshake.offered(call.admission, &call.wire, &call.text, m, queued);
        }
        // Under the lock the writer needs, so it finds the call; with no
        // server listening, held for the next one (`hold').
        if queued || (state.upstream.is_none() && !call.discovery()) {
            if !queued { call.place = Place::Held; }
            return state.calls.insert(call);
        }
        // Discovery is answered here, and a call past a full queue (a
        // server that stops reading) refused.
        drop(state);
        if call.discovery() {
            self.to_harness(&Self::settled(&call));
            if call.method == "tools/list" { self.listed_locally(); }
        } else {
            self.to_harness(&refusal(&call.id, &call.method, NOT_EXECUTED));
        }
    }

    /// Send the held calls to the server now listening, in the order they
    /// came, and ask it about the lost ones (`outcome`); what its queue has
    /// no room for waits for the next tick.
    fn send_held(state: &mut State) {
        for wire in state.calls.select(|call| call.held() || call.lost()) {
            let Some(call) = state.calls.get(&wire) else { continue };
            if call.lost() {
                if !Self::ask(state, &wire) { return; }
                continue;
            }
            let (text, token) = (call.text.clone(), call.token);
            if !Self::send(state, text, Some((wire.clone(), token))) { return; }
            if let Some(call) = state.calls.get_mut(&wire) { call.place = Place::Queued; }
        }
    }

    /// One line from the server.
    fn server_line(&self, line: &str) {
        let message = raw::read(line);
        let id = message.as_ref().and_then(|_| Id::of(line)).filter(|id| !id.is_null());
        // Notifications, and the server's own requests, are the harness's.
        let (Some(wire), None) = (id, message.as_ref().and_then(|m| m.get("method"))) else {
            return self.to_harness(line);
        };
        let taken = message.as_ref().is_some_and(|m| m.get("result").is_some());
        let mut state = self.lock();
        // No call waits for it: the relay's own, or one let go, whose
        // answer may still be an offer's.
        let Some(call) = state.calls.remove(&wire) else {
            state.handshake.answered_wire(&wire, taken);
            if reserved(&wire) { self.internal(state, &wire, message.as_ref()); }
            return;
        };
        // Answered before its withdrawal was: that answer is no one's.
        if let Some((cancel, _)) = &call.cancel { state.cancels.remove(cancel); }
        if call.method == "initialize" {
            state.handshake.answered(Tag::Call(call.admission), taken);
        } else if call.legacy && taken {
            state.handshake.confirmed();
        }
        drop(state);
        if !call.answered { self.to_harness(&reply_for(&call, line)); }
    }

    /// The server's MESSAGE answering the relay's own request ID.
    fn internal(&self, mut state: std::sync::MutexGuard<'_, State>, id: &Id, message: Option<&Json>) {
        let taken = message.is_some_and(|m| m.get("result").is_some());
        let replay = state.upstream.as_ref().map(|upstream| internal_id("initialize", upstream.number));
        if replay.as_ref() == Some(id) { return state.handshake.answered(Tag::Replay, taken); }
        if let Some(looked) = self.looked_up(&mut state, id, message) {
            drop(state);
            if let Looked::Answer(answer) = looked { self.to_harness(&answer); }
            return;
        }
        if state.probe.as_ref() == Some(id) {
            state.probe = None;
            if taken && std::mem::take(&mut state.provisional) {
                drop(state);
                self.to_harness(&list_changed());
            }
            return;
        }
        // A withdrawal's answer: the call it names is answered now. One
        // still queued never runs; one that ran may yet reply, and leaves.
        let Some(call) = state.cancels.remove(id).and_then(|(wire, admission)| state.calls.take(&wire, admission)) else {
            return;
        };
        let withdrawn = message.and_then(|m| m.pointer("/result/cancelled")) == Some(&Json::Bool(true));
        state.rewire_next |= !withdrawn;
        drop(state);
        let text = if withdrawn { WITHDRAWN.to_owned() } else { unknown(&call.wire, "it ran past the reply timeout") };
        self.to_harness(&refusal(&call.id, &call.method, &text));
    }

    /// Settle what waits too long: discovery from a silent server, calls
    /// past the reply timeout or held past `HOLD`, withdrawals unanswered.
    fn watch(&self) {
        let now = Instant::now();
        let mut answers = Vec::new();
        let mut state = self.lock();
        let listed = Self::settle_silent(&mut state, now, &mut answers);
        // A full queue refused the last probe: try again while it matters.
        Self::probe(&mut state);
        Self::send_held(&mut state);
        let restarting = self.config.restart_pending.as_ref().is_some_and(|file| file.exists());
        if restarting { state.restart_seen = Some(now); }
        self.withdraw_late(&mut state, now, restarting, &mut answers);
        self.settle_lost(&mut state, now, restarting, &mut answers);
        Self::expire(&mut state, now, &mut answers);
        drop(state);
        for answer in answers { self.to_harness(&answer); }
        if listed { self.listed_locally(); }
    }

    /// A silent server: discovery is answered here, to ANSWERS; true when a
    /// list was. A `tools/list' not yet written is never sent, nor
    /// waited on; an `initialize' not yet written, which still reaches the
    /// server (the calls after it need the handshake), waits for the
    /// writer, cancellable until then. A call sent leaves.
    fn settle_silent(state: &mut State, now: Instant, answers: &mut Vec<String>) -> bool {
        let mut listed = false;
        let silent = state.calls.select(|call| {
            call.discovery() && !call.answered && now.duration_since(call.sent) >= DISCOVERY
        });
        for wire in silent {
            let Some(call) = state.calls.get_mut(&wire) else { continue };
            listed |= call.method == "tools/list";
            answers.push(Self::settled(call));
            let (written, initialize) = (call.written(), call.method == "initialize");
            if initialize && !written {
                call.answered = true;
            } else {
                state.calls.remove(&wire);
            }
            state.rewire_next |= written || initialize;
        }
        listed
    }

    /// Withdraw calls past the reply timeout, or held past `HOLD` with no
    /// restart under way (RESTARTING): one never written is answered at
    /// once, to ANSWERS, and the writer finds it gone.
    fn withdraw_late(&self, state: &mut State, now: Instant, restarting: bool, answers: &mut Vec<String>) {
        let restart_seen = state.restart_seen;
        let late = state.calls.select(|call| {
            let held_since = restart_seen.map_or(call.sent, |seen| seen.max(call.sent));
            !call.discovery() && !call.lost() && call.cancel.is_none()
                && (now.duration_since(call.sent) >= self.config.reply_timeout
                    || (call.held() && !restarting && now.duration_since(held_since) >= HOLD))
        });
        for wire in late {
            let Some(call) = state.calls.get(&wire) else { continue };
            if !call.written() {
                let text = if call.held() { NOT_EXECUTED } else { WITHDRAWN };
                answers.push(refusal(&call.id, &call.method, text));
                state.calls.remove(&wire);
                continue;
            }
            let (cancel_id, admission) = (internal_id("cancel", call.admission), call.admission);
            let withdrawal = request(&cancel_id, "romacs/cancel", Some(&format!(r#"{{"id":{}}}"#, call.wire)));
            // A full queue is a server not reading: the grace ends it too.
            Self::send(state, withdrawal, None);
            state.cancels.insert(cancel_id.clone(), (wire.clone(), admission));
            if let Some(call) = state.calls.get_mut(&wire) { call.cancel = Some((cancel_id, now)); }
        }
    }

    /// Answer, to ANSWERS, calls whose withdrawal went unanswered past the
    /// grace: they leave, their replies, if any come, dropped.
    fn expire(state: &mut State, now: Instant, answers: &mut Vec<String>) {
        let unanswered = state.calls.select(|call| {
            call.cancel.as_ref().is_some_and(|(_, at)| now.duration_since(*at) >= CANCEL_GRACE)
        });
        for wire in unanswered {
            let Some(call) = state.calls.remove(&wire) else { continue };
            if let Some((cancel, _)) = &call.cancel { state.cancels.remove(cancel); }
            state.rewire_next = true;
            answers.push(refusal(&call.id, &call.method, &unknown(&call.wire, "Romacs stayed busy past the reply timeout")));
        }
    }

    /// Connection NUMBER ended: answer what it left unanswered, and release
    /// its writer, which may be stuck on a peer that stopped reading.
    fn lost(&self, number: u64) {
        let mut answers = Vec::new();
        let mut listed = false;
        {
            let mut state = self.lock();
            if state.upstream.as_ref().map(|upstream| upstream.number) != Some(number) { return; }
            if let Some(upstream) = state.upstream.take() {
                let _ = upstream.control.shutdown(std::net::Shutdown::Both);
                state.refusals = if upstream.since.elapsed() < REFUSED_WITHIN { state.refusals.saturating_add(1) } else { 0 };
            }
            state.cancels.clear();
            (state.probe, state.rewire_next) = (None, false);
            state.handshake.lost();
            let now = Instant::now();
            for mut call in state.calls.take_all() {
                if call.answered { continue; }
                listed |= call.method == "tools/list";
                if call.discovery() {
                    answers.push(Self::settled(&call));
                } else if Self::ask_later(&mut state, &mut call, now) {
                    state.calls.insert(call);
                } else if call.written() {
                    answers.push(refusal(&call.id, &call.method, &unknown(&call.wire, STOPPED)));
                } else {
                    // Never taken: held for the next server, under a new
                    // token, so the old connection's writer skips it.
                    state.tokens += 1;
                    (call.token, call.place) = (state.tokens, Place::Held);
                    state.calls.insert(call);
                }
            }
        }
        for answer in answers { self.to_harness(&answer); }
        if listed { self.listed_locally(); }
    }

    /// The server's socket: lines in order, the blocking writes here, with
    /// no lock held. A call no longer waiting is skipped.
    fn write_lines(&self, lines: Receiver<Line>, mut stream: UnixStream) {
        for line in lines {
            if let Some((wire, token)) = &line.call {
                let mut state = self.lock();
                let Some(call) = state.calls.get_mut(wire).filter(|call| call.token == *token) else { continue };
                if call.answered {
                    // Answered here: sent, it leaves, its reply dropped.
                    state.calls.remove(wire);
                    state.rewire_next = true;
                } else if !call.lost() {
                    // A lost call's line is its question (`outcome`).
                    call.place = Place::Written;
                }
            }
            if stream.write_all(format!("{}\n", line.text).as_bytes()).is_err() {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                return;
            }
        }
    }

    /// Connect, say hello and replay the handshake; the connection's
    /// reader runs until it ends.
    fn connect(self: &Arc<Self>) -> bool {
        let Ok(stream) = crate::connect(&self.config.socket, self.config.named) else { return false };
        let Ok(reading) = stream.try_clone() else { return false };
        let Ok(control) = stream.try_clone() else { return false };
        let mut state = self.lock();
        state.connections += 1;
        let number = state.connections;
        let hello = json!({"session": self.config.session, "relay": self.incarnation}).to_string();
        let mut lines = vec![request(&internal_id("hello", number), "romacs/hello", Some(&hello))];
        // The handshake is replayed, the offer under an id of its own.
        lines.extend(state.handshake.replay(&internal_id("initialize", number)));
        let (queue, waiting) = sync_channel(QUEUE);
        for text in lines {
            if queue.try_send(Line { text, call: None }).is_err() { return false; }
        }
        state.upstream = Some(Upstream { number, since: Instant::now(), queue, control });
        Self::probe(&mut state);
        Self::send_held(&mut state);
        drop(state);
        let relay = self.clone();
        std::thread::spawn(move || relay.write_lines(waiting, stream));
        let relay = self.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(reading).lines().map_while(Result::ok) { relay.server_line(&line); }
            relay.lost(number);
        });
        true
    }

    fn connected(&self) -> bool { self.lock().upstream.is_some() }
}

pub fn main(config: Config) -> ! {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let incarnation = format!("{}-{now}", std::process::id());
    let relay = Arc::new(Relay { state: Mutex::default(), stdout: Mutex::new(std::io::stdout()), config, incarnation, inspections: AtomicUsize::new(0) });
    let keeper = relay.clone();
    // Reconnect for as long as the harness runs (`retry_after`), at once
    // when the socket path is replaced, and watch the calls' reply timeout.
    std::thread::spawn(move || {
        let (mut failures, mut attempted, mut path) = (0, None::<Instant>, path_identity(&keeper.config.socket));
        loop {
            if !keeper.connected() {
                let now = path_identity(&keeper.config.socket);
                let wait = retry_after(failures, keeper.lock().refusals);
                if attempted.is_none_or(|at| at.elapsed() >= wait) || now != path {
                    (attempted, path) = (Some(Instant::now()), now);
                    failures = if keeper.connect() { 0 } else { failures + 1 };
                }
            }
            let connected = keeper.connected();
            // Held calls expire with no server too.
            keeper.watch();
            std::thread::sleep(if connected { TICK } else { TICK.min(retry_after(failures, keeper.lock().refusals)) });
        }
    });
    // The first connection, before any line: a harness starts with Romacs up.
    for _ in 0..40 {
        if relay.connected() { break; }
        std::thread::sleep(Duration::from_millis(50));
    }
    read_harness(&relay);
    std::process::exit(0)
}

/// The harness's lines, each as it wrote it, its LF aside: a CR stays, as
/// the server frames it (`handshake::framed`). Ends at EOF or a line that
/// is not UTF-8.
fn read_harness(relay: &Arc<Relay>) {
    let mut stdin = std::io::stdin().lock();
    let mut line = Vec::new();
    while stdin.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        if line.last() == Some(&b'\n') { line.pop(); }
        let Ok(text) = std::str::from_utf8(&line) else { return };
        relay.from_harness(text);
        line.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_framed_cancellation_with_no_id_is_one() {
        // Sol's Round 4: anything else is the server's to refuse.
        let line = |text: &str| (text.to_owned(), serde_json::from_str::<Json>(text).unwrap());
        let (ok, message) = line(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3}}"#);
        assert!(cancellation(&ok, &message));
        assert!(!cancellation(&format!("{ok}\r"), &message));
        for text in [r#"{"jsonrpc":"1.0","method":"notifications/cancelled","params":{"requestId":3}}"#,
                     r#"{"jsonrpc":"2.0","id":null,"method":"notifications/cancelled","params":{"requestId":3}}"#,
                     r#"{"jsonrpc":"2.0","id":4,"method":"notifications/cancelled","params":{"requestId":3}}"#,
                     r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":[3]}"#] {
            let (text, message) = line(text);
            assert!(!cancellation(&text, &message), "{text}");
        }
    }

    #[test]
    fn after_a_call_let_go_none_goes_under_an_id_its_reply_may_take() {
        // Sol's Round 5: a line too long to rewire is refused, unless the
        // server refuses it whatever its id.
        let request = |pad: usize| json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"pad": "x".repeat(pad)}});
        let base = request(0).to_string().len();
        let fits = request(handshake::FRAME_LIMIT - base);
        let one = Id::token("1");
        let mut call = Call::new(one.clone(), "tools/call".to_owned(), &fits.to_string(), Some(&fits));
        assert!(wire_for(false, &mut call, Some(&fits), true) && call.wire == one);
        assert!(!wire_for(true, &mut call, Some(&fits), true) && call.wire == one);
        let short = request(1);
        let mut call = Call::new(one.clone(), "tools/call".to_owned(), &short.to_string(), Some(&short));
        call.admission = 7;
        assert!(wire_for(true, &mut call, Some(&short), true) && call.wire == Id::name("romacs-relay-u-7"));
        let crlf = format!("{short}\r");
        let mut call = Call::new(one.clone(), "tools/call".to_owned(), &crlf, Some(&short));
        assert!(wire_for(true, &mut call, Some(&short), false) && call.wire == one);
        let escaped = json!({"jsonrpc": "2.0", "id": "a\"b", "method": "ping"});
        let mut call = Call::new(Id::name("a\"b"), "ping".to_owned(), &escaped.to_string(), Some(&escaped));
        assert!(!wire_for(true, &mut call, Some(&escaped), false));
    }

    #[test]
    fn a_refusing_server_is_asked_less_often_than_an_absent_one() {
        let ms = |n: u64| Duration::from_millis(n);
        assert_eq!([0, 1, 2, 5, 6].map(|failures| retry_after(failures, 0)), [ms(100), ms(100), ms(200), ms(1600), ms(2000)]);
        assert_eq!([1, 2, 3, 7, 40].map(|refusals| retry_after(9, refusals)), [ms(500), ms(1000), ms(2000), REFUSED_MAX, REFUSED_MAX]);
    }

    #[test]
    fn a_lost_tool_call_is_a_tool_error_and_other_calls_are_rpc_errors() {
        let seven = Id::token("7");
        let tool: Json = serde_json::from_str(&refusal(&seven, "tools/call", &unknown(&seven, "gone"))).unwrap();
        assert_eq!(tool["result"]["isError"], true);
        assert!(tool["result"]["content"][0]["text"].as_str().unwrap().contains("romacs_call_outcome"));
        let list: Json = serde_json::from_str(&refusal(&Id::name("a"), "tools/list", NOT_EXECUTED)).unwrap();
        assert_eq!(list["error"]["code"], -32000);
        assert_eq!(list["id"], "a");
    }

    #[test]
    fn the_relay_s_answers_carry_the_harness_s_token() {
        // Sol's Round 7: an id past 64 bits, never rounded.
        let big = Id::token("18446744073709551617");
        assert!(invalid(&big, DUPLICATE).contains(r#""id":18446744073709551617,"#));
        let call = Call { wire: Id::name("romacs-relay-u-3"), ..Call::new(big, "tools/list".to_owned(), "", None) };
        let reply = reply_for(&call, r#"{"jsonrpc":"2.0","id":"romacs-relay-u-3","result":{"tools":[]}}"#);
        assert!(reply.contains(r#""id":18446744073709551617,"#) && reply.contains(INSPECT_TOOL), "{reply}");
        let withdrawal = request(&internal_id("cancel", 3), "romacs/cancel", Some(r#"{"id":18446744073709551617}"#));
        assert_eq!(Id::at(&withdrawal, &["params", "id"]), Some(Id::token("18446744073709551617")));
    }

    #[test]
    fn a_reply_past_a_float_s_range_comes_back_as_written() {
        // Sol's Round 8: 10^309 in a rewired call's result, and in its id.
        let huge = format!("1{}", "0".repeat(309));
        let id = Id::token(&huge);
        for method in ["tools/call", "tools/list"] {
            let call = Call { wire: Id::name("romacs-relay-u-3"), ..Call::new(id.clone(), method.to_owned(), "", None) };
            let line = format!(r#"{{"jsonrpc":"2.0","id":"romacs-relay-u-3","result":{{"n":{huge},"tools":[{{"n":{huge}}}]}}}}"#);
            let reply = reply_for(&call, &line);
            assert_eq!(Id::of(&reply), Some(id.clone()), "{reply}");
            assert_eq!(reply.matches(&huge).count(), 3, "{reply}");
            assert_eq!(reply.contains(INSPECT_TOOL), method == "tools/list");
        }
    }

    #[test]
    fn a_cancellation_naming_an_id_past_a_float_s_range_is_one() {
        let huge = format!("1{}", "0".repeat(309));
        let line = format!(r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{huge},"reason":"x"}}}}"#);
        assert!(raw::read(&line).is_some_and(|message| cancellation(&line, &message)));
        let rewired = raw::put(&line, &["params", "requestId"], Id::name("romacs-relay-u-3").as_str()).unwrap();
        assert!(rewired.contains(r#""params":{"reason":"x","requestId":"romacs-relay-u-3"}"#), "{rewired}");
    }

    #[test]
    fn a_cancellation_rewritten_stays_within_the_frame_limit() {
        // Sol's Round 9: a compact line at the limit, its reason the pad.
        let (wire, line) = (Id::name("romacs-relay-u-2"), |reason: &str| {
            format!(r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"reason":"{reason}","requestId":1}}}}"#)
        });
        let full = line(&"x".repeat(handshake::FRAME_LIMIT - line("").len()));
        assert_eq!(full.len(), handshake::FRAME_LIMIT);
        let sent = cancellation_for(&full, &wire);
        assert_eq!(sent, r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"romacs-relay-u-2"}}"#);
        assert_eq!(cancellation_for(&line("r"), &wire), line("r").replace("1}", r#""romacs-relay-u-2"}"#));
    }
}

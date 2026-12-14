//! A tool call the server took and then went away with is asked of the
//! next server: `romacs_call_outcome` under its wire id, which the
//! session's call log keys by this relay's incarnation
//! (lisp/agents/romacs-agent-tools.el). The log has a call `running` before
//! it runs, so `not executed` means it never started: the call is held and
//! sent again as written, its fence (`instance`) and all. `done` and
//! `unknown` are the call's answer, said so; anything else, or no answer
//! within `LOOKUP_LIMIT`, `HOLD` with no restart under way, or the reply
//! timeout, is the plain `outcome unknown`. A call is never sent again on a
//! guess.
use super::calls::{Call, Place};
use super::id::Id;
use super::{HOLD, Relay, State, internal_id, raw, refusal, response};
use serde_json::{Value as Json, json};
use std::time::{Duration, Instant};

/// How long the next server has to answer the question.
const LOOKUP_LIMIT: Duration = Duration::from_secs(10);
/// The tool the question calls.
const TOOL: &str = "romacs_call_outcome";
/// Why a call lost with its server has no outcome.
pub(super) const STOPPED: &str = "Romacs stopped while this call ran";

pub(super) fn unknown(id: &Id, why: &str) -> String {
    format!("outcome unknown: {why} (request id {id}). Call romacs_identity, then romacs_call_outcome with this id, \
             and read the state again before repeating it.")
}

/// What a server's answer to a question about a lost call does.
pub(super) enum Looked {
    /// The call was not executed and is held, to be sent again.
    Held,
    /// The harness's answer for the call, its outcome or unknown.
    Answer(String),
}

/// What the next server says of a lost call.
#[derive(Debug, PartialEq)]
enum Outcome {
    NotExecuted,
    Unknown(String),
    Done { failed: bool, result: String },
}

/// The relay's id for the question about the call admitted ADMISSION.
fn question_id(admission: u64) -> Id { internal_id("outcome", admission) }

/// The question about CALL, under ID: its own line with its id, tool and
/// arguments replaced, so the protocol metadata a stateless client sends
/// in each request goes along. None when it cannot be asked.
fn question(call: &Call, id: &Id) -> Option<String> {
    if call.method != "tools/call" { return None; }
    let arguments = format!(r#"{{"id":{}}}"#, call.wire);
    let text = raw::put(&call.text, &["id"], id.as_str())?;
    let text = match raw::field(&text, "params") {
        Some(_) => raw::put(&raw::put(&text, &["params", "name"], &json!(TOOL).to_string())?, &["params", "arguments"],
                            &arguments)?,
        None => raw::put(&text, &["params"], &format!(r#"{{"name":"{TOOL}","arguments":{arguments}}}"#))?,
    };
    (text.len() <= super::handshake::FRAME_LIMIT).then_some(text)
}

/// The server's MESSAGE answering the question: None when it says nothing
/// the relay can act on.
fn read(message: &Json) -> Option<Outcome> {
    let result = message.get("result")?;
    if result.get("isError") != Some(&Json::Bool(false)) { return None; }
    let text = result.pointer("/content/0/text")?.as_str()?;
    let said: Json = serde_json::from_str(text).ok()?;
    let reason = |key: &str| said.get(key).map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned));
    match said.get("outcome")?.as_str()? {
        "not executed" => Some(Outcome::NotExecuted),
        "unknown" => Some(Outcome::Unknown(reason("reason").unwrap_or_default())),
        "done" => Some(Outcome::Done { failed: said.get("failed") == Some(&Json::Bool(true)),
                                       result: reason("result").unwrap_or_default() }),
        _ => None,
    }
}

/// The harness's answer, and whether it is an error, to the lost call
/// WIRE whose OUTCOME the next server gave; None for `not executed`.
fn answer(wire: &Id, outcome: &Outcome) -> Option<(String, bool)> {
    let restarted = "Romacs restarted: call romacs_identity for its instance";
    Some(match outcome {
        Outcome::NotExecuted => return None,
        Outcome::Unknown(reason) => {
            let reason = if reason.is_empty() { String::new() } else { format!(": {reason}") };
            (format!("outcome unknown: {STOPPED} (request id {wire}), and the restarted Romacs does not know \
                      whether it ran{reason}. {restarted}, and read the state again before repeating it."), true)
        }
        Outcome::Done { failed, result } => {
            // As the log keeps it, in characters, whatever their width.
            let result: String = result.chars().take(1024).collect();
            let how = if *failed { "ran and failed" } else { "ran" };
            (format!("outcome looked up: the call {how} before Romacs stopped (request id {wire}); its reply was \
                      lost, so do not repeat it. {restarted}. Its recorded result, cut to 1024 characters: {result}"),
             *failed)
        }
    })
}

/// The harness's answer to the lost call ID: TEXT, FAILED, in the envelope
/// the server answered the question in, MODERN or not.
fn recovered(id: &Id, text: &str, failed: bool, modern: bool) -> String {
    let mut result = json!({"content": [{"type": "text", "text": text}], "isError": failed});
    if modern { result["resultType"] = json!("complete"); }
    response(id, "result", &result)
}

/// When the lost CALL's question was sent on this connection.
fn asked(call: &Call) -> Option<Instant> { if let Place::Lost { asked, .. } = call.place { asked } else { None } }

impl Relay {
    /// CALL, written to a server that went away, waits to be asked of the
    /// next: placed so, under a new token, when it can be asked at all.
    pub(super) fn ask_later(state: &mut State, call: &mut Call, now: Instant) -> bool {
        let since = match call.place {
            Place::Lost { since, .. } => since,
            Place::Written if question(call, &question_id(call.admission)).is_some() => now,
            _ => return false,
        };
        state.tokens += 1;
        (call.token, call.place) = (state.tokens, Place::Lost { since, asked: None });
        true
    }

    /// Ask the server now listening about the lost call WIRE, unless it
    /// was asked already; false when its queue is full. Under the call's
    /// token: the writer skips a question whose call was cancelled.
    pub(super) fn ask(state: &mut State, wire: &Id) -> bool {
        let Some(call) = state.calls.get(wire) else { return true };
        let (Place::Lost { since, asked: None }, Some(text)) = (call.place, question(call, &question_id(call.admission)))
        else { return true };
        let token = call.token;
        if !Self::send(state, text, Some((wire.clone(), token))) { return false; }
        if let Some(call) = state.calls.get_mut(wire) { call.place = Place::Lost { since, asked: Some(Instant::now()) }; }
        true
    }

    /// The server's MESSAGE answering the relay's request ID, if ID is a
    /// question: Some, with the harness's answer if the call has one now.
    /// A call not executed, said within `LOOKUP_LIMIT` and the call's
    /// reply timeout, is held, and sent.
    pub(super) fn looked_up(&self, state: &mut State, id: &Id, message: Option<&Json>) -> Option<Looked> {
        let wire = state.calls.select(|call| asked(call).is_some() && question_id(call.admission) == *id).pop()?;
        let in_time = state.calls.get(&wire).is_some_and(|call| {
            asked(call).is_some_and(|at| at.elapsed() < LOOKUP_LIMIT) && call.sent.elapsed() < self.config.reply_timeout
        });
        let outcome = message.and_then(read);
        if outcome == Some(Outcome::NotExecuted) && in_time {
            if let Some(call) = state.calls.get_mut(&wire) { call.place = Place::Held; }
            Self::send_held(state);
            return Some(Looked::Held);
        }
        let call = state.calls.remove(&wire)?;
        let (text, failed) = outcome.as_ref().and_then(|outcome| answer(&wire, outcome))
            .unwrap_or_else(|| (unknown(&wire, STOPPED), true));
        let modern = message.and_then(|m| m.pointer("/result/resultType")) == Some(&json!("complete"));
        Some(Looked::Answer(recovered(&call.id, &text, failed, modern)))
    }

    /// Answer, to ANSWERS, the lost calls left without an outcome: asked
    /// and unanswered past `LOOKUP_LIMIT`, or never asked past `HOLD` with
    /// no restart under way (RESTARTING), or past the reply timeout.
    pub(super) fn settle_lost(&self, state: &mut State, now: Instant, restarting: bool, answers: &mut Vec<String>) {
        let restart_seen = state.restart_seen;
        let late = state.calls.select(|call| {
            let Place::Lost { since, asked } = call.place else { return false };
            let waited = now.duration_since(restart_seen.map_or(since, |seen| seen.max(since)));
            asked.map_or(!restarting && waited >= HOLD, |at| now.duration_since(at) >= LOOKUP_LIMIT)
                || now.duration_since(call.sent) >= self.config.reply_timeout
        });
        for wire in late {
            let Some(call) = state.calls.remove(&wire) else { continue };
            answers.push(refusal(&call.id, &call.method, &unknown(&call.wire, STOPPED)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(outcome: &str) -> Json {
        json!({"jsonrpc": "2.0", "id": "romacs-relay-outcome-3",
               "result": {"content": [{"type": "text", "text": outcome}], "isError": false}})
    }

    fn call(line: &str, wire: &str) -> Call {
        let message: Json = serde_json::from_str(line).unwrap();
        Call { wire: Id::name(wire), ..Call::new(Id::token("7"), message["method"].as_str().unwrap().to_owned(), line,
                                                 Some(&message)) }
    }

    #[test]
    fn the_question_is_the_call_s_own_line_asking_after_its_wire_id() {
        let line = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"romacs_eval","arguments":{"code":"(x)"},"_meta":{"m":1}}}"#;
        let asked: Json = serde_json::from_str(&question(&call(line, "romacs-relay-u-2"), &question_id(3)).unwrap()).unwrap();
        assert_eq!(asked, json!({"jsonrpc": "2.0", "id": "romacs-relay-outcome-3", "method": "tools/call",
                                 "params": {"name": TOOL, "arguments": {"id": "romacs-relay-u-2"}, "_meta": {"m": 1}}}));
        let bare = question(&call(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call"}"#, "w"), &question_id(3)).unwrap();
        assert!(bare.contains(r#""params":{"name":"romacs_call_outcome","arguments":{"id":"w"}}"#), "{bare}");
        assert!(question(&call(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#, "w"), &question_id(3)).is_none());
    }

    #[test]
    fn only_a_plain_not_executed_is_sent_again() {
        assert_eq!(read(&said(r#"{"outcome":"not executed"}"#)), Some(Outcome::NotExecuted));
        assert_eq!(read(&said(r#"{"outcome":"unknown","reason":"r"}"#)), Some(Outcome::Unknown("r".to_owned())));
        assert_eq!(read(&said(r#"{"outcome":"done","failed":true,"result":"x"}"#)),
                   Some(Outcome::Done { failed: true, result: "x".to_owned() }));
        let mut error = said(r#"{"outcome":"not executed"}"#);
        error["result"]["isError"] = json!(true);
        for wrong in [error, said("not executed"), said(r#"{"outcome":"maybe"}"#),
                      json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": "not executed"}})] {
            assert_eq!(read(&wrong), None, "{wrong}");
        }
    }

    #[test]
    fn an_outcome_looked_up_says_what_became_of_the_call() {
        let wire = Id::token("7");
        assert_eq!(answer(&wire, &Outcome::NotExecuted), None);
        let (text, failed) = answer(&wire, &Outcome::Unknown("it was running".to_owned())).unwrap();
        assert!(failed && text.starts_with("outcome unknown:") && text.contains("request id 7") && text.contains("it was running"));
        let (text, failed) = answer(&wire, &Outcome::Done { failed: false, result: "42".to_owned() }).unwrap();
        assert!(!failed && text.contains("do not repeat it") && text.ends_with("42"), "{text}");
        assert!(answer(&wire, &Outcome::Done { failed: true, result: "e".to_owned() }).unwrap().1);
    }

    #[test]
    fn a_recorded_result_is_cut_to_1024_characters_however_narrow() {
        // Combining marks have no width: a cut by width keeps them all.
        let marks = "\u{301}".repeat(2000);
        let (text, _) = answer(&Id::token("7"), &Outcome::Done { failed: false, result: marks }).unwrap();
        assert_eq!(text.matches('\u{301}').count(), 1024);
    }

    #[test]
    fn a_question_is_answered_in_the_envelope_of_the_server_s_answer() {
        let reply = |modern| serde_json::from_str::<Json>(&recovered(&Id::token("7"), "t", false, modern)).unwrap();
        assert_eq!(reply(true)["result"]["resultType"], "complete");
        assert!(reply(false)["result"].get("resultType").is_none());
    }

    /// A relay with no server whose calls get REPLY_TIMEOUT seconds.
    fn relay(reply_timeout: u64) -> Relay {
        let config = super::super::Config { socket: "/nonexistent".into(), named: false, session: "s".to_owned(),
                                            reply_timeout: Duration::from_secs(reply_timeout), restart_pending: None };
        Relay { state: std::sync::Mutex::new(State::default()), stdout: std::sync::Mutex::new(std::io::stdout()), config,
                incarnation: "i".to_owned(), inspections: std::sync::atomic::AtomicUsize::new(0) }
    }

    #[test]
    fn a_not_executed_said_past_the_limit_is_no_longer_acted_on() {
        // Asked that many seconds ago, made that many ago, of a 30 s timeout.
        for (asked, made, replayed) in [(1, 1, true), (11, 11, false), (1, 40, false)] {
            let mut state = State::default();
            let mut lost = call(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"t"}}"#, "w");
            let ago = |seconds| Instant::now().checked_sub(Duration::from_secs(seconds)).unwrap();
            (lost.admission, lost.sent, lost.place) = (1, ago(made), Place::Lost { since: ago(asked), asked: Some(ago(asked)) });
            let wire = lost.wire.clone();
            state.calls.insert(lost);
            let not_executed = said(r#"{"outcome":"not executed"}"#);
            let looked = relay(30).looked_up(&mut state, &question_id(1), Some(&not_executed)).unwrap();
            assert_eq!(matches!(looked, Looked::Held), replayed);
            assert_eq!(state.calls.get(&wire).is_some_and(Call::held), replayed);
            if let Looked::Answer(answer) = looked { assert!(answer.contains("outcome unknown: Romacs stopped"), "{answer}"); }
        }
    }

    /// A relay with no server, a call lost under harness id 7, and the
    /// question about it queued to a writer: the editor's end of it.
    fn queued_question(cancel: bool) -> (Relay, Id, String) {
        use std::io::Read;
        use std::os::unix::net::UnixStream;
        let relay = relay(30);
        let (sent, mut editor) = UnixStream::pair().unwrap();
        let mut lost = call(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"t"}}"#, "w");
        let wire = lost.wire.clone();
        let lines = {
            let mut state = relay.lock();
            let (queue, lines) = std::sync::mpsc::sync_channel(4);
            let control = sent.try_clone().unwrap();
            state.upstream = Some(super::super::Upstream { number: 1, since: Instant::now(), queue, control });
            (lost.admission, lost.place) = (1, Place::Written);
            assert!(Relay::ask_later(&mut state, &mut lost, Instant::now()));
            state.calls.insert(lost);
            assert!(Relay::ask(&mut state, &wire));
            if cancel {
                Relay::cancelled(&mut state, r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#);
            }
            // Its sender gone, the writer ends once the queue is drained.
            state.upstream = None;
            lines
        };
        relay.write_lines(lines, sent);
        let mut text = String::new();
        editor.read_to_string(&mut text).unwrap();
        (relay, wire, text)
    }

    #[test]
    fn a_question_about_a_call_cancelled_is_never_sent() {
        let (relay, wire, text) = queued_question(false);
        assert!(text.contains(TOOL), "{text}");
        assert!(relay.lock().calls.get(&wire).is_some_and(Call::lost));
        let (relay, wire, text) = queued_question(true);
        assert_eq!(text, "");
        assert!(relay.lock().calls.get(&wire).is_none());
    }
}

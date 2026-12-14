//! The remote processes a connection has spawned, each bridged to local
//! pipes. A server sends a process's output and exit on the same stream as
//! its `ProcSpawned` reply, and may send them first: the native server and
//! the Python fallback both start a process's pumps before they answer.
//! Events for a process not yet claimed wait in its entry, and `claim`
//! hands them to its pipes in order, so none is lost and the exit always
//! closes them.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use romacs_remote_proto::msg::Event;

/// A process by its connection's key and its id there.
pub(super) type ProcKey = (String, u64);

/// Every bridged process of a manager, and the events of those not yet
/// claimed.
pub(super) type ProcTable = Arc<Mutex<HashMap<ProcKey, Entry>>>;

/// What a remote process's pipes have become, and its exit once it came.
pub(super) type ExitStatus = (Option<i32>, Option<i32>);

pub(super) enum Entry {
    /// Its events so far, oldest first, before its spawn reply was taken.
    Early(Vec<Event>),
    Bridged(Sink),
}

pub(super) struct Sink {
    stdout_tx: Option<File>,
    stderr_tx: Option<File>,
    exit_status: Option<ExitStatus>,
    /// Events a replay has yet to write, oldest first: `Some` while the
    /// replay holds the pipes.
    replay: Option<VecDeque<Event>>,
}

fn lock(table: &ProcTable) -> std::sync::MutexGuard<'_, HashMap<ProcKey, Entry>> {
    table.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Deliver EV, a `ProcOutput` or `ProcExit` of KEY: to its pipes once it
/// is claimed, else into its entry until it is.
pub(super) fn deliver(table: &ProcTable, key: ProcKey, ev: Event) {
    let mut guard = lock(table);
    match guard.get_mut(&key) {
        None => {
            guard.insert(key, Entry::Early(vec![ev]));
        }
        Some(Entry::Early(events)) => events.push(ev),
        Some(Entry::Bridged(sink)) => match &mut sink.replay {
            Some(queue) => queue.push_back(ev),
            None => apply(&mut sink.stdout_tx, &mut sink.stderr_tx, &mut sink.exit_status, ev),
        },
    }
}

/// Write an output event to its pipe; on the exit, close both pipes and
/// keep the status.
fn apply(stdout: &mut Option<File>, stderr: &mut Option<File>, exit: &mut Option<ExitStatus>, ev: Event) {
    match ev {
        Event::ProcOutput { stderr: is_stderr, data, .. } => {
            let target = if is_stderr { stderr.as_mut().or(stdout.as_mut()) } else { stdout.as_mut() };
            if let Some(file) = target {
                let _ = file.write_all(&data);
            }
        }
        Event::ProcExit { exit_code, signal, .. } => {
            *stdout = None;
            *stderr = None;
            *exit = Some((exit_code, signal));
        }
        _ => {}
    }
}

/// Bridge KEY to the pipes STDOUT and STDERR, now that its spawn reply has
/// come. Events that came first are written by a thread of their own,
/// since they may be more than a pipe holds before the caller reads it;
/// those that come meanwhile queue behind them.
pub(super) fn claim(table: &ProcTable, key: ProcKey, stdout: File, stderr: Option<File>) {
    let mut guard = lock(table);
    let early = match guard.remove(&key) {
        Some(Entry::Early(events)) => events,
        _ => Vec::new(),
    };
    if early.is_empty() {
        let sink = Sink { stdout_tx: Some(stdout), stderr_tx: stderr, exit_status: None, replay: None };
        guard.insert(key, Entry::Bridged(sink));
        return;
    }
    let sink = Sink { stdout_tx: None, stderr_tx: None, exit_status: None, replay: Some(early.into()) };
    guard.insert(key.clone(), Entry::Bridged(sink));
    drop(guard);
    let table = Arc::clone(table);
    let name = format!("romacs-rpreplay-{}", key.1);
    let _ = thread::Builder::new().name(name).spawn(move || replay(&table, &key, Some(stdout), stderr));
}

/// Write KEY's queued events to STDOUT and STDERR until none is left, then
/// hand the pipes back to its sink, or close them at its exit.
fn replay(table: &ProcTable, key: &ProcKey, mut stdout: Option<File>, mut stderr: Option<File>) {
    loop {
        let ev = {
            let mut guard = lock(table);
            let Some(Entry::Bridged(sink)) = guard.get_mut(key) else { return };
            let next = sink.replay.as_mut().and_then(VecDeque::pop_front);
            match next {
                Some(Event::ProcExit { exit_code, signal, .. }) => {
                    sink.replay = None;
                    sink.exit_status = Some((exit_code, signal));
                    return;
                }
                Some(ev) => ev,
                None => {
                    sink.replay = None;
                    sink.stdout_tx = stdout.take();
                    sink.stderr_tx = stderr.take();
                    return;
                }
            }
        };
        apply(&mut stdout, &mut stderr, &mut None, ev);
    }
}

/// KEY's exit status once it has exited, forgetting the process then.
pub(super) fn take_exit(table: &ProcTable, key: &ProcKey) -> Option<ExitStatus> {
    let mut guard = lock(table);
    let done = match guard.get(key) {
        Some(Entry::Bridged(sink)) => sink.exit_status,
        _ => None,
    };
    if done.is_some() {
        guard.remove(key);
    }
    done
}

/// Forget KEY: its spawn reply came but it could not be bridged.
pub(super) fn forget(table: &ProcTable, key: &ProcKey) {
    lock(table).remove(key);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::time::{Duration, Instant};

    fn output(data: &[u8]) -> Event {
        Event::ProcOutput { proc_id: 1, stderr: false, data: data.to_vec() }
    }

    fn exit(code: i32) -> Event {
        Event::ProcExit { proc_id: 1, exit_code: Some(code), signal: None }
    }

    fn key() -> ProcKey {
        ("mock".to_owned(), 1)
    }

    /// A pipe's read end and its write end as a File.
    fn pipe() -> (std::io::PipeReader, File) {
        let (read, write) = std::io::pipe().unwrap();
        (read, File::from(std::os::fd::OwnedFd::from(write)))
    }

    fn exit_of(table: &ProcTable) -> Option<ExitStatus> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = take_exit(table, &key()) {
                return Some(status);
            }
            if Instant::now() > deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn output_and_exit_before_the_claim_reach_its_pipe_and_close_it() {
        let table = ProcTable::default();
        deliver(&table, key(), output(b"40 120\n"));
        deliver(&table, key(), output(b"PTY_OK\n"));
        deliver(&table, key(), exit(0));
        let (mut read, write) = pipe();
        claim(&table, key(), write, None);
        let mut text = String::new();
        read.read_to_string(&mut text).unwrap();
        assert_eq!(text, "40 120\nPTY_OK\n", "every early output, in order, then end of file");
        assert_eq!(exit_of(&table), Some((Some(0), None)));
    }

    #[test]
    fn early_output_beyond_a_pipe_neither_blocks_the_claim_nor_passes_later_output() {
        let table = ProcTable::default();
        let chunk = vec![b'x'; 16 * 1024];
        for _ in 0..64 {
            deliver(&table, key(), output(&chunk));
        }
        let (mut read, write) = pipe();
        claim(&table, key(), write, None);
        deliver(&table, key(), output(b"tail"));
        deliver(&table, key(), exit(3));
        let mut bytes = Vec::new();
        read.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes.len(), 64 * chunk.len() + 4);
        assert!(bytes.ends_with(b"xtail"), "output after the claim follows the early output");
        assert_eq!(exit_of(&table), Some((Some(3), None)));
    }

    #[test]
    fn output_after_the_claim_goes_straight_to_its_pipe() {
        let table = ProcTable::default();
        let (mut read, write) = pipe();
        claim(&table, key(), write, None);
        deliver(&table, key(), output(b"live"));
        assert_eq!(take_exit(&table, &key()), None, "no exit yet");
        deliver(&table, key(), exit(0));
        let mut text = String::new();
        read.read_to_string(&mut text).unwrap();
        assert_eq!(text, "live");
        assert_eq!(take_exit(&table, &key()), Some((Some(0), None)));
    }
}

//! Local Maildir rescan pass and background spam auto-training triggered
//! on startup, `configure`, `sync`, and periodically on the writer thread.

use super::{SharedState, WriteCmd};
use crate::db::fast_index::FastIndex;
use crate::db::index::index_maildir;
use crate::db::schema::open_reader;
use crate::model::{IndexingProgress, MailConfig, MailError};
use crate::proto::format_event_line;
use rusqlite::Connection;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Read current `(messages, threads)` row counts from `conn`.
pub(super) fn read_counts(conn: &Connection) -> (i64, i64) {
    let msgs = conn
        .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
        .unwrap_or(0);
    let threads = conn
        .query_row("SELECT COUNT(*) FROM threads", [], |r| r.get(0))
        .unwrap_or(0);
    (msgs, threads)
}

/// How often the writer thread checks local Maildir mtimes for externally delivered mail.
pub(super) const LOCAL_RESCAN_INTERVAL: Duration = Duration::from_secs(30);

/// Run one incremental (or initial) Maildir index pass on the writer thread.
///
/// When `quiet` is true (background periodic check) and no files changed,
/// suppresses progress/status broadcasts so idle polls stay silent.
pub(super) fn run_index_pass(
    conn: &mut Connection,
    cfg: &MailConfig,
    shared: &SharedState,
    quiet: bool,
) {
    let emitted_progress = AtomicBool::new(false);
    let res = index_maildir(conn, cfg, |done, total| {
        if quiet && total == 0 {
            return;
        }
        emitted_progress.store(true, Ordering::Relaxed);
        if let Ok(mut g) = shared.indexing.lock() {
            *g = Some(IndexingProgress { done, total });
        }
        shared.emit_status(false);
    });
    if let Ok(mut g) = shared.indexing.lock() {
        *g = None;
    }
    let unchanged = res
        .as_ref()
        .is_ok_and(|s| s.files_scanned == 0 && s.files_removed == 0 && s.changed_threads.is_empty());
    if unchanged && quiet && !emitted_progress.load(Ordering::Relaxed) {
        return;
    }
    let (msgs, threads) = read_counts(conn);
    shared.msg_count.store(msgs, Ordering::Relaxed);
    shared.thread_count.store(threads, Ordering::Relaxed);
    // A pass that found nothing new (every `configure` runs one) leaves
    // the index as it is: reading it is seconds on a cold disk.
    if !unchanged
        && let Ok(reloaded) = FastIndex::load(conn)
        && let Ok(mut fi) = shared.fast_index.write()
    {
        *fi = reloaded;
    }
    shared.emit_status(true);
    if let Ok(stats) = res {
        publish_index_outcome(conn, &stats, msgs, shared);
    }
}

fn publish_index_outcome(
    conn: &Connection,
    stats: &crate::db::index::IndexStats,
    msgs: i64,
    shared: &SharedState,
) {
    if stats.messages_added > 0 {
        shared.find.refresh_book(&shared.paths.index_path);
    }
    if !stats.changed_threads.is_empty() {
        shared.emit_changed(&stats.changed_threads, true);
    } else if stats.messages_added > 0 {
        shared.broadcast(&format_event_line("changed", &json!({ "threads": [] })));
    }
    if msgs > 0
        && crate::spam::needs_auto_train(conn).is_ok_and(|need| need)
        && !shared.spam_training.swap(true, Ordering::SeqCst)
    {
        spawn_background_train(shared);
    }
}

fn spawn_background_train(shared: &SharedState) {
    let index_path = shared.paths.index_path.clone();
    let writer_tx = shared.writer_tx.clone();
    std::thread::spawn(move || {
        let model = open_reader(&index_path).and_then(|r| crate::spam::build_training_model(&r));
        let _ = writer_tx.send(WriteCmd::ApplySpamModel(model));
    });
}

/// On the writer: store a background training's MODEL and end the training,
/// so a failed one is tried again on a later index pass; tell clients why
/// it failed.
pub(super) fn apply_spam_model(
    conn: &mut Connection,
    model: Result<crate::spam::TrainedModel, MailError>,
    shared: &SharedState,
) {
    let applied = model.and_then(|m| crate::spam::apply_trained_model(conn, &m));
    shared.spam_training.store(false, Ordering::SeqCst);
    if let Err(e) = applied {
        shared.broadcast(&format_event_line("error", &json!({ "op": "spam-train", "message": e.to_string() })));
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ServerPaths, start_server_with_rescan};
    use crate::client::MailClient;
    use crate::maildir::stage_delivery;
    use crate::sync::SyncHost;
    use crate::sync::flags::Flags;
    use crate::sync::plan::Pair;
    use crate::sync::store::SyncCommit;
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    #[test]
    fn partial_sync_commit_updates_socket_counts_and_emits_changed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mail_root = tmp.path().join("Mail");
        let paths = ServerPaths {
            index_path: tmp.path().join("index.sqlite"),
            socket_path: tmp.path().join("mail.sock"),
            tmp_dir: tmp.path().join("tmp"),
        };
        let handle = start_server_with_rescan(paths.clone(), Duration::from_secs(600))
            .expect("start")
            .expect("handle");
        let mut client = MailClient::connect(&paths.socket_path).expect("client");
        client
            .call(
                "configure",
                &json!({ "root": mail_root.to_string_lossy(), "ignore": [], "readonly": false, "accounts": [] }),
            )
            .expect("configure");
        // Separate listener socket to observe `changed` broadcast directly.
        let stream = UnixStream::connect(&paths.socket_path).expect("stream");
        stream.set_read_timeout(Some(Duration::from_secs(2))).expect("timeout");
        let mut reader = BufReader::new(stream);
        let mut hello = String::new();
        reader.read_line(&mut hello).expect("hello");

        let archive = mail_root.join("Acct/Archive");
        let s1 = stage_delivery(
            &archive,
            "5001.1",
            "S",
            b"Message-ID: <sock-p1@example.org>\r\nFrom: A <a@example.org>\r\nSubject: S1\r\n\r\nOne.\r\n",
        )
        .expect("s1");
        let s2 = stage_delivery(
            &archive,
            "5002.2",
            "",
            b"Message-ID: <sock-p2@example.org>\r\nFrom: A <a@example.org>\r\nSubject: S2\r\n\r\nTwo.\r\n",
        )
        .expect("s2");
        let blocked_new = archive.join("new");
        std::fs::set_permissions(&blocked_new, std::fs::Permissions::from_mode(0o555)).expect("ro");
        let commit = SyncCommit {
            account: "Acct".into(),
            folder: "Archive".into(),
            local_folder: "Acct/Archive".into(),
            uidvalidity: 1,
            highest: 2,
            rows: vec![
                Pair { uid: 1, base: "5001.1".into(), flags: Flags::from_letters("S") },
                Pair { uid: 2, base: "5002.2".into(), flags: Flags::EMPTY },
            ],
            staged_files: vec![s1, s2],
            ..SyncCommit::default()
        };
        let err = handle.shared.commit(commit);
        std::fs::set_permissions(&blocked_new, std::fs::Permissions::from_mode(0o755)).expect("rw");
        assert!(err.is_err());

        let mut saw_changed = false;
        for _ in 0..8 {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v.get("method").and_then(Value::as_str) == Some("changed")
            {
                saw_changed = true;
                break;
            }
        }
        assert!(saw_changed, "expected `changed` event for committed prefix");
        let status = client.call("status", &json!({})).expect("status");
        assert_eq!(status["index"]["messages"], 1);
        assert_eq!(status["index"]["threads"], 1);
        drop(reader);
        drop(client);
        handle.stop();
    }

    #[test]
    fn a_failed_spam_training_ends_and_stays_due() {
        use super::super::SharedState;
        use crate::db::fast_index::FastIndex;
        use crate::model::{MailConfig, MailError};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = ServerPaths {
            index_path: tmp.path().join("index.sqlite"),
            socket_path: tmp.path().join("mail.sock"),
            tmp_dir: tmp.path().join("tmp"),
        };
        let mut conn = crate::db::schema::open_writer(&paths.index_path).expect("writer");
        let (writer_tx, _writer_rx) = crossbeam_channel::unbounded();
        let shutdown = Arc::new(AtomicBool::new(false));
        let shared =
            SharedState::new(paths, writer_tx, MailConfig::default(), (0, 0), FastIndex::default(), shutdown);
        shared.spam_training.store(true, Ordering::SeqCst);
        super::apply_spam_model(&mut conn, Err(MailError::Internal("busy".into())), &shared);
        assert!(!shared.spam_training.load(Ordering::SeqCst));
        assert!(crate::spam::needs_auto_train(&conn).expect("query"));
    }
}

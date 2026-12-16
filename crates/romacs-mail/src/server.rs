//! Unix-socket NDJSON daemon (`romacs-mail serve`), single-writer channel, and event broadcaster.

use crate::db::eval::Clock;
use crate::db::fast_index::FastIndex;
use crate::db::index::index_sent_file;
use crate::db::schema::{expand_tilde, load_config, open_reader, open_writer, save_config};
use crate::db::search::{clear_search_results, drop_search_result, execute_count, execute_search};
use crate::db::show::{show_message, show_thread};
use crate::db::tree::thread_tree;
use crate::db::tag::apply_tags_shown;
use crate::db::tags::{folders, tag_counts};
use crate::maildir::{resolve_sent_folder, write_sent_maildir_copy};
use crate::model::{
    AccountStatus, IndexStatus, IndexingProgress, MAX_LINE_BYTES, MailConfig, MailError,
    SearchReply, StatusPayload,
};
use crate::net::{AccountConfig, send_message};
use crate::proto::{
    ReadLineResult, RpcRequest, format_arrived_event, format_error_line, format_event_line,
    format_result_line,
    make_hello, read_bounded_line,
};
use crate::query::compiler::{CompiledSearch, compile_search};
use crate::sync::store::{CommitOutcome, SyncCommit, apply_commit_with_partial};
use crate::sync::{SyncHost, SyncManager, dry_run_accounts};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::io::{BufReader, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod find;
mod parts;
mod rescan;
use rescan::read_counts;

/// A request handler.
type Handler = fn(&Value, &SharedState) -> Result<Value, MailError>;

const STATUS_THROTTLE: Duration = Duration::from_millis(250);
const CHANGED_THROTTLE: Duration = Duration::from_secs(1);

/// Runtime paths for starting the daemon.
#[derive(Debug, Clone)]
pub struct ServerPaths {
    /// Path to `index.sqlite`.
    pub index_path: PathBuf,
    /// Path to `mail.sock`.
    pub socket_path: PathBuf,
    /// Directory for large bodies and extracted parts.
    pub tmp_dir: PathBuf,
}

/// Handle to a running server (used in tests for clean shutdown).
pub struct ServerHandle {
    shutdown: Arc<AtomicBool>,
    socket_path: PathBuf,
    accept_thread: Option<std::thread::JoinHandle<()>>,
    writer_thread: Option<std::thread::JoinHandle<()>>,
    writer_tx: Sender<WriteCmd>,
    shared: Arc<SharedState>,
}

impl ServerHandle {
    /// Signal shutdown and wait for the server threads to finish.
    pub fn stop(mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(sync) = self.shared.sync.get() {
            sync.stop_all();
        }
        let _ = UnixStream::connect(&self.socket_path);
        let _ = self.writer_tx.send(WriteCmd::Shutdown);
        if let Some(h) = self.accept_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.writer_thread.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

enum WriteCmd {
    Configure {
        config: MailConfig,
        reply: Sender<Result<(), MailError>>,
    },
    MaterializeSearch {
        query: String,
        now_unix: i64,
        utc_offset: i64,
        replace: Option<i64>,
        limit: Option<usize>,
        reply: Sender<Result<SearchReply, MailError>>,
    },
    DropSearch(i64),
    Tag(TagCmd),
    IndexSentFile {
        path: PathBuf,
        folder: String,
        reply: Sender<Result<Vec<i64>, MailError>>,
    },
    TriggerIndex,
    SyncCommit {
        commit: SyncCommit,
        reply: Sender<Result<CommitOutcome, MailError>>,
    },
    ApplySpamModel(Result<crate::spam::TrainedModel, MailError>),
    Shutdown,
}

struct TagCmd {
    query: String,
    /// Only what a search shows: less the default exclusions.
    shown: bool,
    add: Vec<String>,
    remove: Vec<String>,
    now_unix: i64,
    utc_offset: i64,
    reply: Sender<Result<u64, MailError>>,
}

struct SharedState {
    paths: ServerPaths,
    writer_tx: Sender<WriteCmd>,
    clients: Mutex<Vec<(u64, Sender<String>)>>,
    next_client_id: AtomicU64,
    config: Mutex<MailConfig>,
    indexing: Mutex<Option<IndexingProgress>>,
    msg_count: AtomicI64,
    thread_count: AtomicI64,
    last_status_emit: Mutex<Option<Instant>>,
    last_changed_emit: Mutex<Option<Instant>>,
    pending_changed: Mutex<Vec<i64>>,
    fast_index: RwLock<FastIndex>,
    shutdown: Arc<AtomicBool>,
    spam_training: AtomicBool,
    index_queued: AtomicBool,
    sync: OnceLock<SyncManager>,
    find: find::FindState,
}

impl SyncHost for SharedState {
    fn commit(&self, commit: SyncCommit) -> Result<CommitOutcome, MailError> {
        let (tx, rx) = bounded(1);
        self.writer_tx
            .send(WriteCmd::SyncCommit { commit, reply: tx })
            .map_err(|_| MailError::Internal("writer thread unavailable".into()))?;
        rx.recv()
            .map_err(|_| MailError::Internal("writer dropped reply".into()))?
    }

    fn status_changed(&self) {
        self.emit_status(true);
    }

    fn arrived(&self, account: &str, folder: &str, count: usize, threads: &[i64]) {
        self.broadcast(&format_arrived_event(account, folder, count, threads));
    }
}

impl SharedState {
    fn new(
        paths: ServerPaths,
        writer_tx: Sender<WriteCmd>,
        config: MailConfig,
        counts: (i64, i64),
        fast_index: FastIndex,
        shutdown: Arc<AtomicBool>,
    ) -> Self {
        Self {
            paths,
            writer_tx,
            clients: Mutex::new(Vec::new()),
            next_client_id: AtomicU64::new(1),
            config: Mutex::new(config),
            indexing: Mutex::new(None),
            msg_count: AtomicI64::new(counts.0),
            thread_count: AtomicI64::new(counts.1),
            last_status_emit: Mutex::new(None),
            last_changed_emit: Mutex::new(None),
            pending_changed: Mutex::new(Vec::new()),
            fast_index: RwLock::new(fast_index),
            shutdown,
            spam_training: AtomicBool::new(false),
            index_queued: AtomicBool::new(false),
            sync: OnceLock::new(),
            find: find::FindState::default(),
        }
    }

    /// Queue at most one incremental local Maildir rescan pass on the writer thread.
    fn queue_index(&self) {
        if !self.index_queued.swap(true, Ordering::SeqCst) {
            let _ = self.writer_tx.send(WriteCmd::TriggerIndex);
        }
    }

    /// Sync `account` now (the `send` path pulls the server's sent copy this way).
    pub fn request_sync(&self, account: &str) {
        if let Some(sync) = self.sync.get() {
            let _ = sync.request(Some(account));
        }
    }

    fn snapshot_status(&self) -> StatusPayload {
        let accounts = self
            .config
            .lock()
            .map(|c| {
                c.account_names()
                    .into_iter()
                    .map(|name| {
                        self.sync.get().and_then(|s| s.status(&name)).unwrap_or(AccountStatus {
                            name,
                            state: "idle".into(),
                            error: None,
                            last: None,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let indexing = self.indexing.lock().ok().and_then(|g| g.clone());
        StatusPayload {
            accounts,
            index: IndexStatus {
                messages: self.msg_count.load(Ordering::Relaxed),
                threads: self.thread_count.load(Ordering::Relaxed),
                indexing,
            },
        }
    }

    fn broadcast(&self, line: &str) {
        let Ok(mut guard) = self.clients.lock() else { return };
        // Never drop a live client on a full event queue; drop the redundant event instead.
        guard.retain(|(_, tx)| match tx.try_send(line.to_owned()) {
            Ok(()) | Err(crossbeam_channel::TrySendError::Full(_)) => true,
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => false,
        });
    }

    fn emit_status(&self, force: bool) {
        let should_emit = self.last_status_emit.lock().is_ok_and(|mut last| {
            let now = Instant::now();
            if force || last.is_none_or(|t| now.duration_since(t) >= STATUS_THROTTLE) {
                *last = Some(now);
                true
            } else {
                false
            }
        });
        if should_emit {
            let payload = self.snapshot_status();
            if let Ok(val) = serde_json::to_value(payload) {
                self.broadcast(&format_event_line("status", &val));
            }
        }
    }

    fn emit_changed(&self, threads: &[i64], force: bool) {
        if let Ok(mut pending) = self.pending_changed.lock() {
            pending.extend_from_slice(threads);
            if pending.is_empty() {
                return;
            }
            let can_emit = self.last_changed_emit.lock().is_ok_and(|mut last| {
                let now = Instant::now();
                if force || last.is_none_or(|t| now.duration_since(t) >= CHANGED_THROTTLE) {
                    *last = Some(now);
                    true
                } else {
                    false
                }
            });
            if can_emit {
                pending.sort_unstable();
                pending.dedup();
                let batch = std::mem::take(&mut *pending);
                self.broadcast(&format_event_line("changed", &json!({ "threads": batch })));
            }
        }
    }
}

/// An exclusive lock on `<index>.lock`, held until the file is dropped.
fn lock_beside(index: &Path) -> Result<std::fs::File, MailError> {
    if let Some(parent) = index.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut name = index.as_os_str().to_owned();
    name.push(".lock");
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(name)?;
    file.lock()?;
    Ok(file)
}

/// Start the daemon in background threads (returns `None` if an existing daemon already answers).
///
/// # Errors
/// Returns `MailError::Io` or `MailError::Db` if binding or DB setup fails.
pub fn start_server(paths: ServerPaths) -> Result<Option<ServerHandle>, MailError> {
    start_server_with_rescan(paths, rescan::LOCAL_RESCAN_INTERVAL)
}

/// Start the daemon with a custom local Maildir rescan interval.
///
/// # Errors
/// Returns `MailError::Io` or `MailError::Db` if binding or DB setup fails.
pub fn start_server_with_rescan(
    paths: ServerPaths,
    rescan_interval: Duration,
) -> Result<Option<ServerHandle>, MailError> {
    // A second `serve` waits here until the first has migrated and bound,
    // then finds its socket alive.
    let startup = lock_beside(&paths.index_path)?;
    if is_socket_alive(&paths.socket_path) {
        return Ok(None);
    }
    ensure_socket_dir(&paths.socket_path)?;
    if paths.socket_path.exists() {
        let _ = std::fs::remove_file(&paths.socket_path);
    }
    let conn = open_writer(&paths.index_path)?;
    clear_search_results(&conn)?;
    let initial_cfg = load_config(&conn)?.unwrap_or_default();
    let (msg_count, thread_count) = read_counts(&conn);
    let fast_index = FastIndex::load(&conn)?;

    let listener = UnixListener::bind(&paths.socket_path)?;
    drop(startup);
    crate::warm::spawn(&paths.index_path);
    let (writer_tx, writer_rx) = unbounded::<WriteCmd>();
    let shutdown = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(SharedState::new(
        paths.clone(),
        writer_tx.clone(),
        initial_cfg.clone(),
        (msg_count, thread_count),
        fast_index,
        Arc::clone(&shutdown),
    ));
    let host = Arc::clone(&shared) as Arc<dyn SyncHost>;
    let _ = shared.sync.set(SyncManager::new(host, paths.index_path.clone()));
    if let Some(sync) = shared.sync.get() {
        sync.configure(&initial_cfg);
    }
    shared.find.refresh_book(&paths.index_path);

    if !initial_cfg.root.is_empty() {
        shared.queue_index();
    }

    let writer_shared = Arc::clone(&shared);
    let writer_thread =
        std::thread::spawn(move || writer_loop(conn, writer_rx, &writer_shared, rescan_interval));

    let accept_shared = Arc::clone(&shared);
    let accept_thread = std::thread::spawn(move || accept_loop(&listener, &accept_shared));

    Ok(Some(ServerHandle {
        shutdown,
        socket_path: paths.socket_path,
        accept_thread: Some(accept_thread),
        writer_thread: Some(writer_thread),
        writer_tx,
        shared,
    }))
}

/// Run the daemon in the foreground until interrupted (exits `Ok(())` if already running).
///
/// # Errors
/// Returns `MailError::Io` or `MailError::Db` on startup failure.
pub fn run_serve(paths: ServerPaths) -> Result<(), MailError> {
    let Some(mut handle) = start_server(paths)? else {
        return Ok(());
    };
    if let Some(t) = handle.accept_thread.take() {
        let _ = t.join();
    }
    if let Some(t) = handle.writer_thread.take() {
        let _ = t.join();
    }
    Ok(())
}

fn is_socket_alive(socket_path: &Path) -> bool {
    UnixStream::connect(socket_path).is_ok()
}

fn ensure_socket_dir(socket_path: &Path) -> Result<(), MailError> {
    if let Some(parent) = socket_path.parent()
        && !parent.exists() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
    Ok(())
}

fn accept_loop(listener: &UnixListener, shared: &Arc<SharedState>) {
    for stream in listener.incoming() {
        if shared.shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else { continue };
        let state = Arc::clone(shared);
        std::thread::spawn(move || handle_client(stream, &state));
    }
}

fn handle_client(stream: UnixStream, shared: &Arc<SharedState>) {
    let Ok(writer_stream) = stream.try_clone() else { return };
    let (out_tx, out_rx) = bounded::<String>(256);
    let client_id = shared.next_client_id.fetch_add(1, Ordering::Relaxed);
    let hello = make_hello(&shared.paths.index_path.to_string_lossy());
    if let Ok(mut banner) = serde_json::to_string(&hello) {
        banner.push('\n');
        let _ = out_tx.send(banner);
    }
    if let Ok(mut clients) = shared.clients.lock() {
        clients.push((client_id, out_tx.clone()));
    }
    let writer_handle = std::thread::spawn(move || client_write_loop(writer_stream, &out_rx));

    let reader_conn = open_reader(&shared.paths.index_path).ok();
    let mut reader = BufReader::new(stream);
    loop {
        match read_bounded_line(&mut reader, MAX_LINE_BYTES) {
            Ok(ReadLineResult::Eof) | Err(_) => break,
            Ok(ReadLineResult::TooLong) => {
                let err = MailError::Invalid("request line exceeds 1 MiB limit".into());
                let _ = out_tx.send(format_error_line(&Value::Null, &err));
            }
            Ok(ReadLineResult::Line(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                if !route_line(&line, reader_conn.as_ref(), shared, &out_tx) {
                    break;
                }
            }
        }
    }

    if let Ok(mut clients) = shared.clients.lock() {
        clients.retain(|(id, _)| *id != client_id);
    }
    drop(out_tx);
    let _ = writer_handle.join();
}

fn client_write_loop(mut stream: UnixStream, rx: &Receiver<String>) {
    for line in rx {
        if stream.write_all(line.as_bytes()).is_err() || stream.flush().is_err() {
            break;
        }
    }
}

fn route_line(
    line: &str,
    reader_conn: Option<&Connection>,
    shared: &Arc<SharedState>,
    out_tx: &Sender<String>,
) -> bool {
    let req: RpcRequest = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(e) => return out_tx.send(format_error_line(&Value::Null, &MailError::Json(e))).is_ok(),
    };
    if req.method == "tree" {
        return route_tree(&req, reader_conn, shared, out_tx);
    }
    // These wait on the network or read message files: their replies
    // come when done, the connection serving others meanwhile.
    let slow: Option<Handler> = match req.method.as_str() {
        "send" => Some(handle_send),
        "hits" => Some(find::handle_hits),
        "filter" => Some(find::handle_filter),
        _ => None,
    };
    if let Some(handler) = slow {
        let state = Arc::clone(shared);
        let tx = out_tx.clone();
        std::thread::spawn(move || {
            let reply = match handler(&req.params, &state) {
                Ok(val) => format_result_line(&req.id, &val),
                Err(err) => format_error_line(&req.id, &err),
            };
            let _ = tx.send(reply);
        });
        return true;
    }
    let reply = match dispatch_method(&req.method, &req.params, reader_conn, shared) {
        Ok(val) => format_result_line(&req.id, &val),
        Err(err) => format_error_line(&req.id, &err),
    };
    out_tx.send(reply).is_ok()
}

fn dispatch_method(
    method: &str,
    params: &Value,
    reader_conn: Option<&Connection>,
    shared: &SharedState,
) -> Result<Value, MailError> {
    match method {
        "hello" => Ok(serde_json::to_value(make_hello(
            &shared.paths.index_path.to_string_lossy(),
        ))?),
        "status" => Ok(serde_json::to_value(shared.snapshot_status())?),
        "search" => handle_search(params, shared),
        "count" => handle_count(params, reader_conn, shared),
        "show" => handle_show(params, reader_conn, shared),
        "tags" => handle_tags(params, reader_conn, shared),
        "part" => parts::handle_part(params, reader_conn, shared),
        "html" => parts::handle_html(params, reader_conn, shared),
        "tag" => handle_tag(params, shared),
        "addresses" => find::handle_addresses(params, shared),
        "configure" => handle_configure(params, shared),
        "sync" => handle_sync(params, shared),
        other => Err(MailError::Unsupported(format!("unknown method: {other}"))),
    }
}

fn handle_send(params: &Value, shared: &SharedState) -> Result<Value, MailError> {
    let path_str = req_str(params, "path")?;
    let from = req_str(params, "from")?;
    let cfg = shared
        .config
        .lock()
        .map_err(|_| MailError::Internal("config lock poisoned".into()))?
        .clone();
    let account = cfg.find_account_by_from(from)?;
    let spool_path = Path::new(path_str);
    let receipt = send_message(&account, spool_path)?;
    handle_sent_copy(&cfg, &account, spool_path, shared)?;
    let _ = std::fs::remove_file(spool_path);
    Ok(json!({ "message_id": receipt.message_id.unwrap_or_default() }))
}

fn handle_sent_copy(
    cfg: &MailConfig,
    account: &AccountConfig,
    spool_path: &Path,
    shared: &SharedState,
) -> Result<(), MailError> {
    if cfg.readonly {
        return Ok(());
    }
    if !account.saves_local_sent() {
        shared.request_sync(&account.name);
        return Ok(());
    }
    if cfg.root.is_empty() {
        return Ok(());
    }
    let raw = std::fs::read(spool_path)?;
    let root = expand_tilde(&cfg.root);
    let (sent_dir, folder) = resolve_sent_folder(&root, &account.maildir, account.sent_folder());
    let cur_path = write_sent_maildir_copy(&sent_dir, &raw)?;
    let (tx, rx) = bounded(1);
    shared
        .writer_tx
        .send(WriteCmd::IndexSentFile {
            path: cur_path,
            folder,
            reply: tx,
        })
        .map_err(|_| MailError::Internal("writer thread unavailable".into()))?;
    rx.recv()
        .map_err(|_| MailError::Internal("writer dropped reply".into()))??;
    Ok(())
}

fn handle_search(params: &Value, shared: &SharedState) -> Result<Value, MailError> {
    let query = req_str(params, "query")?;
    let replace = params.get("replace").and_then(Value::as_i64);
    let utc_offset = params.get("utc_offset").and_then(Value::as_i64).unwrap_or(0);
    let limit = params.get("limit").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
    let now = now_unix();
    if let CompiledSearch::Direct(reply) = compile_search(query, now, utc_offset)? {
        if let Some(old) = replace {
            let _ = shared.writer_tx.send(WriteCmd::DropSearch(old));
        }
        return Ok(serde_json::to_value(reply)?);
    }
    let (tx, rx) = bounded(1);
    shared
        .writer_tx
        .send(WriteCmd::MaterializeSearch {
            query: query.to_owned(),
            now_unix: now,
            utc_offset,
            replace,
            limit,
            reply: tx,
        })
        .map_err(|_| MailError::Internal("writer thread unavailable".into()))?;
    let reply = rx
        .recv()
        .map_err(|_| MailError::Internal("writer dropped reply".into()))??;
    Ok(serde_json::to_value(reply)?)
}

fn handle_count(
    params: &Value,
    reader_conn: Option<&Connection>,
    shared: &SharedState,
) -> Result<Value, MailError> {
    let query = req_str(params, "query")?;
    let utc_offset = params.get("utc_offset").and_then(Value::as_i64).unwrap_or(0);
    let owned;
    let conn = if let Some(c) = reader_conn { c } else {
        owned = open_reader(&shared.paths.index_path)?;
        &owned
    };
    let count = match shared.fast_index.read() {
        Ok(fi) => execute_count(conn, Some(&fi), query, Clock { now: now_unix(), utc_offset })?,
        Err(_) => execute_count(conn, None, query, Clock { now: now_unix(), utc_offset })?,
    };
    Ok(json!({ "count": count }))
}

fn handle_show(
    params: &Value,
    reader_conn: Option<&Connection>,
    shared: &SharedState,
) -> Result<Value, MailError> {
    let owned;
    let conn = if let Some(c) = reader_conn { c } else {
        owned = open_reader(&shared.paths.index_path)?;
        &owned
    };
    let messages = match params.get("message").and_then(Value::as_i64) {
        Some(msg_id) => show_message(conn, msg_id, &shared.paths.tmp_dir)?,
        None => show_thread(conn, req_i64(params, "thread")?, &shared.paths.tmp_dir)?,
    };
    Ok(json!({ "messages": messages }))
}

/// Reply to `tree` from the index at once; its snippets, which need each
/// message file read, follow on another thread as a `snippets` event to
/// this client, so a cold disk never holds the rows or the next request.
fn route_tree(
    req: &RpcRequest,
    reader_conn: Option<&Connection>,
    shared: &Arc<SharedState>,
    out_tx: &Sender<String>,
) -> bool {
    let (reply, files) = match handle_tree(&req.params, reader_conn, shared) {
        Ok((thread, val, files)) => (format_result_line(&req.id, &val), Some((thread, files))),
        Err(err) => (format_error_line(&req.id, &err), None),
    };
    if out_tx.send(reply).is_err() {
        return false;
    }
    if let Some((thread, files)) = files {
        let tx = out_tx.clone();
        let state = Arc::clone(shared);
        std::thread::spawn(move || {
            let snippets = crate::db::tree::read_snippets(&files, MAX_LINE_BYTES - 4096);
            let _ = tx.send(format_event_line("snippets", &json!({ "thread": thread, "snippets": snippets })));
            // Its words, for a filter's first keystroke.
            if let Ok(conn) = open_reader(&state.paths.index_path) {
                let _ = find::thread_words(&conn, thread, &state);
            }
        });
    }
    true
}

fn handle_tree(
    params: &Value,
    reader_conn: Option<&Connection>,
    shared: &SharedState,
) -> Result<(i64, Value, crate::db::tree::Files), MailError> {
    let thread_id = req_i64(params, "thread")?;
    let owned;
    let conn = if let Some(c) = reader_conn { c } else {
        owned = open_reader(&shared.paths.index_path)?;
        &owned
    };
    let mut tree = thread_tree(conn, thread_id)?;
    let ids: Vec<i64> = tree.rows.iter().map(|r| r.id).collect();
    let found = find::tree_query(params, conn, &ids, shared)?;
    // Room for the reply's envelope, and the matches, under the line limit.
    let truncated = crate::db::tree::fit_reply(&mut tree.rows, MAX_LINE_BYTES - 4096 - ids.len() * 12);
    tree.files.truncate(tree.rows.len());
    let mut reply = json!({ "rows": tree.rows, "truncated": truncated });
    if let (Some(Value::Object(found)), Some(obj)) = (found, reply.as_object_mut()) {
        obj.extend(found);
    }
    Ok((thread_id, reply, tree.files))
}

fn handle_tags(
    params: &Value,
    reader_conn: Option<&Connection>,
    shared: &SharedState,
) -> Result<Value, MailError> {
    let utc_offset = params.get("utc_offset").and_then(Value::as_i64).unwrap_or(0);
    let owned;
    let conn = if let Some(c) = reader_conn { c } else {
        owned = open_reader(&shared.paths.index_path)?;
        &owned
    };
    let tags = match shared.fast_index.read() {
        Ok(fi) => tag_counts(conn, Some(&fi), now_unix(), utc_offset)?,
        Err(_) => tag_counts(conn, None, now_unix(), utc_offset)?,
    };
    Ok(json!({ "tags": tags, "folders": folders(conn)? }))
}

fn handle_tag(params: &Value, shared: &SharedState) -> Result<Value, MailError> {
    let query = req_str(params, "query")?.to_owned();
    let add = opt_str_list(params, "add")?;
    let remove = opt_str_list(params, "remove")?;
    let shown = params.get("shown").and_then(Value::as_bool).unwrap_or(false);
    let utc_offset = params.get("utc_offset").and_then(Value::as_i64).unwrap_or(0);
    let (tx, rx) = bounded(1);
    shared
        .writer_tx
        .send(WriteCmd::Tag(TagCmd {
            query,
            shown,
            add,
            remove,
            now_unix: now_unix(),
            utc_offset,
            reply: tx,
        }))
        .map_err(|_| MailError::Internal("writer thread unavailable".into()))?;
    let count = rx
        .recv()
        .map_err(|_| MailError::Internal("writer dropped reply".into()))??;
    Ok(json!({ "messages": count }))
}

fn handle_configure(params: &Value, shared: &SharedState) -> Result<Value, MailError> {
    let config: MailConfig = serde_json::from_value(params.clone())?;
    let (tx, rx) = bounded(1);
    shared
        .writer_tx
        .send(WriteCmd::Configure { config, reply: tx })
        .map_err(|_| MailError::Internal("writer thread unavailable".into()))?;
    rx.recv()
        .map_err(|_| MailError::Internal("writer dropped reply".into()))??;
    Ok(json!({}))
}

fn handle_sync(params: &Value, shared: &SharedState) -> Result<Value, MailError> {
    let account = params.get("account").and_then(Value::as_str);
    if params.get("dry_run").and_then(Value::as_bool).unwrap_or(false) {
        let cfg = shared.config.lock().map(|c| c.clone()).unwrap_or_default();
        let reports = dry_run_accounts(&cfg, &shared.paths.index_path, account)?;
        return Ok(json!({ "accounts": reports }));
    }
    if let Some(sync) = shared.sync.get() {
        sync.request(account)?;
    }
    if account.is_none() {
        shared.queue_index();
    }
    Ok(json!({}))
}

fn writer_loop(
    mut conn: Connection,
    rx: Receiver<WriteCmd>,
    shared: &SharedState,
    rescan_interval: Duration,
) {
    let mut next_search_id = 1i64;
    let mut last_rescan = Instant::now();
    loop {
        if shared.shutdown.load(Ordering::SeqCst) {
            break;
        }
        if last_rescan.elapsed() >= rescan_interval {
            let cfg = shared.config.lock().map(|c| c.clone()).unwrap_or_default();
            if !cfg.root.is_empty() {
                rescan::run_index_pass(&mut conn, &cfg, shared, true);
            }
            last_rescan = Instant::now();
            continue;
        }
        let wait = rescan_interval.saturating_sub(last_rescan.elapsed());
        match rx.recv_timeout(wait) {
            Ok(WriteCmd::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(cmd) => {
                let rescanned = matches!(cmd, WriteCmd::TriggerIndex | WriteCmd::Configure { .. });
                handle_write_cmd(&mut conn, cmd, &mut next_search_id, shared);
                if rescanned {
                    last_rescan = Instant::now();
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn handle_write_cmd(
    conn: &mut Connection,
    cmd: WriteCmd,
    next_search_id: &mut i64,
    shared: &SharedState,
) {
    match cmd {
        WriteCmd::Shutdown => {}
        WriteCmd::Configure { config, reply } => write_configure(conn, &config, &reply, shared),
        WriteCmd::MaterializeSearch {
            query,
            now_unix,
            utc_offset,
            replace,
            limit,
            reply,
        } => {
            let sid = replace.unwrap_or_else(|| {
                let id = *next_search_id;
                *next_search_id += 1;
                id
            });
            let clock = Clock { now: now_unix, utc_offset };
            let res = match shared.fast_index.read() {
                Ok(fi) => execute_search(conn, Some(&fi), &query, clock, sid, limit),
                Err(_) => execute_search(conn, None, &query, clock, sid, limit),
            };
            let _ = reply.send(res);
        }
        WriteCmd::DropSearch(id) => {
            let _ = drop_search_result(conn, id);
        }
        WriteCmd::Tag(cmd) => write_tag(conn, &cmd, shared),
        WriteCmd::SyncCommit { mut commit, reply } => {
            write_sync_commit(conn, &mut commit, &reply, shared);
        }
        WriteCmd::ApplySpamModel(model) => rescan::apply_spam_model(conn, model, shared),
        WriteCmd::IndexSentFile {
            path,
            folder,
            reply,
        } => write_index_sent_file(conn, &path, &folder, &reply, shared),
        WriteCmd::TriggerIndex => {
            shared.index_queued.store(false, Ordering::SeqCst);
            let cfg = shared.config.lock().map(|c| c.clone()).unwrap_or_default();
            if !cfg.root.is_empty() {
                rescan::run_index_pass(conn, &cfg, shared, false);
            }
        }
    }
}

fn write_configure(
    conn: &mut Connection,
    config: &MailConfig,
    reply: &Sender<Result<(), MailError>>,
    shared: &SharedState,
) {
    let res = save_config(conn, config).inspect(|()| {
        if let Ok(mut g) = shared.config.lock() {
            *g = config.clone();
        }
    });
    let trigger = res.is_ok() && !config.root.is_empty();
    if res.is_ok()
        && let Some(sync) = shared.sync.get()
    {
        sync.configure(config);
    }
    let _ = reply.send(res);
    if trigger {
        rescan::run_index_pass(conn, config, shared, false);
    }
}

fn write_tag(conn: &mut Connection, cmd: &TagCmd, shared: &SharedState) {
    let readonly = shared.config.lock().is_ok_and(|c| c.readonly);
    match apply_tags_shown(
        conn,
        &cmd.query,
        cmd.shown,
        &cmd.add,
        &cmd.remove,
        cmd.now_unix,
        cmd.utc_offset,
        readonly,
    ) {
        Ok(tag_res) => {
            if !tag_res.changed_threads.is_empty()
                && let Ok(mut fi) = shared.fast_index.write()
            {
                let _ = fi.refresh_threads(conn, &tag_res.changed_threads);
            }
            let _ = cmd.reply.send(Ok(tag_res.messages_changed));
            if !tag_res.changed_threads.is_empty() {
                shared.emit_changed(&tag_res.changed_threads, true);
            }
        }
        Err(e) => {
            let _ = cmd.reply.send(Err(e));
        }
    }
}

fn write_sync_commit(
    conn: &mut Connection,
    commit: &mut SyncCommit,
    reply: &Sender<Result<CommitOutcome, MailError>>,
    shared: &SharedState,
) {
    let cfg = shared.config.lock().map(|c| c.clone()).unwrap_or_default();
    let (out, res) = apply_commit_with_partial(conn, &cfg, commit);
    if !out.changed_threads.is_empty() {
        if !commit.new_files.is_empty() || !commit.staged_files.is_empty() {
            shared.find.refresh_book(&shared.paths.index_path);
        }
        if let Ok(mut fi) = shared.fast_index.write() {
            let _ = fi.refresh_threads(conn, &out.changed_threads);
        }
        let (msgs, threads) = read_counts(conn);
        shared.msg_count.store(msgs, Ordering::Relaxed);
        shared.thread_count.store(threads, Ordering::Relaxed);
        shared.emit_status(false);
        shared.emit_changed(&out.changed_threads, true);
    }
    let _ = reply.send(res.map(|()| out));
}

fn write_index_sent_file(
    conn: &mut Connection,
    path: &Path,
    folder: &str,
    reply: &Sender<Result<Vec<i64>, MailError>>,
    shared: &SharedState,
) {
    match index_sent_file(conn, path, folder) {
        Ok(changed_threads) => {
            let (msgs, threads) = read_counts(conn);
            shared.msg_count.store(msgs, Ordering::Relaxed);
            shared.thread_count.store(threads, Ordering::Relaxed);
            if !changed_threads.is_empty() {
                if let Ok(mut fi) = shared.fast_index.write() {
                    let _ = fi.refresh_threads(conn, &changed_threads);
                }
                shared.find.refresh_book(&shared.paths.index_path);
            }
            let _ = reply.send(Ok(changed_threads.clone()));
            shared.emit_status(false);
            if !changed_threads.is_empty() {
                shared.emit_changed(&changed_threads, true);
            }
        }
        Err(e) => {
            let _ = reply.send(Err(e));
        }
    }
}

fn req_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, MailError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| MailError::Invalid(format!("missing string parameter '{key}'")))
}

fn req_i64(params: &Value, key: &str) -> Result<i64, MailError> {
    params
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| MailError::Invalid(format!("missing integer parameter '{key}'")))
}

fn opt_str_list(params: &Value, key: &str) -> Result<Vec<String>, MailError> {
    let Some(val) = params.get(key) else {
        return Ok(Vec::new());
    };
    let arr = val
        .as_array()
        .ok_or_else(|| MailError::Invalid(format!("parameter '{key}' must be an array")))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| MailError::Invalid(format!("'{key}' items must be strings")))?;
        out.push(s.to_owned());
    }
    Ok(out)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

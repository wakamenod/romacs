//! No file watcher: this system has no inotify (macOS), and kqueue's
//! `kevent` is unsafe in rustix while this crate forbids unsafe code. So
//! [`Watcher::start`] refuses: the server offers no `CAP_INOTIFY`, refuses
//! a watch as `Unsupported`, and caches directory listings without push
//! invalidation, as with an inotify it cannot open on Linux.
use std::path::Path;

use crossbeam_channel::Sender;
use romacs_remote_proto::msg::{ErrorCode, Frame, RpcError};

/// A watcher this system cannot make: no value of it exists.
pub enum Watcher {}

impl Watcher {
    /// Refuse: there is no file notification here.
    pub fn start(_tx: Sender<Frame>) -> Result<Self, RpcError> {
        Err(RpcError::new(ErrorCode::Unsupported, "file notification is not available on this system"))
    }

    pub fn add_watch(&self, _path: &Path, _watch_attributes: bool) -> Result<u64, RpcError> { match *self {} }

    pub fn watch_dir_for_cache(&self, _dir: &Path) -> bool { match *self {} }

    pub fn remove_watch(&self, _watch_id: u64) -> Result<(), RpcError> { match *self {} }
}

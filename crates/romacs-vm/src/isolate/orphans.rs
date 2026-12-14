//! A zygote's children once it has died, on macOS (`isolate.rs`). On Linux
//! a child forked from a zygote has the parent-death signal, so it ends
//! with its zygote. macOS has none: there a child watches its own socket to
//! the spawner (`host::end_with_spawner`), and the spawner, which sees its
//! zygote die, ends the children the zygote had released. Each sibling
//! would inherit a pipe per child from the zygote, so the zygote holds none
//! for them. A child it never released dies at its gate's close.
use super::{HashMap, Worker};

/// SIGTERM to each worker of WORKERS that a zygote forked and released,
/// that still runs, and whose zygote has died or been forgotten: what the
/// death signal sends on Linux. Asked again at each settling until it dies;
/// `Worker::signal` goes by pid only while its pidfd says it runs.
pub(super) fn end_orphans(workers: &HashMap<u64, Worker>) {
    for worker in workers.values() {
        let Some(zygote) = worker.zygote else { continue };
        let zygote_gone = workers.get(&zygote).is_none_or(|zygote| zygote.status.is_some());
        if zygote_gone && worker.status.is_none() && worker.pid != 0 {
            let _ = worker.signal(libc::SIGTERM);
        }
    }
}

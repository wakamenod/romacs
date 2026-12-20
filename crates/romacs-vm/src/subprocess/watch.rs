//! The GUI's prompt and idle waits borrow process descriptors only until
//! Lisp can run again. Reuse the polling thread, never a registration.

use super::poll_retrying;
use std::cell::Cell;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;

thread_local! {
    // At most one idle poller per host thread. Taking it keeps even
    // overlapping watches independent. Thread exit drops and joins it.
    static IDLE: Cell<Option<Poller>> = const { Cell::new(None) };
}

/// A one-shot watch over the host's current process descriptors. Keep
/// them open until drop, which waits for the worker to stop using them.
pub struct ProcessWatch(Option<Poller>);

impl ProcessWatch {
    /// Call READY once a watched descriptor is ready.
    /// # Errors
    /// Returns the OS error if the cancel pair or polling thread cannot be created.
    pub fn start(fds: Vec<(RawFd, i16)>, ready: impl FnOnce() + Send + 'static) -> io::Result<Self> {
        let poller = IDLE.take().map_or_else(Poller::new, Ok)?;
        let job = Job { fds, ready: Box::new(ready) };
        if let Some(sender) = &poller.jobs && sender.send(job).is_ok() {
            Ok(Self(Some(poller)))
        } else {
            Err(io::Error::other("process watcher stopped"))
        }
    }
}

impl Drop for ProcessWatch {
    fn drop(&mut self) {
        let Some(mut poller) = self.0.take() else { return };
        // One byte per job, even if readiness won the race. Only after
        // the worker consumes it may Lisp close and reuse these numbers.
        // HOST(pure): in-process: wakes the private poll thread
        if poller.cancel.write_all(&[0]).is_ok() && poller.done.recv().is_ok() {
            let _ = IDLE.try_with(|idle| idle.set(Some(poller)));
        }
    }
}

struct Job {
    fds: Vec<(RawFd, i16)>,
    ready: Box<dyn FnOnce() + Send>,
}

struct Poller {
    cancel: std::os::unix::net::UnixStream,
    jobs: Option<SyncSender<Job>>,
    done: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl Poller {
    fn new() -> io::Result<Self> {
        // HOST(std::net, pure): in-process: cancellation pair private to the poller
        let (cancel, mut stop) = std::os::unix::net::UnixStream::pair()?;
        let (jobs, requests) = sync_channel::<Job>(1);
        let (finished, done) = sync_channel(1);
        // HOST(pure): starts a thread of this process
        let thread = std::thread::Builder::new().name("process-watch".into()).spawn(move || {
            for job in requests {
                job.run(stop.as_raw_fd());
                if stop.read_exact(&mut [0]).is_err() || finished.send(()).is_err() { break; }
            }
        })?;
        Ok(Self { cancel, jobs: Some(jobs), done, thread: Some(thread) })
    }
}

impl Drop for Poller {
    fn drop(&mut self) {
        self.jobs.take();
        // Also interrupt poll if sending the cancel byte failed.
        let _ = self.cancel.shutdown(std::net::Shutdown::Both);
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

impl Job {
    fn run(mut self, stop: RawFd) {
        self.fds.push((stop, libc::POLLIN));
        if let Ok(events) = poll_retrying(&self.fds, None, || false)
            && events.last() == Some(&0)
            && events.iter().any(|&r| r != 0)
        {
            (self.ready)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    const LIMIT: Duration = Duration::from_secs(3);

    #[test]
    fn process_watch_scales_with_hosts_across_repeated_waits() {
        let sockets: Vec<_> = (0..64).map(|_| UnixStream::pair().unwrap()).collect();
        let fds: Vec<_> = sockets.iter().map(|(r, _)| (r.as_raw_fd(), libc::POLLIN)).collect();
        let (ready, worker) = sync_channel(1);
        let mut ids = std::collections::HashSet::new();
        for n in [1, 32, 256] {
            for _ in 0..n {
                let signal = ready.clone();
                let _watch = ProcessWatch::start(fds.clone(), move || signal.send(std::thread::current().id()).unwrap()).unwrap();
                (&sockets[63].1).write_all(b"x").unwrap();
                ids.insert(worker.recv_timeout(LIMIT).unwrap());
                (&sockets[63].0).read_exact(&mut [0]).unwrap();
            }
            assert_eq!(ids.len(), 1, "worker count after {n} more waits");
        }
    }

    #[test]
    fn cancelled_watch_releases_its_descriptor_before_reuse() {
        let (old, _sender) = UnixStream::pair().unwrap();
        let mut fd = OwnedFd::from(old);
        let fds = vec![(fd.as_raw_fd(), libc::POLLIN)];
        let (old_signal, stale) = sync_channel(1);
        drop(ProcessWatch::start(fds.clone(), move || old_signal.send(()).unwrap()).unwrap());
        assert_eq!(stale.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected));

        let (new, mut sender) = UnixStream::pair().unwrap();
        rustix::io::dup2(new, &mut fd).unwrap();
        let (signal, ready) = sync_channel(1);
        let _watch = ProcessWatch::start(fds, move || signal.send(()).unwrap()).unwrap();
        sender.write_all(b"new").unwrap();
        ready.recv_timeout(LIMIT).unwrap();
    }

    #[test]
    fn host_exit_shuts_down_its_idle_worker() {
        let mut cancel = std::thread::spawn(|| {
            let (r, _w) = UnixStream::pair().unwrap();
            let watch = ProcessWatch::start(vec![(r.as_raw_fd(), libc::POLLIN)], || {}).unwrap();
            let cancel = watch.0.as_ref().unwrap().cancel.try_clone().unwrap();
            // While the worker holds the other end: macOS refuses a timeout
            // on a socket whose peer has closed (EINVAL).
            cancel.set_read_timeout(Some(LIMIT)).unwrap();
            drop(watch);
            cancel
        }).join().unwrap();
        assert_eq!(cancel.read(&mut [0]).unwrap(), 0);
    }
}

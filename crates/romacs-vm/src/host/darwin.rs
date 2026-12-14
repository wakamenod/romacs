//! macOS's own calls that no crate in Cargo.lock wraps: a spawn's file
//! action that keeps a descriptor at its number ([`spawn_keeps`]), and a
//! thread's CPU time, read from any thread through the thread's Mach port
//! (`thread_info`), which rustix lacks. The reader holds a send right of its own on the port: a port
//! name borrowed from the C library could, once the thread exits, be given
//! to another port, and `thread_info` would then read or wait on that one.
//! A held right keeps the name the thread's own: once the thread is gone it
//! is a dead name, which `thread_info` refuses. And the process's threads
//! by port name (`task_threads`), for a zygote that forks only alone.
//!
//! For worker VMs besides: a socket's `SIGIO` owner, a poll from a signal
//! handler, a socket's send low-water mark and a process's memory
//! footprint.
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, RawFd};
use std::sync::{Mutex, PoisonError};

// UNSAFE(no crate in Cargo.lock wraps Mach ports, the libc crate deprecates its mach_thread_self and lacks addinherit_np and pthread_main_thread_np)
// SAFETY: these are the system's own declarations (mach/mach_init.h,
// mach/mach_port.h, spawn.h, pthread.h): the task's port, set before main
// and never changed; mach_thread_self, which returns a new send right on
// the calling thread's port; mach_port_deallocate, which gives a right
// back, taking the task's port and the name; the inherit file action,
// taking a file-actions object and a descriptor; and the main thread,
// taking nothing.
unsafe extern "C" {
    static mach_task_self_: libc::mach_port_t;
    fn mach_thread_self() -> libc::mach_port_t;
    fn pthread_main_thread_np() -> libc::pthread_t;
    fn mach_port_deallocate(task: libc::mach_port_t, name: libc::mach_port_t) -> libc::kern_return_t;
    fn posix_spawn_file_actions_addinherit_np(actions: *mut libc::posix_spawn_file_actions_t, fd: libc::c_int) -> libc::c_int;
}

/// The file action that gives a child spawned under
/// `POSIX_SPAWN_CLOEXEC_DEFAULT` the descriptor FD as TARGET: dup2, or for
/// a descriptor already at TARGET the inherit action, as macOS's dup2 onto
/// itself leaves its close-on-exec flag set.
///
/// # Safety
/// ACTIONS is an initialized file-actions object.
// UNSAFE(it adds to a file-actions object by raw pointer, as posix_spawn's calls take it)
pub(super) unsafe fn spawn_keeps(actions: *mut libc::posix_spawn_file_actions_t, fd: libc::c_int, target: libc::c_int) -> libc::c_int {
    // UNSAFE(no crate in Cargo.lock wraps posix_spawn's file actions)
    // SAFETY: the caller's ACTIONS is initialized; FD and TARGET are integers.
    unsafe {
        if fd == target { posix_spawn_file_actions_addinherit_np(actions, fd) } else { libc::posix_spawn_file_actions_adddup2(actions, fd, target) }
    }
}

/// The CPU-time clock of the thread that made it, readable from any thread
/// while held: a send right on the thread's Mach port, given back on drop.
pub(super) struct ThreadCpuClock(libc::mach_port_t);

impl ThreadCpuClock {
    /// The calling thread's clock: a send right of the caller's own on its
    /// port (`mach_thread_self`).
    #[expect(clippy::unnecessary_wraps, reason = "Linux's twin asks the C library for the clock id, which can fail")]
    pub(super) fn of_this_thread() -> io::Result<Self> {
        // UNSAFE(no crate in Cargo.lock wraps Mach ports)
        // SAFETY: mach_thread_self takes nothing; the right it returns is
        // this value's, given back once on drop.
        Ok(Self(unsafe { mach_thread_self() }))
    }

    /// Seconds and nanoseconds of user and system time; None once the
    /// thread is gone.
    pub(super) fn now(&self) -> Option<(i64, i64)> {
        let info = self.basic_info()?;
        let micros = [info.user_time, info.system_time].iter().map(|t| i64::from(t.seconds) * 1_000_000 + i64::from(t.microseconds)).sum::<i64>();
        Some((micros / 1_000_000, micros % 1_000_000 * 1000))
    }

    /// Whether the thread is running: on a CPU or waiting for one
    /// (`TH_STATE_RUNNING`); None once it is gone.
    pub(super) fn running(&self) -> Option<bool> {
        self.basic_info().map(|info| info.run_state == libc::TH_STATE_RUNNING)
    }

    /// thread_info's basic record of the thread; None once it is gone.
    fn basic_info(&self) -> Option<libc::thread_basic_info> {
        let mut info = std::mem::MaybeUninit::<libc::thread_basic_info>::zeroed();
        let mut count = libc::THREAD_BASIC_INFO_COUNT;
        // UNSAFE(rustix has no Mach calls: thread_info is the kernel's Mach interface)
        // SAFETY: the port is a send right this value holds, so its name is
        // the thread's or a dead name, never another port's. INFO is a
        // zeroed thread_basic_info of COUNT words, which thread_info fills
        // when it returns KERN_SUCCESS.
        unsafe {
            (libc::thread_info(self.0, libc::THREAD_BASIC_INFO as libc::thread_flavor_t, info.as_mut_ptr().cast(), &raw mut count) == libc::KERN_SUCCESS)
                .then(|| info.assume_init())
        }
    }
}

impl Drop for ThreadCpuClock {
    // HOST(escape): gives back the send right on a thread's port this value held: no inverse (the closing rule)
    fn drop(&mut self) {
        // UNSAFE(no crate in Cargo.lock wraps Mach ports)
        // SAFETY: the right is this value's own, given back exactly once;
        // the task's port is only read.
        unsafe { mach_port_deallocate(mach_task_self_, self.0) };
    }
}

/// A thread's clock kept for reading from another thread: the right is
/// held until replaced, so a read never meets a name given back.
pub(super) struct WatchedClock(
    // CELL(Plain)
    Mutex<Option<ThreadCpuClock>>,
);

impl WatchedClock {
    pub(super) const fn new() -> Self { Self(Mutex::new(None)) }

    /// Keep CLOCK, giving back the one kept before.
    pub(super) fn keep(&self, clock: Option<ThreadCpuClock>) {
        let old = std::mem::replace(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner), clock);
        drop(old);
    }

    /// The kept clock's reading; None when none is kept or its thread is gone.
    pub(super) fn now(&self) -> Option<(i64, i64)> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).as_ref()?.now()
    }
}

/// The calling thread's id: its Mach port's name, unique among the
/// process's live threads, as a kernel thread id is, and like one free for
/// reuse once the thread exits. Only a number: no Mach call is made on it.
pub(super) fn thread_id() -> i32 {
    // UNSAFE(rustix has no Mach thread ports: pthread_mach_thread_np is the C library's)
    // SAFETY: pthread_self is the calling thread; the name is only read.
    let port = unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) };
    i32::try_from(port).unwrap_or(i32::MAX)
}

/// The main thread's Mach port, as `thread_id` names a thread. In a child
/// forked from another thread the main thread is gone: its port is then
/// null (0), which names no thread.
pub(super) fn main_thread() -> u32 {
    // UNSAFE(rustix has no Mach thread ports: pthread_main_thread_np and pthread_mach_thread_np are the C library's)
    // SAFETY: both take no memory of the caller and read the C library's
    // own record of the main thread, which stays valid for the process's
    // life, a forked child's too, where it outlives the thread it named.
    unsafe { libc::pthread_mach_thread_np(pthread_main_thread_np()) }
}

/// The Mach ports of this process's threads (`task_threads`), as
/// `thread_id` names each: the port names this task already holds for
/// them, whose references the list added are dropped again.
pub(super) fn threads() -> io::Result<Vec<u32>> {
    let mut list: libc::thread_act_array_t = std::ptr::null_mut();
    let mut count: libc::mach_msg_type_number_t = 0;
    // UNSAFE(rustix has no Mach calls: task_threads is the kernel's Mach interface)
    // SAFETY: task_threads writes the array it allocates and its length
    // into the two locals; on success the array holds COUNT ports, each a
    // send right of ours, which are read once, released, and the array
    // freed with the size it was allocated as.
    unsafe {
        let task = mach_task_self_;
        if libc::task_threads(task, &raw mut list, &raw mut count) != libc::KERN_SUCCESS {
            return Err(io::Error::other("task_threads refused"));
        }
        let ports = std::slice::from_raw_parts(list, count as usize).to_vec();
        for &port in &ports { mach_port_deallocate(task, port); }
        libc::vm_deallocate(task, list as libc::vm_address_t, count as usize * size_of::<libc::thread_act_t>());
        Ok(ports)
    }
}

/// The length of a `c_int` socket option.
#[expect(clippy::cast_possible_truncation, reason = "a c_int's size, 4, fits any socklen_t")]
const INT_LEN: libc::socklen_t = size_of::<libc::c_int>() as libc::socklen_t;

/// fcntl(`F_SETOWN`): `SIGIO` for SOCKET goes to this process. rustix has
/// no `F_SETOWN`.
pub(super) fn own_signals(socket: BorrowedFd<'_>) -> io::Result<()> {
    // UNSAFE(rustix has no F_SETOWN: fcntl's owner commands are the C library's)
    // SAFETY: fcntl takes a descriptor the caller borrows and two integers,
    // and reads no memory.
    super::sys::status(unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_SETOWN, libc::getpid()) })
}

/// Whether FD, a socket a signal handler holds as a raw number, has hung
/// up: its peer closed. A poll for `POLLIN` that does not wait, since macOS
/// reports `POLLHUP` only beside an asked `POLLIN`. Async-signal-safe.
pub(super) fn hung_up(fd: RawFd) -> bool {
    let mut set = [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }];
    // UNSAFE(rustix's poll takes borrowed descriptors, and borrowing the raw number a signal handler holds is unsafe)
    // SAFETY: poll reads and writes the one pollfd SET owns; a descriptor
    // is only a number to it, and one closed meanwhile answers POLLNVAL.
    let ready = unsafe { libc::poll(set.as_mut_ptr(), 1, 0) };
    ready == 1 && set[0].revents & libc::POLLHUP != 0
}

/// setsockopt(`SO_SNDLOWAT`): a send on SOCKET writes nothing until room
/// for the smaller of BYTES and the whole request is free. rustix has no
/// low-water options.
pub(super) fn set_send_low_water(socket: BorrowedFd<'_>, bytes: usize) -> io::Result<()> {
    let value = libc::c_int::try_from(bytes).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // UNSAFE(rustix has no SO_SNDLOWAT: low-water options are the C library's)
    // SAFETY: setsockopt reads the one c_int VALUE, of the size given.
    super::sys::status(unsafe {
        libc::setsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDLOWAT, (&raw const value).cast(), INT_LEN)
    })
}

/// getsockopt(`SO_SNDLOWAT`): SOCKET's send low-water mark, as the kernel
/// clamped it.
pub(super) fn send_low_water(socket: BorrowedFd<'_>) -> io::Result<usize> {
    let mut value: libc::c_int = 0;
    let mut len = INT_LEN;
    // UNSAFE(rustix has no SO_SNDLOWAT: low-water options are the C library's)
    // SAFETY: getsockopt writes at most LEN bytes into the one c_int VALUE.
    super::sys::status(unsafe { libc::getsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDLOWAT, (&raw mut value).cast(), &raw mut len) })?;
    usize::try_from(value).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
}

/// PID's physical footprint in bytes (`proc_pid_rusage`): the memory
/// Activity Monitor charges it, its shared pages counted whole. None once
/// it is gone.
pub(super) fn footprint(pid: i32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // UNSAFE(rustix has no proc_pid_rusage: libproc is the C library's)
    // SAFETY: INFO is a zeroed rusage_info_v4, the record RUSAGE_INFO_V4
    // asks the call to fill, and it is read only after a success.
    unsafe { (libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, info.as_mut_ptr().cast()) == 0).then(|| info.assume_init().ri_phys_footprint) }
}

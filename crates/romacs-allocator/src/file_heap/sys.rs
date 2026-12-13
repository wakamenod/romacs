//! The kernel calls of the file heap that only Linux has: the memory file,
//! userfaultfd's write watch, punching the file, leaving the range out of
//! forks, and the signal mask around a fork. Elsewhere there is no
//! asynchronous write-protect to list a fold's pages with, so the heap never
//! starts: the memory file is refused (`ENOSYS`), `start` says so, and every
//! path stays the off one. The other calls there only refuse, should one be
//! reached.
//!
//! The unsafe calls go through libc, as no crate makes them safe: rustix's
//! userfaultfd, ioctl and madvise are unsafe functions too, its userfaultfd
//! flags name no `UFFD_USER_MODE_ONLY`, and its sigprocmask is in its
//! runtime module, which is for C runtimes that replace the C library
//! rather than run beside it.
use super::Refused;
use std::fs::File;
use std::os::fd::OwnedFd;

/// A new memory file, closed on exec.
#[cfg(target_os = "linux")]
pub(super) fn memory_file() -> Result<File, Refused> {
    let file = rustix::fs::memfd_create(c"romacs-heap", rustix::fs::MemfdFlags::CLOEXEC).map_err(|e| Refused::System("memory file", e.raw_os_error()))?;
    Ok(File::from(file))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn memory_file() -> Result<File, Refused> {
    Err(Refused::System("memory file", libc::ENOSYS))
}

#[cfg(target_os = "linux")]
const UFFDIO_API: libc::c_ulong = 0xc018_aa3f;
#[cfg(target_os = "linux")]
const UFFD_API: u64 = 0xaa;
#[cfg(target_os = "linux")]
const UFFD_USER_MODE_ONLY: libc::c_int = 1;
#[cfg(target_os = "linux")]
const UFFD_FEATURE_WP_HUGETLBFS_SHMEM: u64 = 1 << 12;
#[cfg(target_os = "linux")]
const UFFD_FEATURE_WP_ASYNC: u64 = 1 << 15;

/// A userfaultfd for asynchronous write-protect.
#[cfg(target_os = "linux")]
pub(super) fn watch() -> Result<OwnedFd, Refused> {
    use std::os::fd::FromRawFd;
    let mut api = [UFFD_API, UFFD_FEATURE_WP_ASYNC | UFFD_FEATURE_WP_HUGETLBFS_SHMEM, 0];
    // UNSAFE(rustix's userfaultfd and ioctl are unsafe fns too, and its flags name no UFFD_USER_MODE_ONLY)
    // SAFETY: the system call takes flags and returns a new descriptor,
    // which the `OwnedFd` then alone owns; `api` is the kernel's `struct
    // uffdio_api`, three u64, live for the call.
    let (watch, agreed) = unsafe {
        let Ok(fd) = i32::try_from(libc::syscall(libc::SYS_userfaultfd, libc::O_CLOEXEC | UFFD_USER_MODE_ONLY)) else { return Err(Refused::System("write watch", 0)) };
        if fd < 0 {
            return Err(Refused::System("write watch", super::errno()));
        }
        (OwnedFd::from_raw_fd(fd), libc::ioctl(fd, UFFDIO_API, api.as_mut_ptr()) == 0)
    };
    if !agreed {
        return Err(Refused::System("write watch", super::errno()));
    }
    Ok(watch)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn watch() -> Result<OwnedFd, Refused> {
    Err(Refused::System("write watch", libc::ENOSYS))
}

/// Punch LEN bytes of FILE at OFFSET, keeping its size. False when refused.
#[cfg(target_os = "linux")]
pub(super) fn punch(file: &File, offset: u64, len: u64) -> bool {
    use rustix::fs::FallocateFlags;
    rustix::fs::fallocate(file, FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE, offset, len).is_ok()
}

#[cfg(not(target_os = "linux"))]
pub(super) fn punch(_: &File, _: u64, _: u64) -> bool {
    false
}

/// Leave the LEN bytes at START out of forks (OUT), or put them back. False
/// when the kernel refused. The memory must be the caller's own mapping.
#[cfg(target_os = "linux")]
pub(super) fn leave_out_of_forks(start: usize, len: usize, out: bool) -> bool {
    // UNSAFE(rustix's madvise is an unsafe fn too: advice on memory by address is unsafe in every crate)
    // SAFETY: the range's mapped part, which this module owns; the advice changes only what a fork copies.
    let advised = unsafe { libc::madvise(start as *mut std::ffi::c_void, len, if out { libc::MADV_DONTFORK } else { libc::MADV_DOFORK }) };
    advised == 0
}

#[cfg(not(target_os = "linux"))]
pub(super) fn leave_out_of_forks(_: usize, _: usize, _: bool) -> bool {
    false
}

/// Make MASK the calling thread's blocked signals; the set it had, when the kernel says.
#[cfg(target_os = "linux")]
pub(super) fn block(mask: u64) -> Option<u64> {
    let mut old = 0u64;
    // UNSAFE(rustix's sigprocmask is in its runtime module, left off: a raw system call)
    // SAFETY: both sets are live u64, the size of the kernel's signal set, which the last argument says.
    let done = unsafe { libc::syscall(libc::SYS_rt_sigprocmask, libc::SIG_SETMASK, &raw const mask, &raw mut old, size_of::<u64>()) };
    (done == 0).then_some(old)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn block(_: u64) -> Option<u64> {
    None
}

#[cfg(all(test, not(target_os = "linux")))]
mod tests {
    /// Without Linux's calls the heap never starts, and says which step refused.
    #[test]
    fn the_heap_refuses_to_start_and_stays_off() {
        use crate::file_heap::{active, fold, page_size, start, Refused};
        assert_eq!(start(page_size()), Err(Refused::System("memory file", libc::ENOSYS)));
        assert!(!active() && fold().is_none());
    }
}

//! The arena's system calls that only Linux has, each beside its macOS
//! twin; there the arena stays off (`start`) and these
//! are not reached: a memory file, punching a file's pages out, the
//! kernel's copy between files, and a mapping at an address that replaces
//! nothing. The twins refuse with `ENOSYS`, which each caller already
//! takes as "not here": no backing file, pages not released, a copy
//! through a buffer. Entropy comes from `getentropy` there.
use std::os::fd::{BorrowedFd, OwnedFd};

/// Whether this system can have world images, and so the world arena:
/// images map at a fixed address and key on the loader's ELF objects,
/// which is Linux's. Elsewhere the system allocator serves the heap and a
/// world refuses.
#[must_use]
pub fn images_possible() -> bool { cfg!(target_os = "linux") }

/// A memory file named NAME, close-on-exec.
#[cfg(target_os = "linux")]
pub(super) fn memory_file(name: &std::ffi::CStr) -> rustix::io::Result<OwnedFd> {
    // HOST(rustix::file, pure): in-process memory: an arena's unlinked memory file, which no other
    // process sees. The name is static, so nothing allocates.
    rustix::fs::memfd_create(name, rustix::fs::MemfdFlags::CLOEXEC)
}

/// Refused: no memory file here.
#[cfg(target_os = "macos")]
pub(super) fn memory_file(_name: &std::ffi::CStr) -> rustix::io::Result<OwnedFd> { Err(rustix::io::Errno::NOSYS) }

/// Drop LEN bytes of FD's pages from OFFSET, keeping its size: they read
/// as zero again.
#[cfg(target_os = "linux")]
pub(super) fn punch(fd: BorrowedFd<'_>, offset: u64, len: u64) -> rustix::io::Result<()> {
    let punch = rustix::fs::FallocateFlags::PUNCH_HOLE | rustix::fs::FallocateFlags::KEEP_SIZE;
    // HOST(pure): in-process memory: punches holes in an arena's unlinked memory file, which no other process sees
    rustix::fs::fallocate(fd, punch, offset, len)
}

/// Refused: no hole punching here.
#[cfg(target_os = "macos")]
pub(super) fn punch(_fd: BorrowedFd<'_>, _offset: u64, _len: u64) -> rustix::io::Result<()> { Err(rustix::io::Errno::NOSYS) }

/// Up to WANT bytes of FROM at INPUT to TO at OUTPUT, by the kernel.
#[cfg(target_os = "linux")]
pub(super) fn copy_file_range(from: BorrowedFd<'_>, input: &mut u64, to: BorrowedFd<'_>, output: &mut u64, want: usize) -> rustix::io::Result<usize> {
    // HOST(rustix::file, thread, escape): copies the builder arena's backing file into the image file the builder
    // opened through host
    rustix::fs::copy_file_range(from, Some(input), to, Some(output), want)
}

/// Refused: the caller copies through a buffer.
#[cfg(target_os = "macos")]
pub(super) fn copy_file_range(_from: BorrowedFd<'_>, _input: &mut u64, _to: BorrowedFd<'_>, _output: &mut u64, _want: usize) -> rustix::io::Result<usize> {
    Err(rustix::io::Errno::NOSYS)
}

/// Fill BYTES with entropy, allocating nothing: whether it was.
#[cfg(target_os = "linux")]
pub(super) fn random(bytes: &mut [u8]) -> bool {
    // HOST(rustix::query, pure): a random arena address; no Lisp value depends on it
    rustix::rand::getrandom(&mut *bytes, rustix::rand::GetRandomFlags::empty()) == Ok(bytes.len())
}

/// Fill BYTES with entropy (`getentropy`), allocating nothing: whether it was.
#[cfg(target_os = "macos")]
pub(super) fn random(bytes: &mut [u8]) -> bool {
    // A random arena address; no Lisp value depends on it.
    getrandom::fill(bytes).is_ok()
}

/// The flag that maps at an address only where nothing is mapped.
#[cfg(target_os = "linux")]
pub(super) const NO_REPLACE: rustix::mm::MapFlags = rustix::mm::MapFlags::FIXED_NOREPLACE;

/// No flag: macOS has no `MAP_FIXED_NOREPLACE`, so the address is a hint,
/// which replaces nothing, and a mapping placed elsewhere is undone
/// (`map::map`).
#[cfg(target_os = "macos")]
pub(super) const NO_REPLACE: rustix::mm::MapFlags = rustix::mm::MapFlags::empty();

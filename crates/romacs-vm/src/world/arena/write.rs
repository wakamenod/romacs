//! Writing an arena as an image: its used prefix copied by the kernel
//! from the memory file behind it, with its free blocks zeroed first
//! (`write_image`, a builder's; `save::write_save`, a session's).
use super::*;

/// Write the arena to FILE as an image with FIELDS (its length is set
/// here), with holes where the arena never touched a page. The caller
/// allocates nothing meanwhile on any thread: the allocator is locked
/// throughout. Only a builder writes images: its arena is a shared mapping
/// of a backing file.
///
/// The image is the backing file's bytes, copied by the kernel. Nothing
/// here loads heap memory as Rust values: the heap holds padding and
/// unused capacity no Rust value initialized, and reading those bytes,
/// even to test them for zero, would be undefined behaviour. The file's
/// extents (SEEK_DATA) say which pages hold data, and copy_file_range,
/// or pread into a buffer this function owns, moves it. The allocator's
/// own loads here are of words it stored: the free-list links and run
/// heads `scrub` follows.
///
/// # Safety
/// FIELDS.root must be the address of a live allocation the image's reader
/// takes ownership of.
// UNSAFE(only the caller knows what FIELDS.root holds, which the reader takes)
pub unsafe fn write_image(file: &std::fs::File, mut fields: ImageFields) -> std::io::Result<usize> {
    if !active() {
        return Err(std::io::Error::other("the arena is not this process's heap"));
    }
    let Some(backing) = BACKING.get().filter(|_| IMAGE_ARENA.get().is_none()) else {
        return Err(std::io::Error::other("only a builder's file-backed arena can be written as an image"));
    };
    let mut locked = Locked::take();
    let Some(mut heap) = locked.heap(&FIRST_ARENA) else {
        drop(locked);
        return Err(std::io::Error::other("the arena is not this process's heap"));
    };
    scrub(&mut heap, backing.as_fd());
    let Some(len) = padded_len(&mut heap) else {
        drop(locked);
        return Err(std::io::Error::other("arena image reaches its reservation limit"));
    };
    fields.len = len;
    let saved = heap.image;
    heap.image = fields;
    let result = copy_extents(backing.as_fd(), file.as_fd(), fields.len);
    heap.image = saved;
    drop(locked);
    result.map(|()| fields.len)
}

/// Round the image length up to the host OS page size, verify it fits strictly
/// inside the reservation (matching `map_image_fd`'s `len < reserve`), and zero
/// any padding between `heap.top` and `heap.base + len` so freed top bytes are
/// never copied into the image. Allocates nothing (called under the arena lock).
pub(super) fn padded_len(heap: &mut Heap<'_>) -> Option<usize> {
    let used = heap.top - heap.base;
    let len = used.next_multiple_of(map::os_page());
    if len >= heap.reserve {
        return None;
    }
    if len > used {
        heap.zero(heap.top, len - used);
    }
    Some(len)
}

/// Zero free blocks (but for their links) and uncarved slab tails, and punch
/// or zero free runs' tails directly in BACKING so freed bytes are never copied
/// into an image.
pub(super) fn scrub(heap: &mut Heap<'_>, backing: BorrowedFd<'_>) {
    for class in 0..CLASSES {
        let size = class_size(class);
        let mut at = heap.free[class];
        while at != 0 {
            heap.zero(at + 8, size - 8);
            at = heap.word(at);
        }
        if heap.cursor[class] < heap.end[class] {
            heap.zero(heap.cursor[class], heap.end[class] - heap.cursor[class]);
        }
    }
    for b in 0..BINS {
        let mut at = heap.runs[b];
        while at != 0 {
            let run = heap.run(at);
            heap.zero(at + RUN_HEAD, PAGE - RUN_HEAD);
            if run.pages > 1 {
                let tail_at = at + PAGE;
                let tail_len = (run.pages - 1) * PAGE;
                let released = if let Some((rel_at, rel_len)) = map::whole_os_pages(tail_at, tail_len) {
                    if rel_at > tail_at {
                        heap.zero(tail_at, rel_at - tail_at);
                    }
                    let offset = (rel_at - heap.base) as u64;
                    let punched = super::sys::punch(backing, offset, rel_len as u64).is_ok();
                    if !punched {
                        heap.zero(rel_at, rel_len);
                    }
                    let tail_end = tail_at + tail_len;
                    if rel_at + rel_len < tail_end {
                        heap.zero(rel_at + rel_len, tail_end - (rel_at + rel_len));
                    }
                    punched
                } else {
                    heap.zero(tail_at, tail_len);
                    false
                };
                heap.set_run(at, Run { released, ..run });
            }
            at = run.next;
        }
    }
}

/// Copy the data extents of FROM's first LEN bytes to the same offsets
/// of TO, and make TO LEN bytes long: its holes stay holes.
pub(super) fn copy_extents(from: BorrowedFd<'_>, to: BorrowedFd<'_>, len: usize) -> std::io::Result<()> {
    let len = len as u64;
    let mut at = 0u64;
    while at < len {
        let data = match rustix::fs::seek(from, rustix::fs::SeekFrom::Data(at)) {
            Ok(data) => data,
            Err(rustix::io::Errno::NXIO) => break,
            Err(error) => return Err(error.into()),
        };
        if data >= len {
            break;
        }
        let end = rustix::fs::seek(from, rustix::fs::SeekFrom::Hole(data))?.min(len);
        copy_range(from, to, data, end)?;
        at = end;
    }
    // HOST(rustix::file, thread, escape): copies the builder arena's backing file into the image file the builder
    // opened through host
    Ok(rustix::fs::ftruncate(to, len)?)
}

/// Bytes START..END of FROM to the same offsets of TO: by the kernel, or
/// through a buffer of this module's where it cannot copy between them.
/// The caller holds the allocator's lock, so nothing here may allocate.
fn copy_range(from: BorrowedFd<'_>, to: BorrowedFd<'_>, start: u64, end: u64) -> std::io::Result<()> {
    static BUFFER: std::sync::Mutex<[u8; 1 << 20]> = std::sync::Mutex::new([0; 1 << 20]);
    let ended = || std::io::Error::other("the backing file ended early");
    let mut at = start;
    while at < end {
        let (mut input, mut output) = (at, at);
        let want = usize::try_from(end - at).unwrap_or(usize::MAX);
        match super::sys::copy_file_range(from, &mut input, to, &mut output, want) {
            Ok(0) => return Err(ended()),
            Ok(n) => {
                at += n as u64;
                continue;
            }
            Err(rustix::io::Errno::XDEV | rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS | rustix::io::Errno::OPNOTSUPP) => {}
            Err(error) => return Err(error.into()),
        }
        let mut buffer = BUFFER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let want = buffer.len().min(want);
        // HOST(pure): reads an image or arena file, a regular file
        let read = rustix::io::pread(from, &mut buffer[..want], at)?;
        if read == 0 {
            return Err(ended());
        }
        let mut done = 0;
        while done < read {
            // HOST(thread, escape): writes the image file, in a world capture, which consumes its VM: no turn follows
            done += rustix::io::pwrite(to, &buffer[done..read], at + done as u64)?;
        }
        at += read as u64;
    }
    Ok(())
}

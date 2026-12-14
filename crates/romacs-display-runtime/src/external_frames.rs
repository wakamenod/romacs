//! Pictures other processes paint for Romacs surfaces, on the display side.
//!
//! A stream is a socket to one peer: the browser helper's frame socket, or
//! one Lisp connected (`romacs-surface-connect-stream`). Each attached
//! stream has its own import thread, whose hello offers two classes and
//! which reads whichever the peer sends:
//!
//! - `browser-frames` ([`romacs_browser_proto::FRAME_CLASS`]): the
//!   helper's accelerated paints of a page, as DMA-BUF planes, its popup
//!   widgets and their hides.
//! - `surface-frames` ([`romacs_record::surface`]): pictures in shared
//!   memory regions the peer maps, or in DMA-BUFs.
//!
//! A peer's hello that shares neither class ends the thread; records of
//! another class or kind are passed over. A paint names its producer (a
//! page, a view); Lisp binds a (stream, producer) to a surface
//! ([`Shared::bind`]), and a paint of a producer bound to nothing is
//! dropped. Every paint is acked in its own class, dropped or not, once
//! the GPU is done with its pixels: the producer may then reuse its
//! buffer. One the GPU does not finish in time is not acked, and its
//! stream ends; however a stream ends, its socket is shut.
//!
//! A producer's texture is written in place, and replaced only when its
//! size or format changes: the new one goes to the render thread through
//! the mailbox, which installs it as the surface. Every copy wakes the
//! render thread, which never waits on the GPU for a frame. The VM never
//! sees one.
//!
//! A page's popup widget comes as paints of its own, at its place in the
//! view, acked the same way, and a hide when it closes: [`popup`] draws it
//! over the page's texture and keeps the view under it, so a hide shows
//! the page again at once.

mod importer;
mod popup;
mod reader;
mod regions;
mod shared;
#[cfg(target_os = "macos")]
mod staging;

pub(crate) use shared::{Binding, Gpu, Install, Key, Shared, StreamId};
#[cfg(all(test, target_os = "linux"))]
use shared::lock;

use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use romacs_browser_proto::{FRAME_CLASS, frame};
use romacs_record::surface::{self, SURFACE_CLASS};
use romacs_display_protocol::SurfaceStreamEnd;

use importer::Importer;
use reader::Event;

/// The paints every import thread copied into a producer's texture, and
/// those it dropped, since the process started.
static IMPORTED: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// The paints imported and dropped so far, (IMPORTED DROPPED), from any
/// thread: sampled twice they give the paints per second.
pub fn paint_counts() -> (u64, u64) { (IMPORTED.load(Ordering::Relaxed), DROPPED.load(Ordering::Relaxed)) }

/// The stream the tests' peers paint on, and their producer KEY.
#[cfg(all(any(test, feature = "browser-testing"), target_os = "linux"))]
const STREAM: StreamId = StreamId(1);
#[cfg(all(any(test, feature = "browser-testing"), target_os = "linux"))]
fn key(producer: u64) -> Key { Key { stream: STREAM, producer } }

/// The ack a paint gets, in its class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ack {
    /// A `browser-frames` paint of (page, seq).
    Browser(u64, u64),
    /// A `surface-frames` paint of (producer, seq).
    Surface(u64, u64),
    /// A `browser-frames` rectangle of (page, seq) that could not be
    /// placed: the helper is asked for the whole view first.
    Whole(u64, u64),
}

impl Ack {
    /// The ack's records, numbered from SEQ of this side's records on.
    fn encode(self, seq: &mut u64, out: &mut Vec<u8>) {
        *seq += 1;
        match self {
            Ack::Browser(page, painted) => romacs_record::record::encode(*seq, FRAME_CLASS, frame::ACK, &frame::ack(page, painted), out),
            Ack::Whole(page, painted) => {
                romacs_record::record::encode(*seq, FRAME_CLASS, frame::WHOLE, &romacs_browser_proto::shm::whole(page), out);
                *seq += 1;
                romacs_record::record::encode(*seq, FRAME_CLASS, frame::ACK, &frame::ack(page, painted), out);
            }
            Ack::Surface(producer, painted) => romacs_record::record::encode(*seq, SURFACE_CLASS, surface::ACK, &surface::ack(producer, painted), out),
        }
    }
}

/// Read stream ID's paints from STREAM, copy them as SHARED binds their
/// producers, and ack each, until the stream ends, breaks, carries what
/// cannot be read, or the GPU does not finish a paint in time. WAKE is
/// called after each copy, for the render thread. However it ends, the
/// socket is shut: the render thread holds a duplicate of it, and the
/// peer must hear the end at once. How it ended.
pub(crate) fn run(id: StreamId, stream: &UnixStream, shared: Arc<Shared>, wake: impl Fn()) -> SurfaceStreamEnd {
    let end = serve(id, stream, shared, wake);
    let _ = stream.shutdown(std::net::Shutdown::Both);
    end
}

fn serve(id: StreamId, stream: &UnixStream, shared: Arc<Shared>, wake: impl Fn()) -> SurfaceStreamEnd {
    let mut hello = Vec::new();
    romacs_record::Hello { epoch: 0, pid: std::process::id(), classes: reader::classes() }.record().encode_into(&mut hello);
    if let Err(error) = romacs_record::channel::send_all(stream, &hello, &[]) {
        return reader::end_of(&error);
    }
    let mut reader = reader::Reader::new(stream);
    let mut importer = Importer::new(id, shared, wake);
    let mut seq = 0;
    while let Some(event) = reader.next() {
        // Each paint's descriptors close before its ack.
        let ack = match importer.handle(event) {
            Ok(Some(ack)) => ack,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(stream = id.0, %error, "external frame stream ended");
                return SurfaceStreamEnd::Error;
            }
        };
        let mut bytes = Vec::new();
        ack.encode(&mut seq, &mut bytes);
        if let Err(error) = romacs_record::channel::send_all(stream, &bytes, &[]) {
            return reader::end_of(&error);
        }
    }
    if reader.closed() { SurfaceStreamEnd::Closed } else { SurfaceStreamEnd::Error }
}

/// Count PRODUCER's paint SEQ as RESULT says: imported when delivered,
/// else dropped.
fn count(producer: u64, seq: u64, result: Result<bool, String>) {
    match result {
        Ok(true) => { IMPORTED.fetch_add(1, Ordering::Relaxed); }
        Ok(false) => { DROPPED.fetch_add(1, Ordering::Relaxed); }
        Err(error) => {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(producer, seq, %error, "external paint dropped");
        }
    }
}

/// What an import thread does with EVENT, read by [`run`]'s loop: the ack
/// to send, if it is a paint.
fn ack_of(event: &Event) -> Option<Ack> {
    match event {
        Event::Paint(paint, _) => Some(Ack::Browser(paint.page, paint.seq)),
        Event::Popup(popup, _) => Some(Ack::Browser(popup.paint.page, popup.paint.seq)),
        Event::ShmView(view) => Some(Ack::Browser(view.paint.producer, view.paint.seq)),
        Event::ShmPopup(popup) => Some(Ack::Browser(popup.paint.producer, popup.paint.seq)),
        Event::Shm(paint) => Some(Ack::Surface(paint.producer, paint.seq)),
        Event::Dmabuf(paint, _) => Some(Ack::Surface(paint.producer, paint.seq)),
        Event::Invalid(id, _) => id.map(|(producer, seq)| Ack::Surface(producer, seq)),
        Event::Hide(_) | Event::Map(..) | Event::Unmap(_) => None,
    }
}

// These tests import DMA-BUFs: Linux's.
#[cfg(all(test, target_os = "linux"))]
mod tests;
#[cfg(test)]
mod shm_tests;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod helper_tests;
#[cfg(all(any(test, feature = "browser-testing"), target_os = "linux"))]
pub mod testing;

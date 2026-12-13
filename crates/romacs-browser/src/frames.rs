//! The frame socket: each accelerated paint goes to the display runtime,
//! its DMA-BUF planes' descriptors beside the record, and the helper waits
//! for the paint's ack, [`ACK_BOUND`] at most, before it gives CEF its
//! buffer back. A popup widget's paint goes the same way, at its place in
//! the view; its close goes unanswered. Where CEF paints into memory
//! (macOS), each paint is copied into one shared region instead, the
//! view's damaged rectangle or the popup whole ([`shm`]).
//!
//! The helper sends its hello when the socket is adopted and reads the
//! display's whenever it arrives, so a display that attaches late delays
//! no start. A paint not acked in time is dropped and counted, and CEF goes
//! on: an ack that comes later is passed over. A socket that fails, or
//! takes longer than the bound to send on, is closed for good, since a
//! record cut short leaves the stream unreadable; every later paint is
//! dropped.

use std::io::{self, Read};
use std::os::fd::BorrowedFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use romacs_browser_proto::{FRAME_CLASS, frame, frame_class};
use romacs_record::{Decoder, Hello, Record};

#[cfg(target_os = "macos")]
mod shm;

/// How long a paint waits for its ack.
pub const ACK_BOUND: Duration = Duration::from_millis(50);

/// What became of the paints so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub sent: u64,
    pub acked: u64,
    pub dropped: u64,
}

/// What became of one paint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Acked,
    Dropped,
    /// Dropped, and the socket closed with it, for this reason; every later
    /// paint is [`Outcome::Dropped`].
    Closed(String),
}

/// The helper's end of the frame socket.
pub struct Frames {
    stream: UnixStream,
    decoder: Decoder,
    seq: u64,
    closed: bool,
    pub counts: Counts,
    /// Pages the display asked for whole ([`frame::WHOLE`]), or one of
    /// whose rectangles was never sent.
    whole: std::collections::HashSet<u64>,
    /// The region shared-memory paints are copied into, once mapped.
    #[cfg(target_os = "macos")]
    region: Option<romacs_record::RegionWriter>,
    /// Shared-memory paints sent and not acked in time, by sequence
    /// number: the display may still be copying their spans.
    #[cfg(target_os = "macos")]
    held: std::collections::VecDeque<(u64, romacs_record::Span)>,
    /// Whether a paint that could never fit the region was reported.
    #[cfg(target_os = "macos")]
    reported: bool,
}

/// What became of one record sent and waited for.
enum Sent {
    Acked,
    /// Sent, as the last sequence number, its ack not come in time.
    Late,
    /// Not sent: the socket is closed.
    Unsent,
    /// The socket failed for this reason, and is closed.
    Failed(String),
}

impl Sent {
    fn outcome(self) -> Outcome {
        match self {
            Sent::Acked => Outcome::Acked,
            Sent::Late | Sent::Unsent => Outcome::Dropped,
            Sent::Failed(reason) => Outcome::Closed(reason),
        }
    }
}

impl Frames {
    /// Adopt STREAM, sending the helper's hello on it.
    ///
    /// # Errors
    /// The hello cannot be sent.
    pub fn new(stream: UnixStream) -> io::Result<Self> {
        let mut bytes = Vec::new();
        #[cfg(target_os = "linux")]
        let classes = vec![frame_class()];
        // Paints go in a shared-memory region, mapped on the surface class.
        #[cfg(target_os = "macos")]
        let classes = vec![frame_class(), romacs_record::surface::surface_class()];
        Hello { epoch: 0, pid: std::process::id(), classes }.record().encode_into(&mut bytes);
        romacs_record::channel::send_all(&stream, &bytes, &[])?;
        Ok(Self {
            stream,
            decoder: Decoder::default(),
            seq: 0,
            closed: false,
            counts: Counts::default(),
            whole: std::collections::HashSet::new(),
            #[cfg(target_os = "macos")]
            region: None,
            #[cfg(target_os = "macos")]
            held: std::collections::VecDeque::new(),
            #[cfg(target_os = "macos")]
            reported: false,
        })
    }

    /// Send PAINT, numbered here, with FDS, its planes' descriptors, which
    /// stay the caller's; and wait for its ack.
    pub fn paint(&mut self, mut paint: frame::Paint, fds: &[BorrowedFd<'_>]) -> Outcome {
        self.exchange(paint.page, fds, |seq| {
            paint.seq = seq;
            (frame::PAINT, paint.encode())
        })
    }

    /// Send POPUP, a paint of its page's popup widget, as [`Frames::paint`]
    /// sends a page's.
    pub fn popup(&mut self, mut popup: frame::PopupPaint, fds: &[BorrowedFd<'_>]) -> Outcome {
        self.exchange(popup.paint.page, fds, |seq| {
            popup.paint.seq = seq;
            (frame::POPUP_PAINT, popup.encode())
        })
    }

    /// Say PAGE's popup widget closed. Nothing answers it, and it is no
    /// paint: the counts stay. The reason when this closed the socket.
    pub fn hide_popup(&mut self, page: u64) -> Option<String> {
        if self.closed {
            return None;
        }
        self.seq += 1;
        let deadline = Instant::now() + ACK_BOUND;
        let reason = self.send(self.seq, frame::POPUP_HIDE, &frame::hide(page), &[], deadline).err()?;
        self.close();
        Some(reason)
    }

    /// Number a record of PAGE's paint, made by RECORD from its sequence
    /// number as (kind, payload); send it with FDS and wait for its ack.
    fn exchange(&mut self, page: u64, fds: &[BorrowedFd<'_>], record: impl FnOnce(u64) -> (u16, Vec<u8>)) -> Outcome {
        self.send_and_wait(page, fds, record).outcome()
    }

    /// [`Frames::exchange`], saying whether a paint not acked was sent.
    fn send_and_wait(&mut self, page: u64, fds: &[BorrowedFd<'_>], record: impl FnOnce(u64) -> (u16, Vec<u8>)) -> Sent {
        if self.closed {
            self.counts.dropped += 1;
            return Sent::Unsent;
        }
        let deadline = Instant::now() + ACK_BOUND;
        self.seq += 1;
        let (seq, (kind, payload)) = (self.seq, record(self.seq));
        let result = self.send(seq, kind, &payload, fds, deadline).and_then(|()| {
            self.counts.sent += 1;
            self.wait(page, seq, deadline)
        });
        match result {
            Ok(true) => {
                self.counts.acked += 1;
                Sent::Acked
            }
            Ok(false) => {
                self.counts.dropped += 1;
                Sent::Late
            }
            Err(reason) => {
                self.counts.dropped += 1;
                self.close();
                Sent::Failed(reason)
            }
        }
    }

    /// Whether PAGE's next paint must be its whole view, which it is
    /// asked once: the display asked for it, or a rectangle may not have
    /// landed.
    pub fn take_whole(&mut self, page: u64) -> bool { self.whole.remove(&page) }

    /// Whether PAGE's next paint must be its whole view.
    #[must_use]
    pub fn wants_whole(&self, page: u64) -> bool { self.whole.contains(&page) }

    /// Close the socket for good; the display sees its end now, not when
    /// the helper exits.
    fn close(&mut self) {
        self.closed = true;
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    fn send(&self, seq: u64, kind: u16, payload: &[u8], fds: &[BorrowedFd<'_>], deadline: Instant) -> Result<(), String> {
        self.send_in(FRAME_CLASS, seq, kind, payload, fds, deadline)
    }

    fn send_in(&self, class: u16, seq: u64, kind: u16, payload: &[u8], fds: &[BorrowedFd<'_>], deadline: Instant) -> Result<(), String> {
        let mut bytes = Vec::new();
        romacs_record::record::encode(seq, class, kind, payload, &mut bytes);
        let left = remaining(deadline).ok_or("no time left to send a record")?;
        self.stream.set_write_timeout(Some(left)).map_err(|error| error.to_string())?;
        romacs_record::channel::send_all(&self.stream, &bytes, fds).map_err(|error| format!("sending a record: {error}"))
    }

    /// Whether PAGE's paint SEQ was acked before DEADLINE. A page the
    /// display asks for whole meanwhile is noted.
    fn wait(&mut self, page: u64, seq: u64, deadline: Instant) -> Result<bool, String> {
        self.read_until(deadline, |_, record| answers(record, page, seq))
    }

    /// Read the display's records until DONE says one is what was waited
    /// for, or DEADLINE passes: whether it came. A page the display asks
    /// for whole meanwhile is noted, and a late ack frees the spans of the
    /// paints it answers.
    fn read_until(&mut self, deadline: Instant, mut done: impl FnMut(&Self, &Record) -> Result<bool, String>) -> Result<bool, String> {
        let mut buffer = [0u8; 4096];
        loop {
            while let Some(record) = self.decoder.pop().map_err(|error| format!("the display's records: {error}"))? {
                #[cfg(target_os = "macos")]
                self.release_answered(&record);
                if record.class == FRAME_CLASS && record.kind == frame::WHOLE {
                    self.whole.extend(romacs_browser_proto::shm::read_whole(&record.payload));
                } else if done(self, &record)? {
                    return Ok(true);
                }
            }
            let Some(left) = remaining(deadline) else { return Ok(false) };
            self.stream.set_read_timeout(Some(left)).map_err(|error| error.to_string())?;
            match self.stream.read(&mut buffer) {
                Ok(0) => return Err("the display closed the frame socket".into()),
                Ok(count) => self.decoder.push(&buffer[..count]),
                Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => return Ok(false),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(format!("reading the frame socket: {error}")),
            }
        }
    }

}

/// Whether RECORD acks PAGE's paint SEQ. The display's hello must agree on
/// the frame class; anything else, a late ack among it, is passed over.
fn answers(record: &Record, page: u64, seq: u64) -> Result<bool, String> {
    if record.class == FRAME_CLASS {
        let acked = record.kind == frame::ACK && frame::read_ack(&record.payload).is_ok_and(|ack| ack == (page, seq));
        return Ok(acked);
    }
    if let Ok(hello) = Hello::read(record) {
        romacs_record::hello::agree(&frame_class(), &hello.classes).version()?;
    }
    Ok(false)
}

fn remaining(deadline: Instant) -> Option<Duration> {
    Some(deadline.saturating_duration_since(Instant::now())).filter(|left| !left.is_zero())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::{AsFd, OwnedFd};

    fn paint(page: u64) -> frame::Paint {
        frame::Paint { page, seq: 0, width: 4, height: 2, format: 0x3432_5241, modifier: 7, planes: vec![frame::Plane { stride: 16, offset: 0, size: 32 }] }
    }

    /// The display's end: greeted, and its decoder.
    pub(super) fn display(stream: &UnixStream) -> Decoder {
        let mut bytes = Vec::new();
        Hello { epoch: 0, pid: 1, classes: vec![frame_class()] }.record().encode_into(&mut bytes);
        (&*stream).write_all(&bytes).expect("hello");
        Decoder::default()
    }

    /// The display's next record, and the descriptors that came with it.
    pub(super) fn next(stream: &UnixStream, decoder: &mut Decoder) -> (Record, Vec<OwnedFd>) {
        let (mut buffer, mut fds) = ([0u8; 4096], Vec::new());
        loop {
            if let Some(record) = decoder.pop().expect("decode") {
                return (record, fds);
            }
            let count = romacs_record::channel::receive(stream, &mut buffer, &mut fds).expect("receive");
            assert_ne!(count, 0, "the helper closed");
            decoder.push(&buffer[..count]);
        }
    }

    pub(super) fn ack(stream: &UnixStream, page: u64, seq: u64) {
        let mut bytes = Vec::new();
        romacs_record::record::encode(seq, FRAME_CLASS, frame::ACK, &frame::ack(page, seq), &mut bytes);
        (&*stream).write_all(&bytes).expect("ack");
    }

    #[test]
    fn an_acked_paint_crosses_with_its_descriptors() {
        let (helper, theirs) = UnixStream::pair().expect("pair");
        let mut decoder = display(&theirs);
        let mut frames = Frames::new(helper).expect("frames");
        let display = std::thread::spawn(move || {
            // The hello and the paint may come in one receive.
            let (hello, early) = next(&theirs, &mut decoder);
            assert!(Hello::read(&hello).is_ok());
            let (record, fds) = next(&theirs, &mut decoder);
            let got = frame::Paint::decode(&record.payload).expect("paint");
            ack(&theirs, got.page, got.seq + 10);
            ack(&theirs, got.page, got.seq);
            (got, early.len() + fds.len())
        });
        let plane = std::fs::File::open("/dev/null").expect("a descriptor");
        assert_eq!(frames.paint(paint(3), &[plane.as_fd()]), Outcome::Acked);
        let (got, fds) = display.join().expect("display");
        assert_eq!((got.page, got.seq, got.modifier, fds), (3, 1, 7, 1));
        assert_eq!(frames.counts, Counts { sent: 1, acked: 1, dropped: 0 });
    }

    #[test]
    fn a_popup_paint_is_acked_as_a_paint_and_a_hide_goes_unanswered() {
        let (helper, theirs) = UnixStream::pair().expect("pair");
        let mut decoder = display(&theirs);
        let mut frames = Frames::new(helper).expect("frames");
        let display = std::thread::spawn(move || {
            let mut fds = next(&theirs, &mut decoder).1.len();
            let (record, more) = next(&theirs, &mut decoder);
            assert_eq!(record.kind, frame::POPUP_PAINT);
            let got = frame::PopupPaint::decode(&record.payload).expect("popup");
            ack(&theirs, got.paint.page, got.paint.seq);
            let (hide, _) = next(&theirs, &mut decoder);
            assert_eq!((hide.kind, frame::read_hide(&hide.payload)), (frame::POPUP_HIDE, Ok(5)));
            fds += more.len();
            (got, fds)
        });
        let plane = std::fs::File::open("/dev/null").expect("a descriptor");
        let popup = frame::PopupPaint { x: -4, y: 30, paint: paint(5) };
        assert_eq!(frames.popup(popup, &[plane.as_fd()]), Outcome::Acked);
        assert_eq!(frames.hide_popup(5), None);
        let (got, fds) = display.join().expect("display");
        assert_eq!((got.x, got.y, got.paint.page, got.paint.seq, fds), (-4, 30, 5, 1, 1));
        assert_eq!(frames.counts, Counts { sent: 1, acked: 1, dropped: 0 }, "a hide is no paint");
    }

    #[test]
    fn a_hide_on_a_broken_socket_closes_it_once() {
        let (helper, theirs) = UnixStream::pair().expect("pair");
        let mut frames = Frames::new(helper).expect("frames");
        drop(theirs);
        assert!(frames.hide_popup(1).is_some());
        assert_eq!(frames.hide_popup(1), None);
        assert_eq!(frames.paint(paint(1), &[]), Outcome::Dropped);
    }

    #[test]
    fn an_unacked_paint_is_dropped_within_the_bound_and_a_late_ack_passed_over() {
        let (helper, theirs) = UnixStream::pair().expect("pair");
        let _decoder = display(&theirs);
        let mut frames = Frames::new(helper).expect("frames");
        let start = Instant::now();
        assert_eq!(frames.paint(paint(1), &[]), Outcome::Dropped);
        assert!(start.elapsed() < ACK_BOUND * 4, "{:?}", start.elapsed());
        ack(&theirs, 1, 1);
        ack(&theirs, 1, 2);
        assert_eq!(frames.paint(paint(1), &[]), Outcome::Acked);
        assert_eq!(frames.counts, Counts { sent: 2, acked: 1, dropped: 1 });
    }

    #[test]
    fn a_closed_display_closes_the_socket_for_good() {
        let (helper, theirs) = UnixStream::pair().expect("pair");
        let mut frames = Frames::new(helper).expect("frames");
        drop(theirs);
        assert!(matches!(frames.paint(paint(1), &[]), Outcome::Closed(_)));
        assert_eq!(frames.paint(paint(1), &[]), Outcome::Dropped);
        assert_eq!(frames.counts.dropped, 2);
    }

    #[test]
    fn a_display_without_the_frame_class_closes_the_socket() {
        let (helper, theirs) = UnixStream::pair().expect("pair");
        let mut bytes = Vec::new();
        Hello { epoch: 0, pid: 1, classes: vec![] }.record().encode_into(&mut bytes);
        (&theirs).write_all(&bytes).expect("hello");
        let mut frames = Frames::new(helper).expect("frames");
        let Outcome::Closed(reason) = frames.paint(paint(1), &[]) else { panic!("not closed") };
        assert!(reason.contains("browser-frames"), "{reason}");
        theirs.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
        let mut rest = Vec::new();
        (&theirs).read_to_end(&mut rest).expect("the display reads its end at once");
    }
}

use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use romacs_browser_proto::shm::ShmView;
use romacs_browser_proto::{FRAME_CLASS, frame};
use romacs_record::{Decoder, RegionReader};

use super::super::tests::{ack, display, next};
use super::super::{Frames, Outcome};
use super::{BAND, band_rows};

/// The display's next view rectangle, and the descriptors that came
/// before it.
fn next_view(theirs: &UnixStream, decoder: &mut Decoder, fds: &mut Vec<OwnedFd>) -> ShmView {
    loop {
        let (record, more) = next(theirs, decoder);
        fds.extend(more);
        if record.class == FRAME_CLASS && record.kind == frame::SHM_VIEW {
            return ShmView::decode(&record.payload).expect("a view");
        }
    }
}

/// A view's rectangle crosses as its rows, gathered into the region;
/// a WHOLE before its ack asks for the whole view next, once.
#[test]
fn a_rectangle_crosses_in_the_region_and_a_whole_is_noted() {
    let (helper, theirs) = UnixStream::pair().expect("pair");
    let mut decoder = display(&theirs);
    let mut frames = Frames::new(helper).expect("frames");
    let display = std::thread::spawn(move || {
        let mut fds = Vec::new();
        let view = next_view(&theirs, &mut decoder, &mut fds);
        let region = RegionReader::open(fds[0].as_fd()).expect("the region");
        let pixels = region.copy(view.paint.span().expect("a span")).expect("the pixels");
        let mut bytes = Vec::new();
        romacs_record::record::encode(1, FRAME_CLASS, frame::WHOLE, &romacs_browser_proto::shm::whole(4), &mut bytes);
        (&theirs).write_all(&bytes).expect("whole");
        ack(&theirs, 4, view.paint.seq);
        (view, pixels)
    });
    // A 3 x 2 view, each pixel's bytes its index: the rectangle is its
    // right two pixels of the bottom row.
    let pixels: Vec<u8> = (0..6u8).flat_map(|i| [i; 4]).collect();
    assert_eq!(frames.shm_view(4, (3, 2), (1, 1, 2, 1), &pixels), Outcome::Acked);
    let (view, got) = display.join().expect("display");
    assert_eq!((view.x, view.y, view.view, view.paint.width, view.paint.height, view.paint.stride), (1, 1, (3, 2), 2, 1, 8));
    assert_eq!(got, [4, 4, 4, 4, 5, 5, 5, 5]);
    assert!(frames.wants_whole(4) && frames.take_whole(4), "the display asked for the whole view");
    assert!(!frames.take_whole(4), "once");
}

/// A rectangle whose ack is late keeps its span until the ack comes, and
/// asks for no whole view: it lands when the display gets to it.
#[test]
fn a_late_ack_holds_its_span_and_costs_no_whole_view() {
    let (helper, theirs) = UnixStream::pair().expect("pair");
    let mut decoder = display(&theirs);
    let mut frames = Frames::new(helper).expect("frames");
    let pixels = vec![7u8; 4 * 4 * 4];
    assert_eq!(frames.shm_view(2, (4, 4), (0, 0, 4, 4), &pixels), Outcome::Dropped, "not acked in time");
    let late = next_view(&theirs, &mut decoder, &mut Vec::new());
    assert_eq!(frames.held.len(), 1, "the late paint's span is held");
    assert_eq!(frames.region.as_ref().map(romacs_record::RegionWriter::live), Some(1));
    assert!(!frames.wants_whole(2));
    // The display answers the late paint, then the next.
    let display = std::thread::spawn(move || {
        ack(&theirs, 2, late.paint.seq);
        let next = next_view(&theirs, &mut decoder, &mut Vec::new());
        ack(&theirs, 2, next.paint.seq);
        (next, theirs)
    });
    assert_eq!(frames.shm_view(2, (4, 4), (1, 1, 2, 2), &pixels), Outcome::Acked);
    let (next, _theirs) = display.join().expect("display");
    assert_ne!(next.paint.offset, late.paint.offset, "the late span was not written over while held");
    assert!(frames.held.is_empty());
    assert_eq!(frames.region.as_ref().map(romacs_record::RegionWriter::live), Some(0));
}

/// A view larger than a band crosses in bands, top to bottom, each acked.
#[test]
fn a_large_view_crosses_in_bands() {
    let (width, height) = (4096u32, 2100u32);
    let rows = band_rows(width);
    assert!(u64::from(width) * 4 * u64::from(height) > BAND, "the view is larger than a band");
    let (helper, theirs) = UnixStream::pair().expect("pair");
    let mut decoder = display(&theirs);
    let mut frames = Frames::new(helper).expect("frames");
    theirs.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
    let display = std::thread::spawn(move || {
        let mut bands = Vec::new();
        let mut fds = Vec::new();
        while bands.iter().map(|(_, h)| h).sum::<u32>() < height {
            let view = next_view(&theirs, &mut decoder, &mut fds);
            ack(&theirs, 3, view.paint.seq);
            bands.push((view.y, view.paint.height));
        }
        bands
    });
    let pixels = vec![0u8; (width * height * 4) as usize];
    assert_eq!(frames.shm_view(3, (width, height), (0, 0, width, height), &pixels), Outcome::Acked);
    let bands = display.join().expect("display");
    let rows = u32::try_from(rows).expect("rows");
    assert_eq!(bands, [(0, rows), (rows, height - rows)]);
    assert!(!frames.wants_whole(3));
}

#[test]
fn a_band_holds_at_least_a_row() {
    assert_eq!(band_rows(4096), usize::try_from(BAND / (4096 * 4)).expect("rows"));
    assert_eq!(band_rows(u32::MAX), 1);
}

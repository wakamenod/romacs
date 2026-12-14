//! macOS: paints that cross in the one shared region
//! ([`romacs_browser_proto::shm`]).
//!
//! A view's rectangle crosses in bands of at most [`BAND`] bytes, a record
//! each, so a view larger than the region still shows: the display puts
//! each band in place as it comes. A paint whose ack is late keeps its
//! span until the ack of it or of a later paint comes (the display reads
//! and answers in order), so no later paint writes over rows the display
//! may still be copying; when such spans fill the region, a paint waits
//! for them, [`ACK_BOUND`] at most. A rectangle that could not be sent asks
//! for the whole view next; one sent lands when its ack comes, late or
//! not, so a late ack costs no whole view. A picture that could never fit
//! the region is reported once and not shown.

use std::time::Instant;

use romacs_browser_proto::shm::{ShmPopup, ShmView};
use romacs_browser_proto::{FRAME_CLASS, frame};
use romacs_record::surface::{self, PixelFormat, RegionMap, ShmPaint};
use romacs_record::{Record, Span};

use super::{ACK_BOUND, Frames, Outcome, Sent};

/// The id of the one region shared-memory paints go in.
const REGION: u64 = 1;

/// The most bytes one record's picture takes: half the region, so a band
/// whose ack is late leaves room for the next.
const BAND: u64 = surface::MAX_REGION / 2;

impl Frames {
    /// Send the rectangle RECT (x, y, width, height) of PAGE's VIEW
    /// (width, height), whose BGRA pixels CEF gives as PIXELS, a row of
    /// the view after another, in bands; wait for each band's ack.
    pub fn shm_view(&mut self, page: u64, view: (u32, u32), rect: (u32, u32, u32, u32), pixels: &[u8]) -> Outcome {
        let (x, y, width, _) = rect;
        let whole = (x, y, width, rect.3) == (0, 0, view.0, view.1);
        let Some(rows) = rows_of(pixels, view.0, rect) else {
            self.counts.dropped += 1;
            return Outcome::Dropped;
        };
        let band = band_rows(width);
        let mut outcome = Outcome::Acked;
        for (top, rows) in (y..).step_by(band).zip(rows.chunks(band)) {
            let height = u32::try_from(rows.len()).unwrap_or(u32::MAX);
            let sent = self.shm(page, rows, (width, height), |paint| (frame::SHM_VIEW, ShmView { x, y: top, view, starts: whole && top == 0, paint }.encode()));
            let stop = matches!(sent, Sent::Unsent | Sent::Failed(_));
            if matches!(sent, Sent::Unsent) {
                self.whole.insert(page);
            }
            if outcome == Outcome::Acked {
                outcome = sent.outcome();
            }
            if stop {
                break;
            }
        }
        outcome
    }

    /// Send PAGE's popup widget whole, SIZE (width, height) BGRA PIXELS,
    /// at ORIGIN in its view, and wait for its ack.
    pub fn shm_popup(&mut self, page: u64, origin: (i32, i32), size: (u32, u32), pixels: &[u8]) -> Outcome {
        let Some(rows) = rows_of(pixels, size.0, (0, 0, size.0, size.1)) else {
            self.counts.dropped += 1;
            return Outcome::Dropped;
        };
        self.shm(page, &rows, size, |paint| (frame::SHM_POPUP, ShmPopup { x: origin.0, y: origin.1, paint }.encode())).outcome()
    }

    /// Copy ROWS, a SIZE (width, height) BGRA picture of PAGE, into the
    /// region, mapped at the first paint, and send the record RECORD makes
    /// of it; wait for its ack. A late ack keeps its span held.
    fn shm(&mut self, page: u64, rows: &[&[u8]], (width, height): (u32, u32), record: impl FnOnce(ShmPaint) -> (u16, Vec<u8>)) -> Sent {
        if self.closed {
            self.counts.dropped += 1;
            return Sent::Unsent;
        }
        let span = match self.map_region().and_then(|()| self.room(rows)) {
            Ok(Some(span)) => span,
            Ok(None) => {
                self.counts.dropped += 1;
                return Sent::Unsent;
            }
            Err(reason) => {
                self.counts.dropped += 1;
                self.close();
                return Sent::Failed(reason);
            }
        };
        let paint = ShmPaint { producer: page, seq: 0, region: REGION, offset: span.offset, width, height, stride: width * 4, format: PixelFormat::Bgra8Srgb };
        let sent = self.send_and_wait(page, &[], |seq| record(ShmPaint { seq, ..paint }));
        if matches!(sent, Sent::Late) {
            self.held.push_back((self.seq, span));
        } else if let Some(region) = self.region.as_mut() {
            let _ = region.release(span);
        }
        sent
    }

    /// ROWS copied into the region: their span, or None when there is no
    /// room, after waiting for the held spans' acks while they fill it. A
    /// picture larger than the region is reported once.
    fn room(&mut self, rows: &[&[u8]]) -> Result<Option<Span>, String> {
        let Some(region) = self.region.as_mut() else { return Ok(None) };
        if let Some(span) = region.put_parts(rows) {
            return Ok(Some(span));
        }
        let bytes: u64 = rows.iter().map(|row| row.len() as u64).sum();
        if bytes > surface::MAX_REGION {
            if !std::mem::replace(&mut self.reported, true) {
                eprintln!("frames: a picture of {bytes} bytes cannot fit the {} byte paint region; it is not shown", surface::MAX_REGION);
            }
            return Ok(None);
        }
        if self.held.is_empty() || !self.read_until(Instant::now() + ACK_BOUND, |frames, _| Ok(frames.held.is_empty()))? {
            return Ok(None);
        }
        Ok(self.region.as_mut().and_then(|region| region.put_parts(rows)))
    }

    /// Free the held spans RECORD answers, when it is an ack: the display
    /// is done with every paint up to the one it acks.
    pub(super) fn release_answered(&mut self, record: &Record) {
        if self.held.is_empty() || record.class != FRAME_CLASS || record.kind != frame::ACK {
            return;
        }
        let Ok((_, acked)) = frame::read_ack(&record.payload) else { return };
        while let Some(&(seq, span)) = self.held.front()
            && seq <= acked
        {
            self.held.pop_front();
            if let Some(region) = self.region.as_mut() {
                let _ = region.release(span);
            }
        }
    }

    /// Make and map the paint region, unless it is.
    fn map_region(&mut self) -> Result<(), String> {
        if self.region.is_some() {
            return Ok(());
        }
        let region = romacs_record::RegionWriter::create(usize::try_from(surface::MAX_REGION).unwrap_or(usize::MAX))
            .map_err(|error| format!("the paint region: {error}"))?;
        self.seq += 1;
        let map = RegionMap { region: REGION, size: surface::MAX_REGION }.encode();
        self.send_in(surface::SURFACE_CLASS, self.seq, surface::REGION_MAP, &map, &[region.fd()], Instant::now() + ACK_BOUND)?;
        self.region = Some(region);
        Ok(())
    }
}

/// How many rows of a picture WIDTH pixels wide one band holds: at
/// least one.
fn band_rows(width: u32) -> usize {
    let row = (u64::from(width) * 4).max(1);
    usize::try_from((BAND / row).max(1)).unwrap_or(usize::MAX)
}

/// The rows of a picture WIDTH pixels wide in PIXELS that RECT (x, y,
/// width, height) covers; `None` when RECT reaches past PIXELS.
fn rows_of(pixels: &[u8], width: u32, (x, y, w, h): (u32, u32, u32, u32)) -> Option<Vec<&[u8]>> {
    let (stride, left, right) = (width as usize * 4, x as usize * 4, (x as usize + w as usize) * 4);
    if right > stride {
        return None;
    }
    (y as usize..y as usize + h as usize).map(|row| pixels.get(row * stride + left..row * stride + right)).collect()
}

#[cfg(test)]
mod tests;

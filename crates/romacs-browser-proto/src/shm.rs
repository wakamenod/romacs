//! Paints that cross the frame socket as pixels in shared memory, where
//! CEF gives a page's pixels in memory rather than as DMA-BUFs (macOS).
//!
//! The helper maps one region on the `surface-frames` class
//! ([`romacs_record::surface::REGION_MAP`]) and sends each paint as the
//! damaged rectangle of the page's view, a [`ShmView`], or as its popup
//! widget whole, a [`ShmPopup`]; both are acked as paints. The display
//! keeps each view's texture, so a rectangle lands in what it holds; when
//! it holds no view of that size it drops the rectangle and asks for the
//! whole view with [`frame::WHOLE`](crate::frame::WHOLE) ahead of the ack.
//! A whole view too large for one record crosses in bands, top to bottom;
//! the first ([`ShmView::starts`]) begins a view of its size as the whole
//! one does, and the later bands land in it.

use romacs_record::surface::{ShmPaint, SurfaceError};
use romacs_record::{Error, Reader, Writer};

/// A rectangle of PAGE's view: PAINT's pixels go at X, Y in a view VIEW
/// (width, height) device pixels. PAINT's producer is the page. STARTS
/// says it is the first band of the whole view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShmView {
    pub x: u32,
    pub y: u32,
    pub view: (u32, u32),
    pub starts: bool,
    pub paint: ShmPaint,
}

impl ShmView {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Writer::default().u32(self.x).u32(self.y).u32(self.view.0).u32(self.view.1).u8(self.starts.into()).finish();
        bytes.extend(self.paint.encode());
        bytes
    }

    /// # Errors
    /// A short payload or an unknown pixel format.
    pub fn decode(payload: &[u8]) -> Result<Self, SurfaceError> {
        let mut r = Reader(payload);
        let (x, y, view, starts) = (r.u32()?, r.u32()?, (r.u32()?, r.u32()?), r.u8()? != 0);
        Ok(Self { x, y, view, starts, paint: ShmPaint::decode(r.0)? })
    }

    /// Whether the rectangle is the whole view.
    #[must_use]
    pub fn whole(&self) -> bool { (self.x, self.y, self.paint.width, self.paint.height) == (0, 0, self.view.0, self.view.1) }

    /// Whether the rectangle begins a view of its size: the whole view,
    /// or the first band of it, which spans the view's width from its top.
    #[must_use]
    pub fn begins(&self) -> bool { self.whole() || (self.starts && (self.x, self.y, self.paint.width) == (0, 0, self.view.0)) }

    /// Whether the rectangle lies inside the view.
    #[must_use]
    pub fn inside(&self) -> bool {
        let ends = |at: u32, length: u32, limit: u32| at.checked_add(length).is_some_and(|end| end <= limit);
        ends(self.x, self.paint.width, self.view.0) && ends(self.y, self.paint.height, self.view.1)
    }
}

/// PAGE's popup widget whole, PAINT, its top-left corner at X, Y device
/// pixels in the view; it may reach past the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShmPopup {
    pub x: i32,
    pub y: i32,
    pub paint: ShmPaint,
}

impl ShmPopup {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Writer::default().u32(self.x.cast_unsigned()).u32(self.y.cast_unsigned()).finish();
        bytes.extend(self.paint.encode());
        bytes
    }

    /// # Errors
    /// A short payload or an unknown pixel format.
    pub fn decode(payload: &[u8]) -> Result<Self, SurfaceError> {
        let mut r = Reader(payload);
        let (x, y) = (r.u32()?.cast_signed(), r.u32()?.cast_signed());
        Ok(Self { x, y, paint: ShmPaint::decode(r.0)? })
    }
}

/// The payload of a [`frame::WHOLE`](crate::frame::WHOLE) for PAGE.
#[must_use]
pub fn whole(page: u64) -> Vec<u8> { Writer::default().u64(page).finish() }

/// # Errors
/// The payload is shorter than a page.
pub fn read_whole(payload: &[u8]) -> Result<u64, Error> { Reader(payload).u64() }

/// The bounding box (x, y, width, height) of RECTS, clipped to a view
/// VIEW wide and high; the whole view when RECTS is empty, `None` when
/// they lie outside it.
#[must_use]
pub fn damage(rects: &[(i32, i32, i32, i32)], view: (u32, u32)) -> Option<(u32, u32, u32, u32)> {
    let limit = (i64::from(view.0), i64::from(view.1));
    if rects.is_empty() {
        return (limit.0 > 0 && limit.1 > 0).then_some((0, 0, view.0, view.1));
    }
    let clipped = rects.iter().filter_map(|&(x, y, width, height)| {
        let (x, y) = (i64::from(x), i64::from(y));
        let (left, top) = (x.max(0), y.max(0));
        let (right, bottom) = ((x + i64::from(width)).min(limit.0), (y + i64::from(height)).min(limit.1));
        (left < right && top < bottom).then_some((left, top, right, bottom))
    });
    let (left, top, right, bottom) = clipped.reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))?;
    Some((u32::try_from(left).ok()?, u32::try_from(top).ok()?, u32::try_from(right - left).ok()?, u32::try_from(bottom - top).ok()?))
}

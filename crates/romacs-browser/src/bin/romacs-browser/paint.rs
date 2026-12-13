//! A framed page's accelerated paints, and its popup widget's, on their
//! way to the frame socket.
//!
//! A popup widget (an open `<select>` list, a date picker) is a second
//! surface CEF paints apart from the view: the helper keeps where its rect
//! places it, in device pixels, sends each of its paints there, and says
//! when it hides, for the display to draw it over the view and drop it.
//!
//! CEF lends each paint's DMA-BUF planes for the callback's length: the
//! helper sends duplicates of their descriptors beside the paint (the
//! kernel duplicates them as they cross), waits for the display's ack or
//! the bound, and returns, leaving CEF's descriptors open and CEF's.

#[cfg(target_os = "linux")]
use std::os::fd::BorrowedFd;

use cef::AcceleratedPaintInfo;
#[cfg(target_os = "linux")]
use cef::sys::cef_color_type_t;
use romacs_browser::frames::Outcome;
#[cfg(target_os = "linux")]
use romacs_browser_proto::frame;

use crate::state;

/// DRM's ARGB8888 and ABGR8888, as CEF's BGRA and RGBA name them in memory
/// order.
#[cfg(target_os = "linux")]
const AR24: u32 = u32::from_le_bytes(*b"AR24");
#[cfg(target_os = "linux")]
const AB24: u32 = u32::from_le_bytes(*b"AB24");

/// Send PAGE's paint INFO, if the helper has a frame socket.
#[cfg(target_os = "linux")]
pub fn send(page: u64, info: &AcceleratedPaintInfo) {
    let Some((paint, fds)) = describe(page, info) else { return };
    let outcome = state::with(|helper| helper.frames.as_mut().map(|frames| frames.paint(paint, &fds))).flatten();
    closed(outcome);
}

/// Send INFO, a paint of PAGE's popup widget, at the place its rect gave;
/// none is sent for a popup not placed yet.
#[cfg(target_os = "linux")]
pub fn send_popup(page: u64, info: &AcceleratedPaintInfo) {
    let Some((paint, fds)) = describe(page, info) else { return };
    let outcome = state::with(|helper| {
        let rect = helper.pages.get(&page)?.popup?;
        let popup = frame::PopupPaint { x: rect.x, y: rect.y, paint };
        helper.frames.as_mut().map(|frames| frames.popup(popup, &fds))
    });
    closed(outcome.flatten());
}

/// Place PAGE's popup widget at RECT, CSS pixels as CEF gives it.
pub fn place_popup(page: u64, rect: (i32, i32, i32, i32)) {
    state::with(|helper| {
        if let Some(entry) = helper.pages.get_mut(&page) {
            entry.popup = Some(romacs_browser::view::device_rect(entry.viewport, rect));
        }
    });
}

/// PAGE's popup widget closed: forget its place, and tell the display.
pub fn hide_popup(page: u64) {
    let reason = state::with(|helper| {
        helper.pages.get_mut(&page)?.popup = None;
        helper.frames.as_mut()?.hide_popup(page)
    });
    closed(reason.flatten().map(Outcome::Closed));
}

fn closed(outcome: Option<Outcome>) {
    if let Some(Outcome::Closed(reason)) = outcome {
        eprintln!("frames-closed: {reason}; later paints are dropped");
    }
}

/// INFO as a paint of PAGE and its planes' descriptors, borrowed from CEF
/// for as long as INFO is; `None` for a paint that names no plane, or a
/// format with no DRM fourcc.
#[cfg(target_os = "linux")]
fn describe(page: u64, info: &AcceleratedPaintInfo) -> Option<(frame::Paint, Vec<BorrowedFd<'_>>)> {
    let count = usize::try_from(info.plane_count).ok().filter(|count| (1..=frame::MAX_PLANES).contains(count))?;
    let format = match *info.format.as_ref() {
        cef_color_type_t::CEF_COLOR_TYPE_BGRA_8888 => AR24,
        cef_color_type_t::CEF_COLOR_TYPE_RGBA_8888 => AB24,
        _ => return None,
    };
    let (width, height) = (u32::try_from(info.extra.coded_size.width).ok()?, u32::try_from(info.extra.coded_size.height).ok()?);
    let planes = &info.planes[..count];
    if planes.iter().any(|plane| plane.fd < 0) {
        return None;
    }
    // SAFETY: UNSAFE(CEF lends raw descriptors, whose lifetime no crate can know)
    // CEF keeps them open until the callback that lent INFO returns, and
    // the borrows live no longer than INFO.
    let fds = planes.iter().map(|plane| unsafe { BorrowedFd::borrow_raw(plane.fd) }).collect();
    let planes = planes.iter().map(|plane| frame::Plane { stride: plane.stride, offset: plane.offset, size: plane.size }).collect();
    Some((frame::Paint { page, seq: 0, width, height, format, modifier: info.modifier, planes }, fds))
}

/// Pages paint into memory on macOS ([`send_view`]): an accelerated
/// paint never comes.
#[cfg(target_os = "macos")]
pub fn send(_page: u64, _info: &AcceleratedPaintInfo) {}

/// As [`send`].
#[cfg(target_os = "macos")]
pub fn send_popup(_page: u64, _info: &AcceleratedPaintInfo) {}

/// Send PAGE's view, WIDTH × HEIGHT BGRA pixels at BUFFER that CEF lends
/// for the callback, as the rectangle around DIRTY, or whole when the
/// display asked; if the helper has a frame socket. Whether the display
/// asks for the whole view now: the caller has CEF paint it again.
#[cfg(target_os = "macos")]
pub fn send_view(page: u64, dirty: &[(i32, i32, i32, i32)], buffer: *const u8, width: i32, height: i32) -> bool {
    romacs_browser_proto::trace::note(&format!("paint {page} {width}x{height}"));
    let Some((pixels, view)) = lent(buffer, width, height) else { return false };
    let sent = state::with(|helper| {
        let frames = helper.frames.as_mut()?;
        let whole = frames.take_whole(page);
        let rect = if whole { Some((0, 0, view.0, view.1)) } else { romacs_browser_proto::shm::damage(dirty, view) }?;
        let outcome = frames.shm_view(page, view, rect, pixels);
        let again = frames.wants_whole(page);
        Some((outcome, again))
    });
    let (outcome, again) = sent.flatten().unzip();
    closed(outcome);
    again.unwrap_or(false)
}

/// Send PAGE's popup widget, WIDTH × HEIGHT BGRA pixels at BUFFER as
/// [`send_view`] has them, at the place its rect gave; none is sent for a
/// popup not placed yet.
#[cfg(target_os = "macos")]
pub fn send_popup_pixels(page: u64, buffer: *const u8, width: i32, height: i32) {
    let Some((pixels, size)) = lent(buffer, width, height) else { return };
    let outcome = state::with(|helper| {
        let rect = helper.pages.get(&page)?.popup?;
        helper.frames.as_mut().map(|frames| frames.shm_popup(page, (rect.x, rect.y), size, pixels))
    });
    closed(outcome.flatten());
}

/// The WIDTH × HEIGHT BGRA pixels at BUFFER, and their size; `None` for
/// no picture.
#[cfg(target_os = "macos")]
fn lent<'a>(buffer: *const u8, width: i32, height: i32) -> Option<(&'a [u8], (u32, u32))> {
    let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    let len = usize::try_from(u64::from(width) * u64::from(height) * 4).ok().filter(|&len| len > 0)?;
    if buffer.is_null() {
        return None;
    }
    // SAFETY: UNSAFE(CEF lends a paint's pixels as a raw pointer, whose extent no crate can know)
    // `cef_render_handler.h`: BUFFER is WIDTH * HEIGHT * 4 bytes, valid until
    // the callback that lent it returns; the callers use the slice only
    // within it.
    Some((unsafe { std::slice::from_raw_parts(buffer, len) }, (width, height)))
}

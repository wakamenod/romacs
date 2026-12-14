//! The input method's composition on a page: what the session asks of it
//! ([`Ime`], in a [`crate::Request::Ime`]) and where the page shows it
//! ([`Bounds`], in a [`crate::Push::ImeBounds`]), so the input method's
//! candidate window can stand there.

use romacs_record::{Error, Reader, Writer};

/// A step of a composition, offsets in characters of its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ime {
    /// The composition is now TEXT, selected from START to END (a caret
    /// when they are equal); it starts with the first.
    Compose { text: String, start: u32, end: u32 },
    /// Replace the composition, if any, with TEXT, ending it.
    Commit { text: String },
    /// Keep the composition's text as it stands, ending it.
    Finish,
    /// Drop the composition and its text.
    Cancel,
}

impl Ime {
    pub(crate) fn write(&self, w: Writer) -> Writer {
        match self {
            Ime::Compose { text, start, end } => w.u8(0).str(text).u32(*start).u32(*end),
            Ime::Commit { text } => w.u8(1).str(text),
            Ime::Finish => w.u8(2),
            Ime::Cancel => w.u8(3),
        }
    }
    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(match r.u8()? {
            0 => Ime::Compose { text: r.str()?.to_owned(), start: r.u32()?, end: r.u32()? },
            1 => Ime::Commit { text: r.str()?.to_owned() },
            2 => Ime::Finish,
            3 => Ime::Cancel,
            _ => return Err(Error::Truncated),
        })
    }
}

/// Where a page shows its composition's selection end, in CSS pixels of
/// its view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Bounds {
    pub(crate) fn write(bounds: Option<Self>, w: Writer) -> Writer {
        match bounds {
            Some(b) => w.u8(1).u32(b.x.cast_unsigned()).u32(b.y.cast_unsigned()).u32(b.width.cast_unsigned()).u32(b.height.cast_unsigned()),
            None => w.u8(0),
        }
    }
    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Option<Self>, Error> {
        if r.u8()? == 0 {
            return Ok(None);
        }
        let mut int = || r.u32().map(u32::cast_signed);
        Ok(Some(Bounds { x: int()?, y: int()?, width: int()?, height: int()? }))
    }
}

/// The text's offsets in characters, START and END, as UTF-16 code units,
/// which CEF counts in. An offset past the end is the end.
#[must_use]
pub fn utf16_range(text: &str, start: u32, end: u32) -> (u32, u32) {
    let units = |chars: u32| {
        let count: usize = text.chars().take(chars as usize).map(char::len_utf16).sum();
        u32::try_from(count).unwrap_or(u32::MAX)
    };
    (units(start), units(end))
}

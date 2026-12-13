//! The input method's composition on a page: the session's steps as CEF's
//! IME calls, and where the page shows the composition, sent back so the
//! input method's candidate window can stand there.

use cef::{BrowserHost, CefString, CompositionUnderline, CompositionUnderlineStyle, ImplBrowserHost, Range, Rect, sys};
use romacs_browser_proto::ime::{Bounds, utf16_range};
use romacs_browser_proto::{Ime, Push};

use crate::state;

/// CEF's "no range": the composition, or the selection, as it stands.
const NO_RANGE: Range = Range { from: u32::MAX, to: u32::MAX };

/// Take the step IME on HOST's focused element.
pub fn step(host: &BrowserHost, ime: &Ime) {
    match ime {
        Ime::Compose { text, start, end } => {
            let (start, end) = utf16_range(text, *start, *end);
            let length = utf16_range(text, u32::MAX, u32::MAX).0;
            let lines = underlines(length, (start, end));
            host.ime_set_composition(Some(&CefString::from(text.as_str())), Some(&lines), Some(&NO_RANGE), Some(&Range { from: start, to: end }));
        }
        Ime::Commit { text } => host.ime_commit_text(Some(&CefString::from(text.as_str())), Some(&NO_RANGE), 0),
        Ime::Finish => host.ime_finish_composing_text(0),
        Ime::Cancel => host.ime_cancel_composition(),
    }
}

/// A solid underline from FROM to TO, THICK under the clause converted.
fn underline((from, to): (u32, u32), thick: bool) -> CompositionUnderline {
    CompositionUnderline {
        range: Range { from, to },
        thick: i32::from(thick),
        style: CompositionUnderlineStyle::from(sys::cef_composition_underline_style_t::CEF_CUS_SOLID),
        ..CompositionUnderline::default()
    }
}

/// The underlines of a composition LENGTH units long whose selection is
/// START to END: thin under it all, thick under a selected clause.
fn underlines(length: u32, (start, end): (u32, u32)) -> Vec<CompositionUnderline> {
    if start >= end {
        return vec![underline((0, length), false)];
    }
    [((0, start), false), ((start, end), true), ((end, length), false)]
        .into_iter()
        .filter(|((from, to), _)| from < to)
        .map(|(range, thick)| underline(range, thick))
        .collect()
}

/// Where the page shows the composition, from CHARACTERS' bounds: the
/// selected clause's first character while one is converted, else the
/// composition's first; None without one.
fn bounds(selected: Option<&Range>, characters: &[Rect]) -> Option<Bounds> {
    let first = characters.first()?;
    let at = selected.filter(|range| range.from < range.to).and_then(|range| characters.get(range.from as usize)).unwrap_or(first);
    Some(Bounds { x: at.x, y: at.y, width: at.width.max(1), height: at.height })
}

/// PAGE's composition moved to show over CHARACTERS, SELECTED: tell the
/// session, when it moved.
pub fn moved(page: u64, selected: Option<&Range>, characters: &[Rect]) {
    let now = bounds(selected, characters);
    state::with(|helper| {
        let Some(entry) = helper.pages.get_mut(&page) else { return };
        if entry.ime_bounds != now {
            entry.ime_bounds = now;
            helper.push(&Push::ImeBounds { page, bounds: now });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32) -> Rect { Rect { x, y: 10, width: 20, height: 24 } }

    #[test]
    fn the_anchor_is_the_converted_clause_or_the_start() {
        let characters = [rect(100), rect(120), rect(140)];
        assert_eq!(bounds(Some(&Range { from: 3, to: 3 }), &characters).map(|b| b.x), Some(100));
        assert_eq!(bounds(Some(&Range { from: 1, to: 3 }), &characters).map(|b| b.x), Some(120));
        assert_eq!(bounds(None, &[]), None);
    }

    #[test]
    fn a_selected_clause_is_underlined_thick() {
        let thick = |lines: Vec<CompositionUnderline>| lines.iter().map(|l| (l.range.from, l.range.to, l.thick)).collect::<Vec<_>>();
        assert_eq!(thick(underlines(4, (4, 4))), [(0, 4, 0)]);
        assert_eq!(thick(underlines(5, (0, 3))), [(0, 3, 1), (3, 5, 0)]);
        assert_eq!(thick(underlines(5, (2, 3))), [(0, 2, 0), (2, 3, 1), (3, 5, 0)]);
    }
}

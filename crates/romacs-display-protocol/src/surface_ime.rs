//! The input method's composition for a buffer that composes text
//! itself (`romacs-surface-ime-function`), such as a web page: while the
//! selected window shows it, the display draws no preedit of its own and
//! hands each preedit and commit to Lisp as the special event
//! `(romacs-surface-ime KIND TEXT START END)`, and puts the input method's
//! candidate window at the buffer's anchor.

/// Where the buffer's composition stands, in its frame's units from the
/// frame's top left: the input method's candidate window goes below it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImeAnchor {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// What the selected window's buffer asked of the input method: that it
/// composes itself, and where its composition stands once it knows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SurfaceIme {
    /// The buffer that composes, by its display identity: a step routed to
    /// it says so ([`SurfaceImeStep::owner`]), and a new one ends the old
    /// one's composition.
    pub owner: u64,
    /// The frame the selected window is on (`frame-id`), whose units the
    /// anchor is in.
    pub frame: u64,
    pub anchor: Option<ImeAnchor>,
}

/// A step routed to the buffer OWNER ([`SurfaceIme::owner`]); Lisp checks
/// it still composes there when the step arrives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceImeStep {
    pub owner: u64,
    pub event: SurfaceImeEvent,
}

/// One step of a composition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceImeEvent {
    /// The composition is now TEXT, its selection SELECTION in characters
    /// (a caret when both ends are equal); empty TEXT ends it uncommitted.
    Preedit { text: String, selection: Option<(usize, usize)> },
    /// The input method committed TEXT, ending the composition.
    Commit(String),
}

/// SELECTION's byte offsets into TEXT, as winit gives them, in characters.
/// An offset inside a character or past the end counts the characters
/// before it.
#[must_use]
pub fn char_selection(text: &str, selection: Option<(usize, usize)>) -> Option<(usize, usize)> {
    let chars = |byte: usize| text.char_indices().take_while(|(at, _)| *at < byte).count();
    selection.map(|(start, end)| (chars(start), chars(end)))
}

#[cfg(test)]
mod tests {
    use super::char_selection;

    #[test]
    fn byte_offsets_become_character_counts() {
        assert_eq!(char_selection("にほんご", Some((12, 12))), Some((4, 4)));
        assert_eq!(char_selection("日本語", Some((0, 6))), Some((0, 2)));
        assert_eq!(char_selection("ab", None), None);
    }
}

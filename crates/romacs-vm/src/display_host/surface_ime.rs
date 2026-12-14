//! The input method's composition as Lisp reads it: a buffer whose
//! `romacs-surface-ime-function` is non-nil, shown in the selected window,
//! composes its text itself (a web page), so the display draws no preedit
//! of its own and sends each step as the special event
//! `(romacs-surface-ime KIND TEXT START END BUFFER)`, which the global
//! binding in `special-event-map` hands to that function
//! (lisp/vm/surface-events.el): KIND `preedit` with the composition TEXT
//! and its selection START to END in characters (nil without one; empty
//! TEXT ends it uncommitted), or `commit` with the TEXT committed. BUFFER
//! is the buffer the display routed the step to while it still composes
//! in the selected window, else nil: Lisp decides where such a step's
//! text goes, so none is dropped unseen. The buffer's
//! `romacs-surface-ime-anchor`, (X Y WIDTH HEIGHT) in its frame's units,
//! puts the input method's candidate window below that rectangle.
use crate::{Result, Value, Vm};
use romacs_display_protocol::surface_ime::{ImeAnchor, SurfaceIme, SurfaceImeEvent, SurfaceImeStep};

/// The function that reads composition steps, buffer-local: it asks for them.
const SURFACE_IME_FUNCTION: &str = "romacs-surface-ime-function";
/// Where the buffer's composition stands, buffer-local.
const SURFACE_IME_ANCHOR: &str = "romacs-surface-ime-anchor";
/// Non-nil once any buffer asked: its watcher sets it (lisp/vm/surface-events.el).
const SURFACE_IME_ASKED: &str = "romacs--surface-ime-asked";

/// ANCHOR's four numbers, when it is a list of them.
fn anchor_of(numbers: &[Option<f64>]) -> Option<ImeAnchor> {
    #[expect(clippy::cast_possible_truncation, reason = "frame units fit an f32")]
    match numbers {
        [Some(x), Some(y), Some(width), Some(height)] => Some(ImeAnchor { x: *x as f32, y: *y as f32, width: *width as f32, height: *height as f32 }),
        _ => None,
    }
}

impl Vm {
    /// Tell the display whether the selected window's buffer composes its
    /// text itself, and where, when that changed: at each redisplay, as
    /// [`Vm::publish_key_edges`] does.
    pub(crate) fn publish_surface_ime(&mut self) -> Result<()> {
        // Until a buffer first asks, one global read and nothing more.
        let asked = self.slot(SURFACE_IME_ASKED);
        if self.variable_value(asked)? == Value::NIL {
            return Ok(());
        }
        let wish = if self.selected_buffer_local_non_nil(SURFACE_IME_FUNCTION)? { Some(self.selected_wish()?) } else { None };
        self.with_display(|display| {
            if display.surface_ime != wish {
                display.surface_ime = wish;
                display.host.set_surface_ime(wish);
            }
        });
        Ok(())
    }

    /// What the selected window's buffer, which composes itself, asks:
    /// its identity, its frame's, and its anchor.
    fn selected_wish(&mut self) -> Result<SurfaceIme> {
        let window = self.selected_window_value()?;
        let (buffer, frame) = { let window = self.window(window)?; (window.buffer, window.frame) };
        let owner = self.assign_busy_buffer_id(buffer).unwrap_or(0);
        let frame = self.frame(frame)?.id;
        Ok(SurfaceIme { owner, frame, anchor: self.ime_anchor(buffer)? })
    }

    /// BUFFER's `romacs-surface-ime-anchor`, when it is four numbers.
    fn ime_anchor(&mut self, buffer: Value) -> Result<Option<ImeAnchor>> {
        let slot = self.slot(SURFACE_IME_ANCHOR);
        let anchor = self.value_in_buffer(slot, buffer)?;
        let mut numbers = Vec::new();
        let mut rest = anchor;
        while let Some((head, tail)) = self.cons_pair_if(rest) {
            numbers.push(self.anchor_number(head));
            rest = tail;
        }
        Ok(anchor_of(&numbers))
    }

    /// VALUE as a number of frame units: an integer or a float.
    fn anchor_number(&self, value: Value) -> Option<f64> {
        #[expect(clippy::cast_precision_loss, reason = "frame units are far below 2^52")]
        value.integer_value().map(|n| n as f64).or_else(|| match self.object_if(value) {
            Some(crate::data::Object::Float(n)) => Some(*n),
            _ => None,
        })
    }

    /// The buffer a step routed to OWNER goes to: the selected window's,
    /// while it is OWNER and composes itself; else nil.
    fn surface_ime_owner(&mut self, owner: u64) -> Result<Value> {
        let window = self.selected_window_value()?;
        let buffer = self.window(window)?.buffer;
        let current = owner != 0 && self.busy_buffer_id(buffer) == Some(owner);
        Ok(if current && self.selected_buffer_local_non_nil(SURFACE_IME_FUNCTION)? { buffer } else { Value::NIL })
    }

    /// STEP as the special event Lisp reads.
    pub(crate) fn surface_ime_value(&mut self, step: &SurfaceImeStep) -> Result<Value> {
        let buffer = self.surface_ime_owner(step.owner)?;
        let head = self.intern("romacs-surface-ime");
        let (kind, text, selection) = match &step.event {
            SurfaceImeEvent::Preedit { text, selection } => ("preedit", text, *selection),
            SurfaceImeEvent::Commit(text) => ("commit", text, None),
        };
        let kind = self.intern(kind);
        let text = self.make_lisp_string(text.as_bytes().to_vec(), !text.is_ascii());
        let index = |at: usize| Value::integer(i64::try_from(at).unwrap_or(i64::MAX));
        let (start, end) = match selection {
            Some((start, end)) => (index(start)?, index(end)?),
            None => (Value::NIL, Value::NIL),
        };
        Ok(self.list_value(&[head, kind, text, start, end, buffer]))
    }

    /// Run STEP as the special event it is, between commands, as
    /// [`Vm::run_key_edge`] does. A step whose buffer no longer composes
    /// (it changed since the display was told) runs too, its buffer nil,
    /// for Lisp to keep its text.
    ///
    /// # Errors
    /// What the binding signalled, or a quit.
    pub fn run_surface_ime(&mut self, step: &SurfaceImeStep) -> Result<()> {
        let value = self.surface_ime_value(step)?;
        // REENTRY(call_prepared_source_raw, clean): the event list is only the call's argument; its value is discarded, and nothing heap from before it is used after
        self.call_prepared_source_raw("(lambda (event) (romacs--run-special-event event))", &[value])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::anchor_of;

    #[test]
    fn an_anchor_is_four_numbers() {
        assert!(anchor_of(&[Some(1.0), Some(2.0), Some(3.0), Some(4.0)]).is_some());
        assert!(anchor_of(&[Some(1.0), Some(2.0), Some(3.0)]).is_none());
        assert!(anchor_of(&[Some(1.0), None, Some(3.0), Some(4.0)]).is_none());
    }
}

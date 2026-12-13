//! The pointer over surfaces as Lisp reads it: a buffer whose
//! `romacs-surface-pointer-function` is non-nil, shown in the selected
//! window, gets the pointer over surfaces as the special event
//! `(romacs-surface-pointer ID KIND U V DATA MODIFIERS)`, which the global
//! binding in `special-event-map` hands to that function
//! (lisp/vm/surface-events.el). The buffer may capture the pointer for a
//! surface (`romacs-surface-capture-pointer`); the capture goes as soon as
//! the selected window shows another buffer, and the display lets it go
//! on its own on C-g, focus loss and the like. Each capture asked for is a
//! generation of its own, which the display's events of it carry: its
//! owner hears its `capture` and `reset` events, and its end forgets no
//! later capture.
use crate::{Result, Value, Vm};
use romacs_display_protocol::key_edge::modifier_names;
use romacs_display_protocol::surface_pointer::{PointerCaptureState, PointerResetReason, SurfacePointerEvent, SurfacePointerKind};

/// The variable that asks for the pointer over surfaces, buffer-local.
const SURFACE_POINTER_FUNCTION: &str = "romacs-surface-pointer-function";
/// Non-nil once any buffer asked: its watcher sets it (lisp/vm/surface-events.el).
const SURFACE_POINTERS_ASKED: &str = "romacs--surface-pointers-asked";
/// `(SURFACE-ID . BUFFER)` while BUFFER holds a capture asked for.
const SURFACE_CAPTURE: &str = "romacs--surface-capture";
/// `(SURFACE-ID . BUFFER)` of the capture whose `capture` or `reset` event
/// is being dispatched, for the dispatcher (lisp/vm/surface-events.el).
const SURFACE_CAPTURE_OWNER: &str = "romacs--surface-capture-owner";
/// `((GENERATION SURFACE-ID . BUFFER) ...)`: each capture asked for whose
/// end is still to come.
const SURFACE_CAPTURE_OWNERS: &str = "romacs--surface-capture-owners";

impl Vm {
    /// What the display hears of the selected buffer at each redisplay,
    /// whether it builds a frame or finds the shown one current: whether
    /// it wants key edges and the pointer over surfaces, and that a
    /// capture held for another buffer is let go.
    pub(crate) fn publish_input_wishes(&mut self) -> Result<()> {
        self.publish_key_edges()?;
        self.publish_surface_ime()?;
        // Until a buffer first asks, one global read and nothing more.
        let asked = self.slot(SURFACE_POINTERS_ASKED);
        if self.variable_value(asked)? == Value::NIL {
            return Ok(());
        }
        let wanted = self.selected_buffer_local_non_nil(SURFACE_POINTER_FUNCTION)?;
        self.with_display(|display| {
            if display.surface_pointers != wanted {
                display.surface_pointers = wanted;
                display.host.set_surface_pointers(wanted);
            }
        });
        self.release_capture_of_other_buffer()
    }

    /// Whether VARIABLE is non-nil in the selected window's buffer.
    pub(crate) fn selected_buffer_local_non_nil(&mut self, variable: &str) -> Result<bool> {
        let window = self.selected_window_value()?;
        let buffer = self.window(window)?.buffer;
        let slot = self.slot(variable);
        let value = self.value_in_buffer(slot, buffer)?;
        Ok(value != Value::NIL && value != Value::UNBOUND)
    }

    /// A capture asked for by a buffer the selected window no longer shows
    /// (another buffer, the minibuffer, a killed one) is let go.
    fn release_capture_of_other_buffer(&mut self) -> Result<()> {
        let Some((_, owner)) = self.capture_record()? else { return Ok(()) };
        let window = self.selected_window_value()?;
        if self.window(window)?.buffer != owner {
            self.release_surface_pointer(PointerResetReason::BufferChanged);
        }
        Ok(())
    }

    /// The capture asked for: `(SURFACE-ID . BUFFER)`'s parts, if any.
    fn capture_record(&mut self) -> Result<Option<(Value, Value)>> {
        let slot = self.slot(SURFACE_CAPTURE);
        let record = self.variable_value(slot)?;
        Ok(self.cons_pair_if(record))
    }

    fn captured_surface(&mut self) -> Result<Option<i64>> {
        Ok(self.capture_record()?.and_then(|(id, _)| id.integer_value()))
    }

    /// Capture the pointer for SURFACE on behalf of the current buffer:
    /// whether the request went to a display. The buffer's own capture of
    /// SURFACE, asked again, stays as it is. A capture asked for before,
    /// which the display had not taken yet, is superseded, and forgotten:
    /// however often Lisp asks, one capture waits.
    ///
    /// # Errors
    /// SURFACE is no live surface of the display (never made, or
    /// destroyed), or the display refused the request.
    pub(crate) fn capture_surface_pointer(&mut self, surface: u32) -> std::result::Result<bool, String> {
        if let Some((id, owner)) = self.capture_record()?
            && id.integer_value() == Some(i64::from(surface))
            && owner == self.buffer_cell()
        {
            return Ok(true);
        }
        let sent = self.with_display(|display| display.open.then(|| {
            if !display.surfaces.contains(surface) {
                return Err(format!("No live surface {surface}"));
            }
            display.capture_generation += 1;
            let generation = display.capture_generation;
            display.host.capture_pointer(surface, generation).map(|superseded| (generation, superseded))
        }));
        let Some(Some(sent)) = sent else { return Ok(false) };
        let (generation, superseded) = sent?;
        if let Some(superseded) = superseded {
            self.forget_capture(superseded)?;
        }
        let id = Value::integer(i64::from(surface))?;
        let record = self.alloc_cons(id, self.buffer_cell());
        let capture = self.slot(SURFACE_CAPTURE);
        self.set_var(capture, record);
        let generation = Value::integer(i64::try_from(generation).map_err(|error| error.to_string())?)?;
        let entry = self.alloc_cons(generation, record);
        let owners = self.slot(SURFACE_CAPTURE_OWNERS);
        let rest = self.variable_value(owners)?;
        let owners_now = self.alloc_cons(entry, rest);
        self.set_var(owners, owners_now);
        // A capture is let go with its buffer even if no buffer reads the pointer.
        let asked = self.slot(SURFACE_POINTERS_ASKED);
        self.set_var(asked, Value::TRUE);
        Ok(true)
    }

    /// Let any capture go for REASON, asked for or held; idempotent.
    pub(crate) fn release_surface_pointer(&mut self, reason: PointerResetReason) {
        let slot = self.slot(SURFACE_CAPTURE);
        self.set_var(slot, Value::NIL);
        self.with_display(|display| display.host.release_pointer(reason));
    }

    /// Let go of a capture of SURFACE, as it is destroyed.
    pub(crate) fn release_surface_pointer_of(&mut self, surface: u32) -> Result<()> {
        if self.captured_surface()? == Some(i64::from(surface)) {
            self.release_surface_pointer(PointerResetReason::BufferChanged);
        }
        Ok(())
    }

    /// The `(SURFACE-ID . BUFFER)` that asked for capture GENERATION,
    /// until its end.
    fn capture_owner(&mut self, generation: u64) -> Result<Option<Value>> {
        let slot = self.slot(SURFACE_CAPTURE_OWNERS);
        let mut owners = self.variable_value(slot)?;
        while let Some((entry, rest)) = self.cons_pair_if(owners) {
            if let Some((key, owner)) = self.cons_pair_if(entry)
                && key.integer_value().and_then(|key| u64::try_from(key).ok()) == Some(generation)
            {
                return Ok(Some(owner));
            }
            owners = rest;
        }
        Ok(None)
    }

    /// Capture GENERATION ended: its owner is forgotten, and its record
    /// too, unless a later capture was asked for since.
    fn forget_capture(&mut self, generation: u64) -> Result<()> {
        let slot = self.slot(SURFACE_CAPTURE_OWNERS);
        let (mut owners, mut kept) = (self.variable_value(slot)?, Vec::new());
        while let Some((entry, rest)) = self.cons_pair_if(owners) {
            let key = self.cons_pair_if(entry).and_then(|(key, _)| key.integer_value());
            if key.and_then(|key| u64::try_from(key).ok()) != Some(generation) {
                kept.push(entry);
            }
            owners = rest;
        }
        let kept = self.list_value(&kept);
        self.set_var(slot, kept);
        if generation != 0 && self.with_display(|display| display.capture_generation) == Some(generation) {
            let capture = self.slot(SURFACE_CAPTURE);
            self.set_var(capture, Value::NIL);
        }
        Ok(())
    }

    /// EVENT, a capture's or a reset's, names the owner that hears it
    /// (`romacs--surface-capture-owner`, nil for none); a capture it ends
    /// is forgotten.
    fn note_capture_event(&mut self, event: SurfacePointerEvent) -> Result<()> {
        if !matches!(event.kind, SurfacePointerKind::Capture(_) | SurfacePointerKind::Reset(_)) {
            return Ok(());
        }
        let owner = self.capture_owner(event.generation)?.unwrap_or(Value::NIL);
        let slot = self.slot(SURFACE_CAPTURE_OWNER);
        self.set_var(slot, owner);
        if let SurfacePointerKind::Capture(PointerCaptureState::Released | PointerCaptureState::Failed(_)) = event.kind {
            self.forget_capture(event.generation)?;
        }
        Ok(())
    }

    /// Whether EVENT is the `capture` or `reset` of a capture whose owner
    /// is still to hear of it.
    fn tells_capture_owner(&mut self, event: SurfacePointerEvent) -> Result<bool> {
        let told = matches!(event.kind, SurfacePointerKind::Capture(_) | SurfacePointerKind::Reset(_));
        Ok(told && self.capture_owner(event.generation)?.is_some())
    }

    /// EVENT as Lisp reads it, at a read or between commands, its owner
    /// named; a capture it ends is forgotten.
    pub(crate) fn take_surface_pointer(&mut self, event: SurfacePointerEvent) -> Result<Value> {
        self.note_capture_event(event)?;
        self.surface_pointer_value(event)
    }

    /// EVENT as the special event Lisp reads:
    /// `(romacs-surface-pointer ID KIND U V DATA MODIFIERS)`.
    fn surface_pointer_value(&mut self, event: SurfacePointerEvent) -> Result<Value> {
        let head = self.intern("romacs-surface-pointer");
        let id = Value::integer(i64::from(event.surface_id))?;
        let kind = self.intern(event.kind.name());
        let (u, v) = place(event.kind);
        let (u, v) = (self.optional_float(u), self.optional_float(v));
        let data = self.surface_pointer_data(event.kind)?;
        let names: Vec<Value> = modifier_names(event.modifiers).into_iter().map(|name| self.intern(name)).collect();
        let modifiers = self.list_value(&names);
        Ok(self.list_value(&[head, id, kind, u, v, data, modifiers]))
    }

    fn optional_float(&mut self, value: Option<f32>) -> Value {
        value.map_or(Value::NIL, |value| self.allocate_float(f64::from(value)))
    }

    /// KIND's DATA: the button, `(DX . DY)`, the capture's state or the
    /// reset's reason.
    fn surface_pointer_data(&mut self, kind: SurfacePointerKind) -> Result<Value> {
        let pair = |vm: &mut Self, dx: f64, dy: f64| {
            let (dx, dy) = (vm.allocate_float(dx), vm.allocate_float(dy));
            vm.alloc_cons(dx, dy)
        };
        Ok(match kind {
            SurfacePointerKind::Button { button, .. } => Value::integer(i64::from(button))?,
            SurfacePointerKind::Wheel { dx, dy, .. } => pair(self, f64::from(dx), f64::from(dy)),
            SurfacePointerKind::Relative { dx, dy } => pair(self, dx, dy),
            SurfacePointerKind::Capture(PointerCaptureState::Active) => self.intern("active"),
            SurfacePointerKind::Capture(PointerCaptureState::Released) => self.intern("released"),
            SurfacePointerKind::Capture(PointerCaptureState::Failed(reason)) => {
                let failed = self.intern("failed");
                let reason = self.make_lisp_string(reason.as_bytes().to_vec(), false);
                self.list_value(&[failed, reason])
            }
            SurfacePointerKind::Reset(reason) => self.intern(reason.name()),
            SurfacePointerKind::Move { .. } | SurfacePointerKind::Leave => Value::NIL,
        })
    }

    /// Run EVENT as the special event it is, between commands, as
    /// [`Vm::run_key_edge`] does a key's; dropped when the selected buffer
    /// no longer wants the pointer, unless it tells a capture's owner of
    /// it. A capture the display ended is forgotten, wanted or not.
    ///
    /// # Errors
    /// What the binding signalled, or a quit.
    pub fn run_surface_pointer(&mut self, event: SurfacePointerEvent) -> Result<()> {
        if !(self.selected_buffer_local_non_nil(SURFACE_POINTER_FUNCTION)? || self.tells_capture_owner(event)?) {
            return self.note_capture_event(event);
        }
        let value = self.take_surface_pointer(event)?;
        // REENTRY(call_prepared_source_raw, clean): the event list is only the call's argument; its value is discarded, and nothing heap from before it is used after
        self.call_prepared_source_raw("(lambda (event) (romacs--run-special-event event))", &[value])?;
        Ok(())
    }
}

/// KIND's place in the surface, U and V, where it has one.
fn place(kind: SurfacePointerKind) -> (Option<f32>, Option<f32>) {
    match kind {
        SurfacePointerKind::Move { u, v } | SurfacePointerKind::Wheel { u, v, .. } => (Some(u), Some(v)),
        SurfacePointerKind::Button { u, v, .. } => (u, v),
        _ => (None, None),
    }
}

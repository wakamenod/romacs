//! How each input event is delivered: whether a full queue may drop it,
//! whether `discard-input` drops it and by which generation
//! ([`InputCutoff`]), and when a pointer action was delivered.

use super::{InputEvent, PointerAction, PositionedPointerInput};

/// Whether EVENT may be dropped when its queue is full: pointer motion,
/// whose next motion replaces it.  Every other input event is lossless.
pub(crate) fn is_lossy_input_event(event: &InputEvent) -> bool {
    match event {
        InputEvent::Tracked { event, .. } => is_lossy_input_event(event),
        InputEvent::PositionedPointer(PositionedPointerInput { action: PointerAction::Move { .. }, .. }) => true,
        _ => false,
    }
}

/// Whether `discard-input` drops EVENT: user key and pointer events are
/// discardable; window, focus, resize, model, document and presentation
/// notifications stay queued.
#[must_use]
pub fn is_discardable_user_input(event: &InputEvent) -> bool {
    match event {
        InputEvent::Tracked { event, .. } => is_discardable_user_input(event),
        InputEvent::Key { .. } | InputEvent::PositionedPointer(_) | InputEvent::SurfaceIme(_) => true,
        InputEvent::WindowResize { .. }
        | InputEvent::WindowClose { .. } | InputEvent::WindowFailed { .. }
        | InputEvent::WindowFocus { .. }
        | InputEvent::Document { .. }
        | InputEvent::Model { .. }
        | InputEvent::KeyEdge(_)
        | InputEvent::SurfacePointer(_)
        | InputEvent::SurfaceStreamEnded { .. }
        | InputEvent::PresentationActivated { .. } => false,
    }
}

/// The discard generation carried by EVENT, or 0 when untagged.
#[must_use]
pub fn input_generation(event: &InputEvent) -> u64 {
    match event {
        InputEvent::Tracked { delivery, .. } => delivery.generation(),
        _ => 0,
    }
}

/// Shared `discard-input` generation across the render thread, input bridge
/// and evaluator: read at ingress (one Acquire load, no RMW) and incremented
/// only on `discard-input`. User input from an earlier generation drops
/// wherever it sits in the pipeline, while system events and later input pass.
#[derive(Debug)]
pub struct InputCutoff {
    generation: std::sync::atomic::AtomicU64,
}

impl Default for InputCutoff {
    fn default() -> Self {
        Self { generation: std::sync::atomic::AtomicU64::new(1) }
    }
}

impl InputCutoff {
    /// Current discard generation read at input ingress (1-based; 0 = untagged).
    #[must_use]
    pub fn current(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Advance the discard generation so user input stamped earlier drops.
    pub fn discard_now(&self) -> u64 {
        self.generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1
    }

    /// Whether EVENT was stamped in an earlier generation than `current()`.
    #[must_use]
    pub fn is_discarded(&self, event: &InputEvent) -> bool {
        let generation = input_generation(event);
        generation != 0 && is_discardable_user_input(event) && generation < self.current()
    }

    /// Whether EVENT already queued at `discard-input` time drops at GENERATION:
    /// untagged synthetic user input (`generation == 0`) drops too, while
    /// current/later generations (`generation >= GENERATION`) and system events stay.
    #[must_use]
    pub fn is_discarded_at(event: &InputEvent, generation: u64) -> bool {
        if !is_discardable_user_input(event) { return false; }
        let event_gen = input_generation(event);
        event_gen == 0 || event_gen < generation
    }
}

/// A pointer action's delivery, from now: none for other input.
pub(super) fn pointer_delivery(event: &InputEvent) -> Option<romacs_display_protocol::input_progress::InputDelivery> {
    is_pointer_action(event).then(|| {
        romacs_display_protocol::input_progress::InputDelivery::with_ingress(Some(romacs_display_protocol::frame_time::observe_platform_now()))
    })
}

/// Whether EVENT is a pointer's button or wheel, whose click count reads
/// when the platform delivered it, however late it is read.
fn is_pointer_action(event: &InputEvent) -> bool {
    matches!(
        event,
        InputEvent::PositionedPointer(PositionedPointerInput { action: PointerAction::Button { .. } | PointerAction::Scroll { .. }, .. })
    )
}

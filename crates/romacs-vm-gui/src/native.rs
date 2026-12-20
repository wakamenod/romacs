//! Owned native transport -> GNU key event boundary.
//!
//! A key reaches Lisp as GNU's X and pgtk frames deliver it (keyboard.c
//! `make_lispy_event'), but for the keys a terminal could only send as
//! another: Ctrl+m, Ctrl+i and Ctrl+[ are the symbol events `C-m', `C-i'
//! and `C-[', not RET, TAB and ESC (ledger/divergences/VM2-GUI-KEYS).
//! lisp/editing/romacs-editing.el makes an unbound one the character a terminal
//! sent, through `function-key-map', as simple.el makes `return' RET.
use romacs_display_protocol::px;
use romacs_display_runtime::backend::wgpu::{
    ROMACS_ALT_MASK as ALT, ROMACS_CTRL_MASK as CTRL, ROMACS_HYPER_MASK as HYPER, ROMACS_META_MASK as META,
    ROMACS_SHIFT_MASK as SHIFT, ROMACS_SUPER_MASK as SUPER,
};
use romacs_display_runtime::host_types::FrontendKey;
use romacs_display_runtime::thread_comm::{InputEvent, PointerAction, PositionedPointerInput, ScrollDelta};
use romacs_vm::{CommandEvent, PointerAction as Action, PointerEvent};

/// GNU's modifier bits on a character event (lisp.h `CHAR_ALT` ... `CHAR_META`).
const CHAR_SHIFT: i64 = 1 << 25;
const CHAR_CTRL: i64 = 1 << 26;
const CHAR_BITS: [(u32, i64); 4] = [(ALT, 1 << 22), (SUPER, 1 << 23), (HYPER, 1 << 24), (META, 1 << 27)];

/// The characters whose Ctrl chord is its own key, a symbol event, where a
/// terminal sent the control character TAB, RET or ESC.
const GUI_CONTROL_KEYS: [char; 3] = ['i', 'm', '['];

fn unwrap_ref(mut event: &InputEvent) -> &InputEvent {
    while let InputEvent::Tracked { event: inner, .. } = event {
        event = inner;
    }
    event
}

/// The id of the top-level frame EVENT came from, None for sentinel 0 or an
/// event without a frame (model, document, key edge, surface).
#[must_use]
pub fn event_root(event: &InputEvent) -> Option<u64> {
    let id = match unwrap_ref(event) {
        InputEvent::Key { emacs_frame_id, .. }
        | InputEvent::WindowResize { emacs_frame_id, .. }
        | InputEvent::WindowClose { emacs_frame_id } | InputEvent::WindowFailed { emacs_frame_id }
        | InputEvent::WindowFocus { emacs_frame_id, .. }
        | InputEvent::PresentationActivated { emacs_frame_id, .. } => *emacs_frame_id,
        InputEvent::PositionedPointer(input) => input.position.target_frame_id,
        InputEvent::Document { .. }
        | InputEvent::Model { .. }
        | InputEvent::KeyEdge(_)
        | InputEvent::SurfaceStreamEnded { .. }
        | InputEvent::SurfacePointer(_)
        | InputEvent::Tracked { .. } => return None,
    };
    (id != 0).then_some(id)
}

#[must_use]
pub fn translate(event: InputEvent) -> Option<CommandEvent> {
    let (key, modifiers) = match event {
        InputEvent::Tracked { event, .. } => return translate(*event),
        InputEvent::Key { key, modifiers, pressed: true, .. } => (key, modifiers),
        InputEvent::PositionedPointer(input) => return pointer(&input, input.position.target_frame_id == 0),
        _ => return None,
    };
    match key {
        FrontendKey::Character(c) => Some(character(c, modifiers)),
        FrontendKey::Keysym(k) => keysym(k, modifiers),
        FrontendKey::Event(name) => Some(named(modifiers, name)),
    }
}

/// Translate pointer EVENT against PAINTED, the top-level frame it landed on:
/// outside any painted top-level frame (including child overlays), only a
/// left-button release translates, at `(-1, -1)`.
#[must_use]
pub fn translate_pointer(event: &InputEvent, painted: Option<&romacs_layout_input::FrameSnapshot>) -> Option<CommandEvent> {
    let InputEvent::PositionedPointer(input) = unwrap_ref(event) else { return None };
    let id = input.position.target_frame_id;
    let outside = id == 0 || painted.is_none_or(|frame| id != frame.id);
    pointer(input, outside)
}

/// A wheel step or left-button edge or motion on a top-level frame.
/// The reader makes its position (`romacs--pointer-event`).
fn pointer(input: &PositionedPointerInput, outside: bool) -> Option<CommandEvent> {
    let position = input.position;
    // A release on a child frame still ends its press, outside every window.
    if outside && !matches!(input.action, PointerAction::Button { button: 1, pressed: false, .. }) { return None; }
    let (x, y) = if outside { (-1, -1) } else { (px::whole(position.x.trunc()), px::whole(position.y.trunc())) };
    let (modifiers, action) = match input.action {
        PointerAction::Move { .. } => (0, Action::Move),
        PointerAction::Button { button: button @ 1, pressed: true, modifiers } => (modifiers, Action::Press(button)),
        PointerAction::Button { button: button @ 1, pressed: false, modifiers } => (modifiers, Action::Release(button)),
        PointerAction::Scroll { delta, modifiers } => {
            let (ScrollDelta::Lines { x, y } | ScrollDelta::Pixels { lines: [x, y], .. }) = delta;
            (modifiers, wheel(x, y)?)
        }
        PointerAction::Button { .. } => return None,
    };
    Some(CommandEvent::Pointer(PointerEvent {
        x, y, modifiers: prefix(modifiers), action,
    }))
}

/// A whole-line turn of the wheel: a positive Y turns it up, away from the
/// user. A turn along Y hides one along X.
fn wheel(x: f32, y: f32) -> Option<Action> {
    let (direction, lines) = match (x, y) {
        (_, y) if y > 0.0 => ("up", y),
        (_, y) if y < 0.0 => ("down", -y),
        (x, _) if x > 0.0 => ("right", x),
        (x, _) if x < 0.0 => ("left", -x),
        _ => return None,
    };
    Some(Action::Wheel { direction, lines: px::extent(lines) })
}

/// Whether EVENT is a pointer's on the windows of PAINTED, the top-level
/// frame on screen, their pane headers included: the tab bar's clicks are
/// the loop's own, and nothing is on screen before its first paint.
#[must_use]
pub fn on_window(event: &InputEvent, painted: Option<&romacs_layout_input::FrameSnapshot>) -> bool {
    let (InputEvent::PositionedPointer(input), Some(frame)) = (unwrap_ref(event), painted) else { return false };
    let tab_bar = frame.tab_bar.as_ref().is_some_and(|bar| input.position.y < px::of(bar.height));
    input.position.target_frame_id != 0 && input.position.target_frame_id == frame.id && !tab_bar
}

/// Whether EVENT moves the pointer without a button edge or wheel turn.
#[must_use]
pub fn motion(event: &InputEvent) -> bool {
    matches!(unwrap_ref(event), InputEvent::PositionedPointer(PositionedPointerInput {
        action: PointerAction::Move { .. }, ..
    }))
}

/// A read takes motion only during a press it took, and its release anywhere.
#[must_use]
pub fn reaches_reader(event: &InputEvent, painted: Option<&romacs_layout_input::FrameSnapshot>, pressed: bool) -> bool {
    if releases(event) { pressed } else { (pressed || !motion(event)) && on_window(event, painted) }
}
/// Whether EVENT is the left button's release.
#[must_use]
pub fn releases(event: &InputEvent) -> bool {
    matches!(unwrap_ref(event), InputEvent::PositionedPointer(PositionedPointerInput {
        action: PointerAction::Button { button: 1, pressed: false, .. }, ..
    }))
}

/// A keysym: an ASCII or Unicode one is its character, the rest function
/// keys, as GNU's X and pgtk frames name them.
fn keysym(k: u32, modifiers: u32) -> Option<CommandEvent> {
    let name = match k {
        0..=0x7f | 0xa0..=0xff => return Some(character(char::from_u32(k)?, modifiers)),
        0x0100_0000..=0x0110_ffff => return Some(character(char::from_u32(k & 0xff_ff_ff)?, modifiers)),
        // Shift+Tab is the function key `backtab', as ISO_Left_Tab is to
        // GNU; modifiers other than Shift stay on it.
        0xff09 | 0xfe20 if modifiers & SHIFT != 0 => return Some(named(modifiers & !SHIFT, "backtab")),
        // Backspace is DEL, but with Ctrl `C-backspace', a word's delete.
        0xff08 if modifiers & CTRL == 0 => return Some(CommandEvent::Character(with_bits(127, modifiers))),
        0xff08 => "backspace",
        // Tab, Return and Escape are the function keys `tab', `return' and
        // `escape'; `function-key-map' makes an unbound one TAB, RET or ESC
        // (simple.el).
        0xff09 => "tab", 0xff0d => "return", 0xff1b => "escape",
        0xff50 => "home", 0xff51 => "left", 0xff52 => "up", 0xff53 => "right", 0xff54 => "down",
        0xff55 => "prior", 0xff56 => "next", 0xff57 => "end", 0xffff => "delete", 0xff63 => "insert",
        0xffbe..=0xffe0 => return Some(named(modifiers, &format!("f{}", k - 0xffbe + 1))),
        _ => return None,
    };
    Some(named(modifiers, name))
}

/// A character typed with MODIFIERS, as keyboard.c `make_lispy_event`
/// makes it: Shift is already in the character, and with Ctrl a letter's
/// case follows Shift whatever caps lock says.
fn character(c: char, modifiers: u32) -> CommandEvent {
    if modifiers & CTRL != 0 {
        let c = if modifiers & SHIFT != 0 { single(c.to_uppercase()).unwrap_or(c) } else { single(c.to_lowercase()).unwrap_or(c) };
        let base = c.to_ascii_lowercase();
        if GUI_CONTROL_KEYS.contains(&base) {
            let shift = if c.is_ascii_uppercase() { SHIFT } else { 0 };
            return named((modifiers & !SHIFT) | shift, base.encode_utf8(&mut [0; 4]));
        }
        return CommandEvent::Character(with_bits(make_ctrl_char(i64::from(u32::from(c))), modifiers));
    }
    CommandEvent::Character(with_bits(i64::from(u32::from(c)), modifiers))
}

fn single(mut chars: impl Iterator<Item = char>) -> Option<char> {
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

/// keyboard.c `make_ctrl_char`: the control character Ctrl makes of C, or C
/// with the control bit where no ASCII code says it (C-SPC, C-?, C-%).
fn make_ctrl_char(c: i64) -> i64 {
    match c {
        0x40..=0x5f => (c & 0x1f) | if (0x41..=0x5a).contains(&c) { CHAR_SHIFT } else { 0 },
        0x61..=0x7a => c & 0x1f,
        0..=0x1f => c,
        _ => c | CHAR_CTRL,
    }
}

/// C with the modifier bits of MODIFIERS but Control and Shift, which the
/// character already says.
fn with_bits(c: i64, modifiers: u32) -> i64 {
    CHAR_BITS.iter().filter(|(mask, _)| modifiers & mask != 0).fold(c, |c, (_, bit)| c | bit)
}

/// The symbol event NAME with MODIFIERS, prefixed in GNU's order.
fn named(modifiers: u32, name: &str) -> CommandEvent {
    CommandEvent::Named(prefix(modifiers) + name)
}

/// MODIFIERS as GNU's event names prefix them.
fn prefix(modifiers: u32) -> String {
    [(ALT, "A-"), (CTRL, "C-"), (HYPER, "H-"), (META, "M-"), (SHIFT, "S-"), (SUPER, "s-")]
        .into_iter().filter(|(mask, _)| modifiers & mask != 0).map(|(_, label)| label).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(key: FrontendKey, modifiers: u32, pressed: bool) -> InputEvent {
        InputEvent::Key { key, modifiers, pressed, emacs_frame_id: 0 }
    }
    fn chr(c: char, modifiers: u32) -> CommandEvent { translate(key(FrontendKey::Character(c), modifiers, true)).unwrap() }
    fn sym(k: u32, modifiers: u32) -> CommandEvent { translate(key(FrontendKey::Keysym(k), modifiers, true)).unwrap() }
    fn named(name: &str) -> CommandEvent { CommandEvent::Named(name.into()) }

    #[test]
    fn a_platform_event_is_its_symbol() {
        assert_eq!(translate(key(FrontendKey::Event("ns-power-off"), 0, true)), Some(named("ns-power-off")));
    }

    #[test]
    fn control_backspace_keeps_its_word_delete_identity() {
        assert_eq!(sym(0xff08, CTRL), named("C-backspace"));
        assert_eq!(sym(0xff08, META), CommandEvent::Character((1 << 27) | 127));
    }

    #[test]
    fn native_unicode_modifiers_named_keys_and_releases() {
        assert_eq!(chr('Δ', 0), CommandEvent::Character('Δ' as i64));
        assert_eq!(sym(0x0100_03bb, 0), CommandEvent::Character('λ' as i64));
        assert_eq!(sym(0x65, CTRL), CommandEvent::Character(5));
        assert_eq!(chr('x', META), CommandEvent::Character((1 << 27) | i64::from(b'x')));
        assert_eq!(sym(0xff51, CTRL), named("C-left"));
        assert_eq!(sym(0xff08, 0), CommandEvent::Character(127));
        assert_eq!(sym(0xff0d, 0), named("return"));
        assert_eq!(sym(0xff0d, CTRL), named("C-return"));
        assert_eq!(chr('j', CTRL), CommandEvent::Character(10));
        assert_eq!(translate(key(FrontendKey::Keysym(0xffe1), 0, true)), None);
        assert_eq!(translate(key(FrontendKey::Character('x'), 0, false)), None);
    }

    /// Ctrl+m, Ctrl+i and Ctrl+[ are their own keys, not RET, TAB and ESC,
    /// with every other modifier in GNU's order; Shift shows as S- only on
    /// the letters, as `make_ctrl_char` gives it.
    #[test]
    fn control_m_i_and_bracket_are_their_own_keys() {
        assert_eq!(chr('m', CTRL), named("C-m"));
        assert_eq!(chr('i', CTRL), named("C-i"));
        assert_eq!(chr('[', CTRL), named("C-["));
        assert_eq!(sym(0x6d, CTRL), named("C-m"));
        assert_eq!(chr('M', CTRL | SHIFT), named("C-S-m"));
        assert_eq!(chr('m', CTRL | META), named("C-M-m"));
        assert_eq!(chr('I', CTRL | META | SHIFT), named("C-M-S-i"));
        assert_eq!(chr('m', CTRL | SUPER | ALT | HYPER), named("A-C-H-s-m"));
        assert_eq!(chr('[', CTRL | META), named("C-M-["));
        // Caps lock: an upper-case letter without Shift is the letter.
        assert_eq!(chr('M', CTRL), named("C-m"));
        // The other control characters stay as GNU's GUI makes them.
        assert_eq!(chr('h', CTRL), CommandEvent::Character(8));
        assert_eq!(chr('g', CTRL), CommandEvent::Character(7));
        assert_eq!(chr(']', CTRL), CommandEvent::Character(29));
        assert_eq!(chr('@', CTRL), CommandEvent::Character(0));
        // Return, Tab and Escape are the function keys.
        assert_eq!(sym(0xff0d, 0), named("return"));
        assert_eq!(sym(0xff1b, 0), named("escape"));
    }

    /// The Tab key is the function key `tab', with its modifiers; Shift+Tab
    /// is `backtab'.
    #[test]
    fn tab_is_the_tab_function_key() {
        assert_eq!(sym(0xff09, 0), named("tab"));
        assert_eq!(sym(0xff09, CTRL), named("C-tab"));
        assert_eq!(sym(0xff09, META), named("M-tab"));
        assert_eq!(sym(0xff09, SHIFT), named("backtab"));
        assert_eq!(sym(0xfe20, SHIFT | CTRL), named("C-backtab"));
    }

    /// Ctrl+Space and Ctrl+? are C-SPC and C-?, as GNU's GUI frames make
    /// them (`make_ctrl_char`), not the NUL and DEL a terminal sends; Shift
    /// stays only on a letter's control character.
    #[test]
    fn control_space_and_question_mark_keep_their_keys() {
        assert_eq!(chr(' ', CTRL), CommandEvent::Character((1 << 26) | 32));
        assert_eq!(chr('?', CTRL | SHIFT), CommandEvent::Character((1 << 26) | 63));
        assert_eq!(chr(' ', CTRL | META), CommandEvent::Character((1 << 27) | (1 << 26) | 32));
        assert_eq!(chr('%', CTRL | SHIFT), CommandEvent::Character((1 << 26) | i64::from(b'%')));
        assert_eq!(chr('_', CTRL | SHIFT), CommandEvent::Character(31));
        assert_eq!(chr('A', CTRL | SHIFT), CommandEvent::Character((1 << 25) | 1));
        assert_eq!(chr('λ', CTRL), CommandEvent::Character((1 << 26) | 'λ' as i64));
    }

    fn pointer_event(target_frame_id: u64, x: f32, y: f32, action: PointerAction) -> InputEvent {
        use romacs_display_runtime::thread_comm::{PointerPosition, PointerTarget};
        InputEvent::PositionedPointer(PositionedPointerInput {
            position: PointerPosition { x, y, target_frame_id },
            target: PointerTarget::Presented { presentation: 1 },
            action,
        })
    }

    #[test]
    fn native_coordinates_and_wheel_lines_truncate_toward_zero() {
        let event = pointer_event(1, -3.75, 4.75, PointerAction::Scroll {
            delta: ScrollDelta::Lines { x: 0.0, y: -1.75 }, modifiers: 0,
        });
        assert_eq!(translate(event), Some(CommandEvent::Pointer(PointerEvent {
            x: -3, y: 4, modifiers: String::new(), action: Action::Wheel { direction: "down", lines: 1 },
        })));
    }

    fn tracked(event: InputEvent) -> InputEvent {
        InputEvent::Tracked {
            delivery: romacs_display_protocol::input_progress::InputDelivery::new(),
            event: Box::new(event),
        }
    }

    fn snapshot(id: u64, tab_bar_height: Option<u32>) -> romacs_layout_input::FrameSnapshot {
        romacs_layout_input::FrameSnapshot {
            id,
            font_selection: romacs_layout_input::FontSelectionState::default(),
            font_alternatives: romacs_layout_input::FontAlternativeState::default(),
            fontsets: std::sync::Arc::default(),
            no_font: romacs_layout_input::NoFont::default(),
            width: 800,
            height: 600,
            background_alpha: 1.0,
            children: vec![],
            tab_bar: tab_bar_height.map(|height| romacs_layout_input::TabBarSnapshot {
                height,
                face: romacs_layout_input::FaceHandle::default(),
                faces: vec![],
                text: romacs_layout_input::TextSlice { extends: vec![], utf8: String::new(), face_runs: vec![], raw: vec![] },
            }),
            chrome: romacs_layout_input::FrameChrome::default(),
            pane_headers: None,
            windows: vec![],
        }
    }

    #[test]
    fn event_root_extracts_frame_ids_across_tracked_and_window_events() {
        let k = InputEvent::Key { key: FrontendKey::Character('a'), modifiers: 0, pressed: true, emacs_frame_id: 2 };
        let p = pointer_event(4, 10.0, 20.0, PointerAction::Button { button: 1, pressed: true, modifiers: 0 });
        let resize = InputEvent::WindowResize { width: 500, height: 400, scale_factor: 1.0, emacs_frame_id: 3 };
        let close = InputEvent::WindowClose { emacs_frame_id: 5 };
        let focus = InputEvent::WindowFocus { focused: true, emacs_frame_id: 6 };
        let activated = InputEvent::PresentationActivated { presentation: 1, emacs_frame_id: 7 };
        assert_eq!(event_root(&k), Some(2));
        assert_eq!(event_root(&tracked(k)), Some(2));
        assert_eq!(event_root(&p), Some(4));
        assert_eq!(event_root(&tracked(p)), Some(4));
        assert_eq!(event_root(&resize), Some(3));
        assert_eq!(event_root(&close), Some(5));
        assert_eq!(event_root(&tracked(focus)), Some(6));
        assert_eq!(event_root(&activated), Some(7));
        assert_eq!(event_root(&InputEvent::WindowClose { emacs_frame_id: 0 }), None);
        assert_eq!(event_root(&pointer_event(0, 1.0, 2.0, PointerAction::Move { modifiers: 0 })), None);
        assert_eq!(event_root(&InputEvent::SurfaceStreamEnded {
            stream_id: 9,
            reason: romacs_display_protocol::SurfaceStreamEnd::Closed,
        }), None);
    }

    #[test]
    fn pointer_routing_uses_frame_id_and_excludes_child_overlays() {
        let frame2 = snapshot(2, Some(24));
        let motion = tracked(pointer_event(2, 40.0, 50.0, PointerAction::Move { modifiers: 0 }));
        assert!(!reaches_reader(&motion, Some(&frame2), false));
        assert!(reaches_reader(&motion, Some(&frame2), true));
        let press = |fid, y| pointer_event(fid, 40.0, y, PointerAction::Button { button: 1, pressed: true, modifiers: 0 });
        let release = |fid, y| pointer_event(fid, 40.0, y, PointerAction::Button { button: 1, pressed: false, modifiers: 0 });
        let wheel = |fid| pointer_event(fid, 40.0, 50.0, PointerAction::Scroll { delta: ScrollDelta::Lines { x: 0.0, y: -1.0 }, modifiers: 0 });
        assert!(on_window(&press(2, 50.0), Some(&frame2)));
        assert!(on_window(&tracked(press(2, 50.0)), Some(&frame2)));
        assert!(!on_window(&press(2, 10.0), Some(&frame2)), "tab bar is excluded");
        assert!(!on_window(&press(3, 50.0), Some(&frame2)), "child overlay is excluded");
        assert!(!on_window(&press(3, 50.0), None), "unmatched child overlay is excluded");
        assert!(reaches_reader(&tracked(press(2, 50.0)), Some(&frame2), false));
        assert!(!reaches_reader(&press(3, 50.0), Some(&frame2), false));
        assert!(releases(&tracked(release(3, 50.0))));
        assert!(reaches_reader(&tracked(release(3, 50.0)), None, true));
        assert!(!reaches_reader(&tracked(release(3, 50.0)), None, false));
        assert_eq!(
            translate_pointer(&tracked(press(2, 50.0)), Some(&frame2)),
            Some(CommandEvent::Pointer(PointerEvent { x: 40, y: 50, modifiers: String::new(), action: Action::Press(1) })),
        );
        assert_eq!(
            translate_pointer(&wheel(2), Some(&frame2)),
            Some(CommandEvent::Pointer(PointerEvent { x: 40, y: 50, modifiers: String::new(), action: Action::Wheel { direction: "down", lines: 1 } })),
        );
        assert_eq!(translate_pointer(&press(3, 50.0), Some(&frame2)), None);
        assert_eq!(
            translate_pointer(&tracked(release(3, 50.0)), None),
            Some(CommandEvent::Pointer(PointerEvent { x: -1, y: -1, modifiers: String::new(), action: Action::Release(1) })),
        );
        assert_eq!(
            translate(press(2, 50.0)),
            Some(CommandEvent::Pointer(PointerEvent { x: 40, y: 50, modifiers: String::new(), action: Action::Press(1) })),
        );
        assert_eq!(translate(press(0, 50.0)), None);
    }
}

#[cfg(test)]
#[path = "native_pointer_tests.rs"]
mod pointer_tests;

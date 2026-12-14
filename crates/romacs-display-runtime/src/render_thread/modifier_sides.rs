//! A Mac keyboard's modifier keys, as the modifier policies Lisp ships
//! (`romacs_display_protocol::modifier_policy`) make them Emacs modifiers.
//!
//! `AppKit` says which side of each family is down (`NX_DEVICE*KEYMASK`),
//! and winit carries that in `Modifiers`' per-side states, so each change
//! cooks at once, for an ordinary key, a function key and a click alike.
//! The policy also says which Option keys compose characters: winit
//! rewrites an Option chord's characters to the key's own unless that
//! Option key's value is `none` (`OptionAsAlt`), so Option+x arrives as x
//! with the modifier, and Option+e as the dead key that makes é. A Command
//! key whose value is `none` is the system's: its chords are no keys for
//! Emacs, and the application menu keeps Command+Q and Command+H.

use romacs_display_protocol::TransportModifierBit;
use romacs_display_protocol::modifier_policy::{
    EventKind, ModifierPolicies, ModifierPolicy, ModifierSideState, RawModifiers,
};
use winit::event::Modifiers;
use winit::keyboard::{KeyCode, ModifiersKeyState};

use super::input::EdgeFamilies;

/// The families of MODS held, each with the sides `AppKit` reported: a family
/// whose aggregate flag is down with neither side reported is `Unknown`, so
/// the policy takes its left value, as GNU does (`src/nsterm.m:387-391`).
pub(super) fn raw_modifiers(mods: Modifiers) -> RawModifiers {
    let state = mods.state();
    let sides = |down: bool, left: ModifiersKeyState, right: ModifiersKeyState| {
        let (left, right) = (left == ModifiersKeyState::Pressed, right == ModifiersKeyState::Pressed);
        down.then_some(match (left, right) {
            (true, true) => ModifierSideState::Both,
            (true, false) => ModifierSideState::LeftOnly,
            (false, true) => ModifierSideState::RightOnly,
            (false, false) => ModifierSideState::Unknown,
        })
    };
    RawModifiers {
        shift: state.shift_key(),
        control: sides(state.control_key(), mods.lcontrol_state(), mods.rcontrol_state()),
        // winit's META is the Command key on macOS, its ALT the Option key.
        command: sides(state.meta_key(), mods.lsuper_state(), mods.rsuper_state()),
        option: sides(state.alt_key(), mods.lalt_state(), mods.ralt_state()),
    }
}

/// What the modifiers held cook to for a function key and a click: `None`
/// while that kind's policy is the ordinary key's, whose mask then serves.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct KindMasks {
    function: Option<u32>,
    mouse: Option<u32>,
}

impl KindMasks {
    /// The mask for an event of KIND, when it differs from an ordinary key's.
    pub(super) const fn of(self, kind: EventKind) -> Option<u32> {
        match kind {
            EventKind::Ordinary => None,
            EventKind::Function => self.function,
            EventKind::Mouse => self.mouse,
        }
    }
}

/// RAW cooked by POLICIES: an ordinary key's mask, and the other kinds'.
pub(super) fn cook(policies: &ModifierPolicies, raw: RawModifiers) -> (u32, KindMasks) {
    let other = |policy: &ModifierPolicy| (*policy != policies.ordinary).then(|| policy.cook(raw));
    let kinds = KindMasks { function: other(&policies.function), mouse: other(&policies.mouse) };
    (policies.ordinary.cook(raw), kinds)
}

/// The modifier each modifier key stands for in a key edge, as POLICY, an
/// ordinary key's, makes it: none for a side whose value is `none`.
pub(super) fn edge_families(policy: ModifierPolicy) -> EdgeFamilies {
    [
        (KeyCode::ShiftLeft, Some(TransportModifierBit::Shift)),
        (KeyCode::ShiftRight, Some(TransportModifierBit::Shift)),
        (KeyCode::ControlLeft, policy.control.left),
        (KeyCode::ControlRight, policy.control.right),
        (KeyCode::AltLeft, policy.option.left),
        (KeyCode::AltRight, policy.option.right),
        (KeyCode::MetaLeft, policy.command.left),
        (KeyCode::MetaRight, policy.command.right),
    ]
}

#[cfg(target_os = "macos")]
mod appkit {
    use super::super::RenderApp;
    use romacs_display_protocol::modifier_policy::{EventKind, ModifierPolicies, OptionAsAltShape};
    use winit::keyboard::Key;
    use winit::platform::macos::{OptionAsAlt, WindowExtMacOS};
    use winit::window::Window;

    /// WINDOW composes characters with the Option keys SHAPE leaves out.
    fn apply_option_as_alt(window: &dyn Window, shape: OptionAsAltShape) {
        window.set_option_as_alt(match shape {
            OptionAsAltShape::None => OptionAsAlt::None,
            OptionAsAltShape::LeftOnly => OptionAsAlt::OnlyLeft,
            OptionAsAltShape::RightOnly => OptionAsAlt::OnlyRight,
            OptionAsAltShape::Both => OptionAsAlt::Both,
        });
    }

    impl RenderApp {
        /// MODS are held now: the modifiers each key and click carries from
        /// here on.
        pub(in crate::render_thread) fn note_held_modifiers(&mut self, mods: winit::event::Modifiers) {
            self.held_modifiers = mods;
            (self.modifiers, self.kind_masks) = super::cook(&self.modifier_policies, super::raw_modifiers(mods));
        }

        /// The modifiers held, cooked for an event of KIND, where its policy
        /// is not an ordinary key's.
        pub(in crate::render_thread) fn kind_modifiers(&self, kind: EventKind) -> Option<u32> {
            self.kind_masks.of(kind)
        }

        /// The modifier each modifier key's edge stands for.
        pub(in crate::render_thread) fn edge_families(&self) -> crate::render_thread::input::EdgeFamilies {
            super::edge_families(self.modifier_policies.ordinary)
        }

        /// Whether LOGICAL, pressed or let go with the modifiers held, is a
        /// Command chord whose Command key is `none`: the system's, and no
        /// key for Emacs.
        pub(in crate::render_thread) fn key_is_the_systems(&self, logical: &Key) -> bool {
            let kind = Self::translate_key_input(logical).map_or(EventKind::Ordinary, super::super::input::key_kind);
            self.modifier_policies.of(kind).command_is_the_systems(super::raw_modifiers(self.held_modifiers))
        }

        /// POLICIES are the keyboard's from now on: the modifiers held cook
        /// by them, the application menu keeps its Command keys as they
        /// say, and every window, and each one made later, composes with
        /// the Option keys they leave out.
        pub(in crate::render_thread) fn set_modifier_policy(&mut self, policies: ModifierPolicies) {
            self.modifier_policies = policies;
            self.note_held_modifiers(self.held_modifiers);
            self.sync_menu_keys();
            let shape = policies.ordinary.option_as_alt_shape();
            self.frame_windows.for_each_top_level_window(|window_state| {
                if let Some(window) = window_state.lifecycle.window() {
                    apply_option_as_alt(window.as_ref(), shape);
                }
            });
        }

        /// The application menu's Command keys are Emacs's or the menu's,
        /// as the policies say. AppKit makes the menu as it finishes
        /// launching: until then there is none to take, and a later call
        /// takes it.
        fn sync_menu_keys(&mut self) {
            if self.menu_keys.as_ref().is_none_or(crate::macos_app::MenuKeys::is_empty) {
                self.menu_keys = Some(crate::macos_app::MenuKeys::take());
            }
            if let Some(keys) = self.menu_keys.as_mut() {
                keys.release(!self.modifier_policies.menu_keeps_command_keys());
            }
        }

        /// WINDOW, just made, composes as the policy says; the menu, made
        /// by now, gives its Command keys as the policy says.
        pub(in crate::render_thread) fn apply_option_key_policy(&mut self, window: &dyn Window) {
            apply_option_as_alt(window, self.modifier_policies.ordinary.option_as_alt_shape());
            self.sync_menu_keys();
        }
    }
}

#[cfg(test)]
#[path = "tests/modifier_sides_test.rs"]
mod tests;

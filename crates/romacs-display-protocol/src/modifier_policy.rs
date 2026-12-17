//! What each modifier key of a Mac keyboard is to Emacs: GNU's NS modifier
//! variables (`ns-command-modifier`, `ns-right-command-modifier`,
//! `ns-alternate-modifier`, `ns-right-alternate-modifier`,
//! `ns-control-modifier`, `ns-right-control-modifier`) as a value.
//!
//! GNU reads the variables at every key event and converts the window
//! server's flags with `ev_modifiers_helper` (`src/nsterm.m:371-395`). The
//! display cannot read Lisp per event, so Lisp resolves the variables once
//! per change (a right side's `left` to its left side's value, `none` to no
//! modifier) into a [`ModifierPolicy`], and the display cooks each change of
//! the held modifiers with [`ModifierPolicy::cook`].
//!
//! When the window server cannot tell which side of a family is down, the
//! left side's value applies (`nsterm.m:387-391`).
//!
//! A variable's value may differ by the kind of event, as GNU's plist form
//! `(:ordinary V :function V :mouse V)` says (`mod_of_kind`): Lisp resolves
//! one [`ModifierPolicy`] for each [`EventKind`], together
//! [`ModifierPolicies`].

use crate::TransportModifierBit;

/// Which keys of one modifier family are down.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ModifierSideState {
    /// Down, but the window server did not say which side.
    #[default]
    Unknown,
    LeftOnly,
    RightOnly,
    Both,
}

/// The modifier keys held, as the window server reports them: `None` for a
/// family none of whose keys is down.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct RawModifiers {
    pub shift: bool,
    pub control: Option<ModifierSideState>,
    pub command: Option<ModifierSideState>,
    pub option: Option<ModifierSideState>,
}

/// The Emacs modifier each side of one family stands for; `None` is GNU's
/// `none`: the key adds no modifier and keeps its own meaning (an Option
/// key then composes characters).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ModifierFamily {
    pub left: Option<TransportModifierBit>,
    pub right: Option<TransportModifierBit>,
}

impl ModifierFamily {
    /// Both sides alike, as a plain symbol and a right side of `left` make
    /// them.
    #[must_use]
    pub const fn both(value: Option<TransportModifierBit>) -> Self {
        Self { left: value, right: value }
    }

    /// The mask the family's keys held as SIDE cook to: GNU parses the
    /// right side and then the left, so with both down the two OR together.
    const fn bits(self, side: Option<ModifierSideState>) -> u32 {
        let Some(side) = side else { return 0 };
        match side {
            ModifierSideState::Unknown | ModifierSideState::LeftOnly => mask(self.left),
            ModifierSideState::RightOnly => mask(self.right),
            ModifierSideState::Both => mask(self.left) | mask(self.right),
        }
    }
}

const fn mask(value: Option<TransportModifierBit>) -> u32 {
    match value {
        Some(bit) => bit.mask(),
        None => 0,
    }
}

/// Which Option keys the window server should treat as a bare modifier
/// rather than compose characters with (winit's `OptionAsAlt`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OptionAsAltShape {
    None,
    LeftOnly,
    RightOnly,
    Both,
}

/// The modifier families of a Mac keyboard and what each side means.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ModifierPolicy {
    pub command: ModifierFamily,
    pub option: ModifierFamily,
    pub control: ModifierFamily,
}

impl Default for ModifierPolicy {
    /// GNU's NS defaults (`syms_of_nsterm`, `src/nsterm.m:11576-11643`):
    /// Command is super, Option meta, Control control, and every right
    /// side follows its left.
    fn default() -> Self {
        Self {
            command: ModifierFamily::both(Some(TransportModifierBit::Super)),
            option: ModifierFamily::both(Some(TransportModifierBit::Meta)),
            control: ModifierFamily::both(Some(TransportModifierBit::Ctrl)),
        }
    }
}

impl ModifierPolicy {
    /// The transport mask of RAW, the modifier keys held.
    #[must_use]
    pub const fn cook(&self, raw: RawModifiers) -> u32 {
        let shift = if raw.shift { TransportModifierBit::Shift.mask() } else { 0 };
        shift | self.control.bits(raw.control) | self.command.bits(raw.command) | self.option.bits(raw.option)
    }

    /// The Option keys that stand for a modifier: those the window server
    /// must not compose characters with, so Option+x arrives as x with the
    /// modifier, as GNU reads `charactersIgnoringModifiers` for a chord.
    /// An Option key whose value is `none` keeps composing (é, €, ¥).
    #[must_use]
    pub const fn option_as_alt_shape(&self) -> OptionAsAltShape {
        match (self.option.left.is_some(), self.option.right.is_some()) {
            (true, true) => OptionAsAltShape::Both,
            (true, false) => OptionAsAltShape::LeftOnly,
            (false, true) => OptionAsAltShape::RightOnly,
            (false, false) => OptionAsAltShape::None,
        }
    }

    /// Whether RAW holds a Command key that is no modifier (`none`): the
    /// chord then keeps the system's meaning, and is no key for Emacs.
    #[must_use]
    pub const fn command_is_the_systems(&self, raw: RawModifiers) -> bool {
        raw.command.is_some() && self.command.bits(raw.command) == 0
    }
}

/// The kinds of event a modifier key's value may differ for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EventKind {
    /// A key that types a character.
    Ordinary,
    /// A function key: arrows, F-keys, Home, Delete and the like.
    Function,
    /// A mouse click or wheel.
    Mouse,
}

/// One [`ModifierPolicy`] for each [`EventKind`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ModifierPolicies {
    pub ordinary: ModifierPolicy,
    pub function: ModifierPolicy,
    pub mouse: ModifierPolicy,
}

impl ModifierPolicies {
    /// POLICY for every kind of event, as plain symbols make it.
    #[must_use]
    pub const fn uniform(policy: ModifierPolicy) -> Self {
        Self { ordinary: policy, function: policy, mouse: policy }
    }

    /// The policy for events of KIND.
    #[must_use]
    pub const fn of(&self, kind: EventKind) -> &ModifierPolicy {
        match kind {
            EventKind::Ordinary => &self.ordinary,
            EventKind::Function => &self.function,
            EventKind::Mouse => &self.mouse,
        }
    }

    /// Whether the application menu keeps its Command keys (Command+Q,
    /// Command+H): while each Command key is super or `none` for an
    /// ordinary key, a menu's chord is the system's, as in GNU's NS port;
    /// otherwise Command+Q is a chord for Emacs (M-q with Command meta).
    #[must_use]
    pub const fn menu_keeps_command_keys(&self) -> bool {
        const fn systems(value: Option<TransportModifierBit>) -> bool {
            matches!(value, None | Some(TransportModifierBit::Super))
        }
        systems(self.ordinary.command.left) && systems(self.ordinary.command.right)
    }
}

#[cfg(test)]
#[path = "tests/modifier_policy_test.rs"]
mod tests;

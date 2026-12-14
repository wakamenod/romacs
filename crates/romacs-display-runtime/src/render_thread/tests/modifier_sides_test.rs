use super::*;
use romacs_display_protocol::TransportModifierBit::{Ctrl, Hyper, Meta, Shift, Super};
use romacs_display_protocol::modifier_policy::{ModifierFamily, ModifierPolicy};
use winit::keyboard::{ModifiersKeys, ModifiersState};

/// What `AppKit` reports with KEYS held: the aggregate flags and each side.
fn held(keys: ModifiersKeys) -> Modifiers {
    let mut state = ModifiersState::empty();
    state.set(ModifiersState::SHIFT, keys.intersects(ModifiersKeys::LSHIFT | ModifiersKeys::RSHIFT));
    state.set(ModifiersState::CONTROL, keys.intersects(ModifiersKeys::LCONTROL | ModifiersKeys::RCONTROL));
    state.set(ModifiersState::ALT, keys.intersects(ModifiersKeys::LALT | ModifiersKeys::RALT));
    state.set(ModifiersState::META, keys.intersects(ModifiersKeys::LMETA | ModifiersKeys::RMETA));
    Modifiers::new(state, keys)
}

fn cooked(policy: ModifierPolicy, keys: ModifiersKeys) -> u32 {
    policy.cook(raw_modifiers(held(keys)))
}

/// `(setq mac-command-modifier 'meta mac-option-modifier 'super)`.
fn command_meta_option_super() -> ModifierPolicy {
    ModifierPolicy {
        command: ModifierFamily::both(Some(Meta)),
        option: ModifierFamily::both(Some(Super)),
        ..ModifierPolicy::default()
    }
}

#[test]
fn gnu_defaults_make_command_super_and_option_meta() {
    let policy = ModifierPolicy::default();
    assert_eq!(cooked(policy, ModifiersKeys::LMETA), Super.mask());
    assert_eq!(cooked(policy, ModifiersKeys::RMETA), Super.mask());
    assert_eq!(cooked(policy, ModifiersKeys::LALT), Meta.mask());
    assert_eq!(cooked(policy, ModifiersKeys::LCONTROL | ModifiersKeys::LSHIFT), Ctrl.mask() | Shift.mask());
    assert_eq!(cooked(policy, ModifiersKeys::empty()), 0);
}

#[test]
fn command_meta_and_option_super_both_work() {
    let policy = command_meta_option_super();
    assert_eq!(cooked(policy, ModifiersKeys::LMETA), Meta.mask(), "Cmd-x is M-x");
    assert_eq!(cooked(policy, ModifiersKeys::RMETA), Meta.mask());
    assert_eq!(cooked(policy, ModifiersKeys::LALT), Super.mask(), "Option-x is s-x");
    assert_eq!(
        cooked(policy, ModifiersKeys::LMETA | ModifiersKeys::LCONTROL),
        Meta.mask() | Ctrl.mask(),
        "Cmd-Ctrl-x is C-M-x"
    );
}

#[test]
fn a_right_option_of_none_adds_no_modifier_so_it_composes() {
    let policy = ModifierPolicy {
        option: ModifierFamily { left: Some(Meta), right: None },
        ..ModifierPolicy::default()
    };
    assert_eq!(cooked(policy, ModifiersKeys::RALT), 0);
    assert_eq!(cooked(policy, ModifiersKeys::LALT), Meta.mask());
    assert_eq!(cooked(policy, ModifiersKeys::LALT | ModifiersKeys::RALT), Meta.mask());
}

#[test]
fn each_side_cooks_by_its_own_value() {
    let policy = ModifierPolicy {
        command: ModifierFamily { left: Some(Super), right: Some(Hyper) },
        control: ModifierFamily { left: Some(Ctrl), right: Some(Meta) },
        ..ModifierPolicy::default()
    };
    assert_eq!(cooked(policy, ModifiersKeys::RMETA), Hyper.mask());
    assert_eq!(cooked(policy, ModifiersKeys::LMETA | ModifiersKeys::RMETA), Super.mask() | Hyper.mask());
    assert_eq!(cooked(policy, ModifiersKeys::RCONTROL), Meta.mask());
}

#[test]
fn a_family_down_with_no_side_reported_takes_the_left_value() {
    let policy = ModifierPolicy {
        command: ModifierFamily { left: Some(Super), right: Some(Hyper) },
        ..ModifierPolicy::default()
    };
    let aggregate_only = Modifiers::from(ModifiersState::META);
    assert_eq!(raw_modifiers(aggregate_only).command, Some(ModifierSideState::Unknown));
    assert_eq!(policy.cook(raw_modifiers(aggregate_only)), Super.mask());
}

#[test]
fn gnu_defaults_give_key_edges_the_families_of_other_systems() {
    assert_eq!(edge_families(ModifierPolicy::default()), crate::render_thread::input::MODIFIER_KEYS);
}

#[test]
fn key_edges_follow_the_policy() {
    let families = edge_families(ModifierPolicy {
        command: ModifierFamily { left: Some(Meta), right: None },
        option: ModifierFamily::both(Some(Super)),
        ..ModifierPolicy::default()
    });
    let family = |code| families.iter().find(|(key, _)| *key == code).map(|(_, bit)| *bit);
    assert_eq!(family(KeyCode::MetaLeft), Some(Some(Meta)));
    assert_eq!(family(KeyCode::MetaRight), Some(None));
    assert_eq!(family(KeyCode::AltRight), Some(Some(Super)));
    assert_eq!(family(KeyCode::ControlLeft), Some(Some(Ctrl)));
}

#[test]
fn function_keys_and_clicks_cook_by_their_own_policy_only_where_it_differs() {
    use romacs_display_protocol::modifier_policy::{EventKind, ModifierPolicies};
    let option = held(ModifiersKeys::LALT);
    let uniform = ModifierPolicies::default();
    assert_eq!(cook(&uniform, raw_modifiers(option)), (Meta.mask(), KindMasks::default()));
    let policies = ModifierPolicies {
        ordinary: ModifierPolicy { option: ModifierFamily::both(None), ..ModifierPolicy::default() },
        ..ModifierPolicies::default()
    };
    let (ordinary, kinds) = cook(&policies, raw_modifiers(option));
    assert_eq!(ordinary, 0, "Option composes for a character");
    assert_eq!(kinds.of(EventKind::Function), Some(Meta.mask()), "and is meta for an arrow");
    assert_eq!(kinds.of(EventKind::Mouse), Some(Meta.mask()), "and for a click");
    assert_eq!(kinds.of(EventKind::Ordinary), None);
}

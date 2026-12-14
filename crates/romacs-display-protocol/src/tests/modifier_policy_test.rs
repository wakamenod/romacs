use super::*;
use crate::TransportModifierBit::{Alt, Ctrl, Hyper, Meta, Shift, Super};

fn held(command: Option<ModifierSideState>, option: Option<ModifierSideState>) -> RawModifiers {
    RawModifiers { command, option, ..RawModifiers::default() }
}

#[test]
fn gnu_defaults_make_command_super_and_option_meta() {
    let policy = ModifierPolicy::default();
    assert_eq!(policy.cook(held(Some(ModifierSideState::LeftOnly), None)), Super.mask());
    assert_eq!(policy.cook(held(None, Some(ModifierSideState::RightOnly))), Meta.mask());
    let control = RawModifiers { control: Some(ModifierSideState::Unknown), shift: true, ..RawModifiers::default() };
    assert_eq!(policy.cook(control), Ctrl.mask() | Shift.mask());
    assert_eq!(policy.option_as_alt_shape(), OptionAsAltShape::Both);
}

#[test]
fn command_meta_and_option_super_swap_both_directions() {
    let policy = ModifierPolicy {
        command: ModifierFamily::both(Some(Meta)),
        option: ModifierFamily::both(Some(Super)),
        ..ModifierPolicy::default()
    };
    assert_eq!(policy.cook(held(Some(ModifierSideState::LeftOnly), None)), Meta.mask());
    assert_eq!(policy.cook(held(Some(ModifierSideState::RightOnly), None)), Meta.mask());
    assert_eq!(policy.cook(held(None, Some(ModifierSideState::LeftOnly))), Super.mask());
    assert_eq!(policy.option_as_alt_shape(), OptionAsAltShape::Both);
}

#[test]
fn an_option_side_of_none_composes_and_adds_nothing() {
    let policy = ModifierPolicy {
        option: ModifierFamily { left: Some(Meta), right: None },
        ..ModifierPolicy::default()
    };
    assert_eq!(policy.cook(held(None, Some(ModifierSideState::RightOnly))), 0);
    assert_eq!(policy.cook(held(None, Some(ModifierSideState::LeftOnly))), Meta.mask());
    assert_eq!(policy.option_as_alt_shape(), OptionAsAltShape::LeftOnly);
    let none = ModifierPolicy { option: ModifierFamily::both(None), ..ModifierPolicy::default() };
    assert_eq!(none.option_as_alt_shape(), OptionAsAltShape::None);
    let right = ModifierPolicy { option: ModifierFamily { left: None, right: Some(Alt) }, ..ModifierPolicy::default() };
    assert_eq!(right.option_as_alt_shape(), OptionAsAltShape::RightOnly);
}

#[test]
fn an_unknown_side_takes_the_left_value_and_both_sides_or() {
    let policy = ModifierPolicy {
        command: ModifierFamily { left: Some(Super), right: Some(Hyper) },
        ..ModifierPolicy::default()
    };
    assert_eq!(policy.cook(held(Some(ModifierSideState::Unknown), None)), Super.mask());
    assert_eq!(policy.cook(held(Some(ModifierSideState::RightOnly), None)), Hyper.mask());
    assert_eq!(policy.cook(held(Some(ModifierSideState::Both), None)), Super.mask() | Hyper.mask());
}

#[test]
fn a_command_key_of_none_leaves_the_chord_to_the_system() {
    let none = ModifierPolicy { command: ModifierFamily { left: None, right: Some(Meta) }, ..ModifierPolicy::default() };
    assert!(none.command_is_the_systems(held(Some(ModifierSideState::LeftOnly), None)));
    assert!(none.command_is_the_systems(held(Some(ModifierSideState::Unknown), None)));
    assert!(!none.command_is_the_systems(held(Some(ModifierSideState::RightOnly), None)));
    assert!(!none.command_is_the_systems(held(None, Some(ModifierSideState::LeftOnly))));
    assert!(!ModifierPolicy::default().command_is_the_systems(held(Some(ModifierSideState::LeftOnly), None)));
}

#[test]
fn the_menu_keeps_its_command_keys_while_command_is_super_or_none() {
    let with = |command| ModifierPolicies::uniform(ModifierPolicy { command, ..ModifierPolicy::default() });
    assert!(ModifierPolicies::default().menu_keeps_command_keys());
    assert!(with(ModifierFamily::both(None)).menu_keeps_command_keys());
    assert!(with(ModifierFamily { left: Some(Super), right: None }).menu_keeps_command_keys());
    assert!(!with(ModifierFamily::both(Some(Meta))).menu_keeps_command_keys());
    assert!(!with(ModifierFamily { left: Some(Super), right: Some(Hyper) }).menu_keeps_command_keys());
}

#[test]
fn each_kind_of_event_cooks_by_its_own_policy() {
    let policies = ModifierPolicies {
        function: ModifierPolicy { option: ModifierFamily::both(Some(Alt)), ..ModifierPolicy::default() },
        mouse: ModifierPolicy { option: ModifierFamily::both(None), ..ModifierPolicy::default() },
        ..ModifierPolicies::default()
    };
    let option = held(None, Some(ModifierSideState::LeftOnly));
    assert_eq!(policies.of(EventKind::Ordinary).cook(option), Meta.mask());
    assert_eq!(policies.of(EventKind::Function).cook(option), Alt.mask());
    assert_eq!(policies.of(EventKind::Mouse).cook(option), 0);
}

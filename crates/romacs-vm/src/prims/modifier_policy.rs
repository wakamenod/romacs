//! GNU src/nsterm.m's modifier variables: what each modifier key of a Mac
//! keyboard is to Emacs. Lisp resolves the variables (lisp/ui/romacs-macos.el)
//! and the display cooks each key's modifiers by them
//! (romacs-display-protocol `modifier_policy`).
#![expect(clippy::unnecessary_wraps, reason = "a leaf primitive's body returns Out; telling the display its policy cannot fail")]
use super::{Leaf, Value};
use romacs_display_protocol::TransportModifierBit;
use romacs_display_protocol::modifier_policy::{EventKind, ModifierFamily, ModifierPolicies, ModifierPolicy};

// Tell the display what each Mac modifier key is to Emacs: COMMAND,
// RIGHT-COMMAND, OPTION, RIGHT-OPTION, CONTROL and RIGHT-CONTROL, each a
// value of GNU's NS modifier variables: a modifier's symbol, as
// `parse_solitary_modifier' reads it (`control', `meta', `M', ...), or a
// plist giving one for each kind of event (`:ordinary', `:function',
// `:mouse').  Anything else, `none' among it, makes that key no modifier.
// Return t when the display honours the policy, which only macOS's does,
// nil otherwise or without a display.
defsubr! { name = "romacs--set-modifier-policy", gnu = "romacs:display", effect = Global,
fn set_modifier_policy(cx, command: Value, right_command: Value, option: Value, right_option: Value, control: Value, right_control: Value) {
    let values = [command, right_command, option, right_option, control, right_control];
    let mut kinds = [ModifierPolicy::default(); 3];
    for (policy, kind) in kinds.iter_mut().zip([EventKind::Ordinary, EventKind::Function, EventKind::Mouse]) {
        let mut bits = [None; 6];
        for (bit, value) in bits.iter_mut().zip(values) {
            let value = value_of_kind(cx, value, kind);
            *bit = modifier(cx, value);
        }
        *policy = ModifierPolicy {
            command: ModifierFamily { left: bits[0], right: bits[1] },
            option: ModifierFamily { left: bits[2], right: bits[3] },
            control: ModifierFamily { left: bits[4], right: bits[5] },
        };
    }
    let [ordinary, function, mouse] = kinds;
    let policies = ModifierPolicies { ordinary, function, mouse };
    let honoured = cx.vm_mut().with_window_system_host(|host| host.set_modifier_policy(policies)).unwrap_or(false);
    Ok(if honoured { Value::TRUE } else { Value::NIL })
}}

/// VALUE for events of KIND, as GNU's `mod_of_kind` (src/nsterm.m) reads
/// it: a symbol stands for every kind, a plist names one for each, and a
/// kind it leaves out is nil.
fn value_of_kind(cx: &mut Leaf<'_>, value: Value, kind: EventKind) -> Value {
    if cx.pair(value).is_none() {
        return value;
    }
    let key = cx.intern(match kind {
        EventKind::Ordinary => ":ordinary",
        EventKind::Function => ":function",
        EventKind::Mouse => ":mouse",
    });
    let mut plist = value;
    while let Some((property, rest)) = cx.pair(plist) {
        let Some((found, rest)) = cx.pair(rest) else { break };
        if property == key {
            return found;
        }
        plist = rest;
    }
    Value::NIL
}

/// The modifier VALUE names, as `parse_solitary_modifier` (src/keyboard.c)
/// reads it: a full name or GNU's single letter. Anything else is no
/// modifier.
fn modifier(cx: &Leaf<'_>, value: Value) -> Option<TransportModifierBit> {
    if !cx.is_symbol(value) {
        return None;
    }
    match cx.symbol_name(value).ok()?.as_str() {
        "control" | "ctrl" | "C" => Some(TransportModifierBit::Ctrl),
        "meta" | "M" => Some(TransportModifierBit::Meta),
        "alt" | "A" => Some(TransportModifierBit::Alt),
        "hyper" | "H" => Some(TransportModifierBit::Hyper),
        "super" | "s" => Some(TransportModifierBit::Super),
        "shift" | "S" => Some(TransportModifierBit::Shift),
        _ => None,
    }
}

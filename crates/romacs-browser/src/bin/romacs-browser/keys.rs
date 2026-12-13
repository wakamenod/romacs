//! A session's key press as CEF's key events: one logical press becomes
//! RAWKEYDOWN, CHAR when it types text CEF can carry in one UTF-16 unit,
//! and KEYUP; other text is inserted through CDP `Input.insertText`. A
//! press carrying Chromium editing commands goes through CDP
//! `Input.dispatchKeyEvent`.

use cef::{BrowserHost, ImplBrowserHost, KeyEvent, KeyEventType};
use romacs_browser_proto::modifier;

/// CEF's event flags for a press's MODS.
pub fn flags(mods: u8) -> u32 {
    let flag = |bit: u8, cef: u32| if mods & bit != 0 { cef } else { 0 };
    // EVENTFLAG_SHIFT_DOWN, EVENTFLAG_CONTROL_DOWN, EVENTFLAG_ALT_DOWN.
    flag(modifier::SHIFT, 2) | flag(modifier::CONTROL, 4) | flag(modifier::ALT, 8)
}

/// The X11 keycode (evdev's plus 8) of the US-layout key with the Windows
/// key code KEY, 0 for a key with none; Chromium reads the physical key
/// (the DOM `code`) from it.
#[cfg(not(target_os = "macos"))]
fn native_code(key: u16) -> i32 {
    const LETTERS: [i32; 26] = [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44];
    let evdev = match key {
        0x41..=0x5A => LETTERS[usize::from(key - 0x41)],
        0x31..=0x39 => i32::from(key - 0x31) + 2,
        0x30 => 11,
        0x70..=0x79 => i32::from(key - 0x70) + 59,
        0x7A => 87, 0x7B => 88,
        0x08 => 14, 0x09 => 15, 0x0D => 28, 0x1B => 1, 0x20 => 57,
        0x21 => 104, 0x22 => 109, 0x23 => 107, 0x24 => 102,
        0x25 => 105, 0x26 => 103, 0x27 => 106, 0x28 => 108, 0x2D => 110, 0x2E => 111,
        0xBA => 39, 0xBB => 13, 0xBC => 51, 0xBD => 12, 0xBE => 52, 0xBF => 53, 0xC0 => 41,
        0xDB => 26, 0xDC => 43, 0xDD => 27, 0xDE => 40,
        _ => return 0,
    };
    evdev + 8
}

/// macOS: the Mac virtual key code (`kVK_*`, Carbon's `Events.h`)
/// of the US-layout key with the Windows key code KEY, -1 for a key with
/// none (0 is `kVK_ANSI_A`); Chromium reads the physical key from it.
#[cfg(target_os = "macos")]
fn native_code(key: u16) -> i32 {
    const LETTERS: [i32; 26] = [0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D, 0x1F, 0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06];
    const DIGITS: [i32; 10] = [0x1D, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19];
    const FUNCTIONS: [i32; 12] = [0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F];
    match key {
        0x41..=0x5A => LETTERS[usize::from(key - 0x41)],
        0x30..=0x39 => DIGITS[usize::from(key - 0x30)],
        0x70..=0x7B => FUNCTIONS[usize::from(key - 0x70)],
        0x08 => 0x33, 0x09 => 0x30, 0x0D => 0x24, 0x1B => 0x35, 0x20 => 0x31,
        0x21 => 0x74, 0x22 => 0x79, 0x23 => 0x77, 0x24 => 0x73,
        0x25 => 0x7B, 0x26 => 0x7E, 0x27 => 0x7C, 0x28 => 0x7D, 0x2D => 0x72, 0x2E => 0x75,
        0xBA => 0x29, 0xBB => 0x18, 0xBC => 0x2B, 0xBD => 0x1B, 0xBE => 0x2F, 0xBF => 0x2C, 0xC0 => 0x32,
        0xDB => 0x21, 0xDC => 0x2A, 0xDD => 0x1E, 0xDE => 0x27,
        _ => -1,
    }
}

/// macOS: the character macOS gives KEY's press (`NSEvent`'s
/// `characters`: `NSDeleteCharacter`, the function-key range), 0 for none.
#[cfg(target_os = "macos")]
fn mac_character(key: u16) -> u16 {
    match key {
        0x08 => 0x7F, 0x09 => 0x09, 0x0D => 0x0D, 0x1B => 0x1B,
        0x26 => 0xF700, 0x28 => 0xF701, 0x25 => 0xF702, 0x27 => 0xF703,
        0x70..=0x7B => 0xF704 + (key - 0x70),
        0x2D => 0xF727, 0x2E => 0xF728, 0x24 => 0xF729, 0x23 => 0xF72B, 0x21 => 0xF72C, 0x22 => 0xF72D,
        _ => 0,
    }
}

/// macOS: press KEY with MODS on PAGE's HOST, typing TEXT, as
/// cefclient's Mac view does: KEYDOWN carrying the press's character, CHAR
/// for the text it types, then KEYUP.
#[cfg(target_os = "macos")]
pub fn press(page: u64, host: &BrowserHost, key: u16, mods: u8, text: &str) {
    romacs_browser_proto::trace::note(&format!("press {key} {text:?}"));
    let units: Vec<u16> = text.encode_utf16().collect();
    let character = match units.as_slice() { [unit] => *unit, [] => mac_character(key), _ => 0 };
    let mut event = KeyEvent {
        type_: KeyEventType::KEYDOWN,
        modifiers: flags(mods),
        windows_key_code: i32::from(key),
        native_key_code: native_code(key),
        character,
        unmodified_character: character,
        ..KeyEvent::default()
    };
    host.send_key_event(Some(&event));
    // AppKit's `insertText:`, which cefclient sends as CHAR.
    if units.len() == 1 {
        event.type_ = KeyEventType::CHAR;
        host.send_key_event(Some(&event));
    } else if units.len() > 1 {
        commit(page, host, text);
    }
    event.type_ = KeyEventType::KEYUP;
    host.send_key_event(Some(&event));
}

/// Press KEY with MODS on PAGE's HOST, typing TEXT.
#[cfg(not(target_os = "macos"))]
pub fn press(page: u64, host: &BrowserHost, key: u16, mods: u8, text: &str) {
    let units: Vec<u16> = text.encode_utf16().collect();
    let character = match units.as_slice() { [unit] => *unit, _ => 0 };
    let mut event = KeyEvent {
        type_: KeyEventType::RAWKEYDOWN,
        modifiers: flags(mods),
        windows_key_code: i32::from(key),
        native_key_code: native_code(key),
        character,
        unmodified_character: character,
        ..KeyEvent::default()
    };
    host.send_key_event(Some(&event));
    if character != 0 {
        event.type_ = KeyEventType::CHAR;
        host.send_key_event(Some(&event));
    } else if !text.is_empty() {
        commit(page, host, text);
    }
    event.type_ = KeyEventType::KEYUP;
    host.send_key_event(Some(&event));
}

/// CDP `Input.dispatchKeyEvent` modifier bits: Alt=1, Ctrl=2, Meta=4, Shift=8.
fn cdp_modifiers(mods: u8) -> u8 {
    let bit = |m: u8, cdp: u8| if mods & m != 0 { cdp } else { 0 };
    bit(modifier::ALT, 1) | bit(modifier::CONTROL, 2) | bit(modifier::SHIFT, 8)
}

/// Press KEY with MODS on HOST carrying Blink editing COMMANDS, through
/// CDP `Input.dispatchKeyEvent` (`rawKeyDown`, then `keyUp`).
pub fn press_commands(host: &BrowserHost, ids: (i32, i32), key: u16, mods: u8, commands: &[String]) {
    let (modifiers, native) = (cdp_modifiers(mods), native_code(key));
    let down = serde_json::json!({
        "id": ids.0, "method": "Input.dispatchKeyEvent",
        "params": { "type": "rawKeyDown", "modifiers": modifiers, "windowsVirtualKeyCode": key,
                    "nativeVirtualKeyCode": native, "commands": commands }
    }).to_string();
    let up = serde_json::json!({
        "id": ids.1, "method": "Input.dispatchKeyEvent",
        "params": { "type": "keyUp", "modifiers": modifiers, "windowsVirtualKeyCode": key,
                    "nativeVirtualKeyCode": native }
    }).to_string();
    let _ = host.send_dev_tools_message(Some(down.as_bytes()));
    let _ = host.send_dev_tools_message(Some(up.as_bytes()));
}

/// Insert TEXT into PAGE's focused element on HOST via CDP `Input.insertText`,
/// restoring browser focus so password fields and unfocused pages accept it.
pub fn commit(page: u64, host: &BrowserHost, text: &str) {
    #[cfg(target_os = "macos")]
    romacs_browser_proto::trace::note(&format!("commit {text:?}"));
    host.set_focus(1);
    crate::adblock_cef::send_internal(
        host,
        "Input.insertText",
        &serde_json::json!({ "text": text }),
        crate::adblock_cef::InternalCall::Ignore(page),
    );
}

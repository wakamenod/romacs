//! Input translation.

use crate::host_types::FrontendKey;
use crate::thread_comm::InputEvent;
use romacs_display_protocol::TransportModifierBit;
use romacs_display_protocol::modifier_policy::EventKind;
use romacs_display_protocol::key_edge::KeyEdge;
use winit::keyboard::{Key, KeyCode, NamedKey, NativeKey, PhysicalKey};

use super::RenderApp;

impl RenderApp {
    /// Preserve the toolkit's distinction between text and key identities.
    pub(super) fn translate_key_input(key: &Key) -> Option<FrontendKey> {
        match key {
            Key::Character(text) => text.chars().next().map(FrontendKey::Character),
            _ => {
                let keysym = Self::translate_keysym(key);
                (keysym != 0).then_some(FrontendKey::Keysym(keysym))
            }
        }
    }

    /// Translate named and unidentified toolkit keys to X11/native keysyms.
    ///
    /// Text is handled by `translate_key_input`; dead keys are compose state.
    /// Named keys get an identity here, the way GNU's backends hand
    /// `keyboard.c` whatever the toolkit reported and let `modify_event_symbol`
    /// name it.  Only a modifier is not a keystroke at all — those arrive
    /// through `ModifiersChanged` — and a key this table does not spell yet is
    /// logged rather than dropped in silence, so the gap is visible instead of
    /// looking like "unsupported".
    pub(super) fn translate_keysym(key: &Key) -> u32 {
        match key {
            Key::Named(named) => match named {
                // Function keys.  The X11 block is contiguous from XK_F1
                // (0xffbe) to XK_F35 (0xffe0), so all of them are ordinary
                // keys and not an allow-list.
                NamedKey::F1 => 0xffbe,
                NamedKey::F2 => 0xffbf,
                NamedKey::F3 => 0xffc0,
                NamedKey::F4 => 0xffc1,
                NamedKey::F5 => 0xffc2,
                NamedKey::F6 => 0xffc3,
                NamedKey::F7 => 0xffc4,
                NamedKey::F8 => 0xffc5,
                NamedKey::F9 => 0xffc6,
                NamedKey::F10 => 0xffc7,
                NamedKey::F11 => 0xffc8,
                NamedKey::F12 => 0xffc9,
                NamedKey::F13 => 0xffca,
                NamedKey::F14 => 0xffcb,
                NamedKey::F15 => 0xffcc,
                NamedKey::F16 => 0xffcd,
                NamedKey::F17 => 0xffce,
                NamedKey::F18 => 0xffcf,
                NamedKey::F19 => 0xffd0,
                NamedKey::F20 => 0xffd1,
                NamedKey::F21 => 0xffd2,
                NamedKey::F22 => 0xffd3,
                NamedKey::F23 => 0xffd4,
                NamedKey::F24 => 0xffd5,
                NamedKey::F25 => 0xffd6,
                NamedKey::F26 => 0xffd7,
                NamedKey::F27 => 0xffd8,
                NamedKey::F28 => 0xffd9,
                NamedKey::F29 => 0xffda,
                NamedKey::F30 => 0xffdb,
                NamedKey::F31 => 0xffdc,
                NamedKey::F32 => 0xffdd,
                NamedKey::F33 => 0xffde,
                NamedKey::F34 => 0xffdf,
                NamedKey::F35 => 0xffe0,
                // Navigation
                NamedKey::Escape => 0xff1b,
                NamedKey::Enter => 0xff0d,
                NamedKey::Tab => 0xff09,
                NamedKey::Backspace => 0xff08,
                NamedKey::Delete => 0xffff,
                NamedKey::Insert => 0xff63,
                NamedKey::Home => 0xff50,
                NamedKey::End => 0xff57,
                NamedKey::PageUp => 0xff55,
                NamedKey::PageDown => 0xff56,
                NamedKey::ArrowLeft => 0xff51,
                NamedKey::ArrowUp => 0xff52,
                NamedKey::ArrowRight => 0xff53,
                NamedKey::ArrowDown => 0xff54,
                // Other keys that already have a place in the X11 block.
                NamedKey::PrintScreen => 0xff61,
                NamedKey::ScrollLock => 0xff14,
                NamedKey::Pause => 0xff13,
                // The 0xff65-0xff69 misc-function block, which GNU spells
                // `undo`, `redo`, `menu`, `find` and `cancel`.
                NamedKey::Undo => 0xff65,
                NamedKey::Redo => 0xff66,
                NamedKey::ContextMenu => 0xff67,
                NamedKey::Find => 0xff68,
                NamedKey::Cancel => 0xff69,
                // The XF86 block: what the XF86Back/XF86Forward/XF86Copy keys
                // are on X11 and Wayland, and what GNU binds as <XF86Back>.
                NamedKey::BrowserBack => 0x1008ff26,
                NamedKey::BrowserForward => 0x1008ff27,
                NamedKey::Copy => 0x1008ff57,
                NamedKey::Cut => 0x1008ff58,
                NamedKey::Paste => 0x1008ff6d,
                // Everything else winit's xkb keymap can name — the media,
                // launch, browser, mail, power, IME, 3270 and ISO group
                // families.  Each value is the keysym winit itself matched to
                // produce this `NamedKey` (winit-common/src/xkb/keymap.rs), so
                // it is the keysym an X11/Wayland backend would have handed
                // GNU.  The trailing comment is the symbol that keysym becomes:
                // GNU's own table name where it has one (`henkan`, `kana-lock`,
                // `eisu-shift`), XKeysymToString's spelling otherwise
                // (`XF86AudioRaiseVolume`, `3270_Attn`).  So both
                // `(kbd "<XF86AudioRaiseVolume>")` and `(kbd "<henkan>")` are
                // what a GNU config would write.
                NamedKey::AllCandidates => 0x00ff3d, // MultipleCandidate
                NamedKey::Alphanumeric => 0x00ff2f,  // eisu-shift
                NamedKey::Attn => 0x00fd0e,          // 3270_Attn
                NamedKey::AudioVolumeDown => 0x1008ff11, // XF86AudioLowerVolume
                NamedKey::AudioVolumeMute => 0x1008ff12, // XF86AudioMute
                NamedKey::AudioVolumeUp => 0x1008ff13, // XF86AudioRaiseVolume
                NamedKey::BrightnessDown => 0x1008ff03, // XF86MonBrightnessDown
                NamedKey::BrightnessUp => 0x1008ff02, // XF86MonBrightnessUp
                NamedKey::BrowserFavorites => 0x1008ff30, // XF86Favorites
                NamedKey::BrowserHome => 0x1008ff18, // XF86HomePage
                NamedKey::BrowserRefresh => 0x1008ff29, // XF86Refresh
                NamedKey::BrowserSearch => 0x1008ff1b, // XF86Search
                NamedKey::Clear => 0x00ff0b,         // clear
                NamedKey::Close => 0x1008ff56,       // XF86Close
                NamedKey::CodeInput => 0x00ff37,     // Codeinput
                NamedKey::Compose => 0x00ff20,       // Multi_key
                NamedKey::Convert => 0x00ff23,       // henkan
                NamedKey::CrSel => 0x00fd1c,         // 3270_CursorSelect
                NamedKey::Eject => 0x1008ff2c,       // XF86Eject
                NamedKey::EraseEof => 0x00fd06,      // 3270_EraseEOF
                NamedKey::ExSel => 0x00fd1b,         // 3270_ExSelect
                NamedKey::Execute => 0x00ff62,       // execute
                NamedKey::GroupFirst => 0x00fe0c,    // key-12
                NamedKey::GroupLast => 0x00fe0e,     // key-14
                NamedKey::GroupNext => 0x00fe08,     // key-8
                NamedKey::GroupPrevious => 0x00fe0a, // key-10
                NamedKey::Hankaku => 0x00ff29,       // hankaku
                NamedKey::Help => 0x00ff6a,          // help
                NamedKey::Hibernate => 0x1008ffa8,   // XF86Hibernate
                NamedKey::Hiragana => 0x00ff25,      // hiragana
                NamedKey::HiraganaKatakana => 0x00ff27, // hiragana-katakana
                NamedKey::KanaMode => 0x00ff2d,      // kana-lock
                NamedKey::KanjiMode => 0x00ff21,     // kanji
                NamedKey::LaunchApplication1 => 0x1008ff33, // XF86MyComputer
                NamedKey::LaunchApplication2 => 0x1008ff1d, // XF86Calculator
                NamedKey::LaunchCalendar => 0x1008ff20, // XF86Calendar
                NamedKey::LaunchMail => 0x1008ff19,  // XF86Mail
                NamedKey::LaunchMediaPlayer => 0x1008ff87, // XF86Video
                NamedKey::LaunchMusicPlayer => 0x1008ff92, // XF86Music
                NamedKey::LaunchPhone => 0x1008ff6e, // XF86Phone
                NamedKey::LaunchScreenSaver => 0x1008ff2d, // XF86ScreenSaver
                NamedKey::LaunchSpreadsheet => 0x1008ff5c, // XF86Excel
                NamedKey::LaunchWebBrowser => 0x1008ff2e, // XF86WWW
                NamedKey::LaunchWebCam => 0x1008ff8f, // XF86WebCam
                NamedKey::LaunchWordProcessor => 0x1008ff89, // XF86Word
                NamedKey::LogOff => 0x1008ff61,      // XF86LogOff
                NamedKey::MailForward => 0x1008ff90, // XF86MailForward
                NamedKey::MailReply => 0x1008ff72,   // XF86Reply
                NamedKey::MailSend => 0x1008ff7b,    // XF86Send
                NamedKey::MediaAudioTrack => 0x1008ff9b, // XF86AudioCycleTrack
                NamedKey::MediaFastForward => 0x1008ff97, // XF86AudioForward
                NamedKey::MediaPause => 0x1008ff31,  // XF86AudioPause
                NamedKey::MediaPlay => 0x1008ff14,   // XF86AudioPlay
                NamedKey::MediaRecord => 0x1008ff1c, // XF86AudioRecord
                NamedKey::MediaRewind => 0x1008ff3e, // XF86AudioRewind
                NamedKey::MediaStop => 0x1008ff15,   // XF86AudioStop
                NamedKey::MediaTrackNext => 0x1008ff17, // XF86AudioNext
                NamedKey::MediaTrackPrevious => 0x1008ff16, // XF86AudioPrev
                NamedKey::ModeChange => 0x00ff7e,    // Mode_switch
                NamedKey::New => 0x1008ff68,         // XF86New
                NamedKey::NonConvert => 0x00ff22,    // muhenkan
                NamedKey::Open => 0x1008ff6b,        // XF86Open
                NamedKey::Play => 0x00fd16,          // 3270_Play
                NamedKey::Power => 0x1008ff21,       // XF86PowerDown
                NamedKey::PreviousCandidate => 0x00ff3e, // PreviousCandidate
                NamedKey::RandomToggle => 0x1008ff99, // XF86AudioRandomPlay
                NamedKey::Romaji => 0x00ff24,        // romaji
                NamedKey::Save => 0x1008ff77,        // XF86Save
                NamedKey::Select => 0x00ff60,        // select
                NamedKey::SingleCandidate => 0x00ff3c, // SingleCandidate
                NamedKey::SpellCheck => 0x1008ff7c,  // XF86Spell
                NamedKey::SplitScreenToggle => 0x1008ff7d, // XF86SplitScreen
                NamedKey::Standby => 0x1008ff10,     // XF86Standby
                NamedKey::Subtitle => 0x1008ff9a,    // XF86Subtitle
                NamedKey::VideoModeNext => 0x1008fe22, // XF86Next_VMode
                NamedKey::WakeUp => 0x1008ff2b,      // XF86WakeUp
                NamedKey::Zenkaku => 0x00ff28,       // zenkaku
                NamedKey::ZenkakuHankaku => 0x00ff2a, // zenkaku-hankaku
                NamedKey::ZoomIn => 0x1008ff8b,      // XF86ZoomIn
                NamedKey::ZoomOut => 0x1008ff8c,     // XF86ZoomOut
                // Modifier keys are handled via ModifiersChanged, not as key
                // events.  They are listed explicitly so that "a modifier" and
                // "a key this table does not know" stay different answers.
                //
                // `Hyper` is legacy in the W3C spec (Meta is the modern key
                // value) but winit's xkb keymap still emits it for Hyper_L/R
                // (winit-common/src/xkb/keymap.rs:664-666), so it stays in
                // this arm rather than falling through to the "unmapped" log
                // below, which would fire on every Hyper keypress.
                #[allow(deprecated)]
                NamedKey::Shift
                | NamedKey::Control
                | NamedKey::Alt
                | NamedKey::AltGraph
                | NamedKey::CapsLock
                | NamedKey::Meta
                | NamedKey::Hyper
                | NamedKey::NumLock
                | NamedKey::Symbol
                | NamedKey::SymbolLock
                | NamedKey::Fn
                | NamedKey::FnLock => 0,
                // A key winit names and this block does not spell yet — the
                // media, launch and volume families, whose keysyms live in
                // the XF86 block.  Logged rather than silently zeroed: GNU
                // sees these as keysyms (XF86AudioPlay) and binds them, so
                // one landing here is a gap to close, not "unsupported".
                other => {
                    tracing::debug!("key has no keysym mapping yet: {:?}", other);
                    0
                }
            },
            // Text is handled by translate_key_input, never interpreted as a keysym.
            Key::Character(_) => 0,
            // A key winit could not name at all.  X11 and Wayland hand over
            // the raw keysym, which is already this port's identity, so the
            // key stays bindable instead of being dropped.
            Key::Unidentified(native) => match native {
                NativeKey::Xkb(keysym) => *keysym,
                NativeKey::Unidentified => {
                    tracing::debug!("unidentified native key carries no identity");
                    0
                }
                other => {
                    tracing::debug!("native key kind has no identity yet: {:?}", other);
                    0
                }
            },
            // A dead key is compose state; its text arrives through the
            // committed-text path.
            Key::Dead(_) => 0,
        }
    }

    /// Prefer committed text over logical-key fallback for printable input
    /// when no command modifiers are active.
    ///
    /// GNU's shift-like vs control-like split (`src/nsterm.m:7318-7339`):
    /// any non-shift modifier bit makes the chord a command, which now
    /// includes the policy-cooked `A-' and `H-' bits — GNU cooks
    /// `parse_solitary_modifier("alt")` to a distinct modifier bit
    /// (`src/keyboard.c:7941`).
    pub(super) fn translate_committed_text(text: &str, modifiers: u32) -> Option<Vec<FrontendKey>> {
        let command_modifiers_active = modifiers
            & (TransportModifierBit::Ctrl.mask()
                | TransportModifierBit::Meta.mask()
                | TransportModifierBit::Super.mask()
                | TransportModifierBit::Alt.mask()
                | TransportModifierBit::Hyper.mask())
            != 0;
        if command_modifiers_active {
            return None;
        }

        let keys: Vec<FrontendKey> = text
            .chars()
            .filter(|ch| !ch.is_control())
            .map(FrontendKey::Character)
            .collect();

        if keys.is_empty() { None } else { Some(keys) }
    }

    /// Return whether a `KeyboardInput` event should use its committed-text
    /// payload before falling back to its logical key.
    ///
    /// GNU's GUI backends classify physical function keys like Backspace from
    /// their keysyms first. Some window systems also attach control text such
    /// as `\b` to that same key event; using the text first would turn
    /// Backspace into `C-h` and bypass GNU's `[backspace] -> DEL` translation.
    pub(super) fn should_use_committed_text(logical_key: &Key) -> bool {
        matches!(logical_key, Key::Character(_))
    }

    /// The key of a press whose committed text is one control character.
    ///
    /// Some backends report `Ctrl+n` / `Ctrl+p` style input as a control-text
    /// payload even when modifier-state delivery is delayed relative to the key
    /// event. The key is the layout's character (`LOGICAL`) with Ctrl, which
    /// the caller adds: Ctrl+m stays Ctrl+m rather than the RET its byte says
    /// (ledger/divergences/VM2-GUI-KEYS). A backend whose logical key is no
    /// printable character keeps the byte, which is its control character.
    pub(super) fn translate_control_text(text: &str, logical: &Key) -> Option<FrontendKey> {
        let mut chars = text.chars();
        let ch = chars.next()?;
        if chars.next().is_some() || !ch.is_control() {
            return None;
        }
        let printable = match logical {
            Key::Character(key) => {
                let mut chars = key.chars();
                chars.next().filter(|c| !c.is_control() && chars.next().is_none())
            }
            _ => None,
        };
        Some(printable.map_or(FrontendKey::Keysym(ch as u32), FrontendKey::Character))
    }
}

/// The W3C `KeyboardEvent.code` of each physical key a key edge names
/// (`crate::thread_comm::InputEvent::KeyEdge`). winit's `MetaLeft` and
/// `MetaRight` are the Super keys outside macOS, and named so.
const KEY_CODES: &[(KeyCode, &str)] = &[
    (KeyCode::KeyA, "KeyA"), (KeyCode::KeyB, "KeyB"), (KeyCode::KeyC, "KeyC"), (KeyCode::KeyD, "KeyD"),
    (KeyCode::KeyE, "KeyE"), (KeyCode::KeyF, "KeyF"), (KeyCode::KeyG, "KeyG"), (KeyCode::KeyH, "KeyH"),
    (KeyCode::KeyI, "KeyI"), (KeyCode::KeyJ, "KeyJ"), (KeyCode::KeyK, "KeyK"), (KeyCode::KeyL, "KeyL"),
    (KeyCode::KeyM, "KeyM"), (KeyCode::KeyN, "KeyN"), (KeyCode::KeyO, "KeyO"), (KeyCode::KeyP, "KeyP"),
    (KeyCode::KeyQ, "KeyQ"), (KeyCode::KeyR, "KeyR"), (KeyCode::KeyS, "KeyS"), (KeyCode::KeyT, "KeyT"),
    (KeyCode::KeyU, "KeyU"), (KeyCode::KeyV, "KeyV"), (KeyCode::KeyW, "KeyW"), (KeyCode::KeyX, "KeyX"),
    (KeyCode::KeyY, "KeyY"), (KeyCode::KeyZ, "KeyZ"), (KeyCode::Digit0, "Digit0"), (KeyCode::Digit1, "Digit1"),
    (KeyCode::Digit2, "Digit2"), (KeyCode::Digit3, "Digit3"), (KeyCode::Digit4, "Digit4"), (KeyCode::Digit5, "Digit5"),
    (KeyCode::Digit6, "Digit6"), (KeyCode::Digit7, "Digit7"), (KeyCode::Digit8, "Digit8"), (KeyCode::Digit9, "Digit9"),
    (KeyCode::ArrowUp, "ArrowUp"), (KeyCode::ArrowDown, "ArrowDown"), (KeyCode::ArrowLeft, "ArrowLeft"), (KeyCode::ArrowRight, "ArrowRight"),
    (KeyCode::Space, "Space"), (KeyCode::Enter, "Enter"), (KeyCode::Escape, "Escape"), (KeyCode::Tab, "Tab"),
    (KeyCode::Backspace, "Backspace"), (KeyCode::ControlLeft, "ControlLeft"), (KeyCode::ControlRight, "ControlRight"), (KeyCode::ShiftLeft, "ShiftLeft"),
    (KeyCode::ShiftRight, "ShiftRight"), (KeyCode::AltLeft, "AltLeft"), (KeyCode::AltRight, "AltRight"), (KeyCode::Minus, "Minus"),
    (KeyCode::Equal, "Equal"), (KeyCode::BracketLeft, "BracketLeft"), (KeyCode::BracketRight, "BracketRight"), (KeyCode::Backquote, "Backquote"),
    (KeyCode::Comma, "Comma"), (KeyCode::Period, "Period"), (KeyCode::Slash, "Slash"), (KeyCode::Semicolon, "Semicolon"),
    (KeyCode::Quote, "Quote"), (KeyCode::Backslash, "Backslash"), (KeyCode::Pause, "Pause"), (KeyCode::Insert, "Insert"),
    (KeyCode::Delete, "Delete"), (KeyCode::Home, "Home"), (KeyCode::End, "End"), (KeyCode::PageUp, "PageUp"),
    (KeyCode::PageDown, "PageDown"), (KeyCode::MetaLeft, "SuperLeft"), (KeyCode::MetaRight, "SuperRight"), (KeyCode::F1, "F1"),
    (KeyCode::F2, "F2"), (KeyCode::F3, "F3"), (KeyCode::F4, "F4"), (KeyCode::F5, "F5"),
    (KeyCode::F6, "F6"), (KeyCode::F7, "F7"), (KeyCode::F8, "F8"), (KeyCode::F9, "F9"),
    (KeyCode::F10, "F10"), (KeyCode::F11, "F11"), (KeyCode::F12, "F12"),
];

/// The modifier keys a key edge names, each a bit of the set of those
/// held, beside the modifier it stands for: none for a key that is no
/// modifier.
pub(super) type EdgeFamilies = [(KeyCode, Option<TransportModifierBit>); 8];

/// The modifier keys on Linux: Alt is meta, as GNU's default makes it.
/// On macOS the keyboard's modifier policy says (`modifier_sides`).
#[cfg(any(target_os = "linux", test))]
pub(super) const MODIFIER_KEYS: EdgeFamilies = [
    (KeyCode::ShiftLeft, Some(TransportModifierBit::Shift)), (KeyCode::ShiftRight, Some(TransportModifierBit::Shift)),
    (KeyCode::ControlLeft, Some(TransportModifierBit::Ctrl)), (KeyCode::ControlRight, Some(TransportModifierBit::Ctrl)),
    (KeyCode::AltLeft, Some(TransportModifierBit::Meta)), (KeyCode::AltRight, Some(TransportModifierBit::Meta)),
    (KeyCode::MetaLeft, Some(TransportModifierBit::Super)), (KeyCode::MetaRight, Some(TransportModifierBit::Super)),
];

/// The modifiers a key edge of CODE says held, from MASK, the platform's,
/// and HELD, the modifier keys the edges saw down; and HELD after it. A
/// modifier key's edge sets the bit it stands for (FAMILIES) while any key
/// standing for it is down, and clears it once none is, whenever the
/// platform's `ModifiersChanged` comes (on Wayland, after the key).
fn edge_modifiers(families: &EdgeFamilies, mask: u32, held: u8, code: KeyCode, pressed: bool) -> (u32, u8) {
    let Some(index) = families.iter().position(|(key, _)| *key == code) else { return (mask, held) };
    let held = if pressed { held | 1 << index } else { held & !(1 << index) };
    let Some(family) = families[index].1 else { return (mask, held) };
    let down = families.iter().enumerate().any(|(other, (_, bit))| *bit == Some(family) && held & 1 << other != 0);
    (if down { mask | family.mask() } else { mask & !family.mask() }, held)
}

/// The kind of event KEY is to a policy that tells them apart: a key that
/// names no character (arrows, F-keys, Return, Tab and the like) is a
/// function key.
pub(super) fn key_kind(key: FrontendKey) -> EventKind {
    match key {
        FrontendKey::Keysym(0..=0xff | 0x0100_0000..=0x0110_ffff) | FrontendKey::Character(_) | FrontendKey::Event(_) => {
            EventKind::Ordinary
        }
        FrontendKey::Keysym(_) => EventKind::Function,
    }
}

/// The modifiers a key whose committed text is one control character
/// carries, from MASK, the modifiers held: with Ctrl where `ADDS_CTRL`, as a
/// backend may report the text before the modifier. On macOS the policy
/// says what the Control key is, and MASK, already cooked, stands.
pub(super) fn control_text_modifiers(mask: u32, adds_ctrl: bool) -> u32 {
    if adds_ctrl { mask | TransportModifierBit::Ctrl.mask() } else { mask }
}

/// KEY's W3C `KeyboardEvent.code`, for a key edge: `None` for a key the
/// table does not name.
pub(super) fn physical_key_code(key: PhysicalKey) -> Option<&'static str> {
    let PhysicalKey::Code(code) = key else { return None };
    KEY_CODES.iter().find(|(known, _)| *known == code).map(|&(_, name)| name)
}

impl RenderApp {
    /// KEY's press or release, a REPEAT one or not, as a key edge for the
    /// evaluator: only while it asked for them, and of a key the table
    /// names. It goes besides the key's ordinary event.
    pub(super) fn send_key_edge(&mut self, key: PhysicalKey, pressed: bool, repeat: bool) {
        // A modifier can go down or up in a buffer that wants no edges.
        let PhysicalKey::Code(code) = key else { return };
        let (modifiers, held) = edge_modifiers(&self.edge_families(), self.modifiers, self.edge_modifier_keys, code, pressed);
        self.edge_modifier_keys = held;
        if !self.key_edges {
            return;
        }
        let Some(code) = physical_key_code(key) else { return };
        let event = self.comms.prepared_input(InputEvent::KeyEdge(KeyEdge { code: Some(code), pressed, repeat, modifiers }));
        self.send_after_pointer(event);
    }

    /// The window lost focus: every key the evaluator heard held is let
    /// go, as it will hear no release of them.
    pub(super) fn reset_key_edges(&mut self) {
        if self.key_edges {
            let event = self.comms.prepared_input(InputEvent::KeyEdge(KeyEdge::RESET));
            self.send_after_pointer(event);
        }
    }

    /// Focus left: what this window's own key events said is held is
    /// stale, and the evaluator lets every key edge go.
    pub(super) fn forget_held_keys(&mut self) {
        self.edge_modifier_keys = 0;
        self.reset_key_edges();
    }

    /// The modifiers an event of KIND carries: those held, cooked for its
    /// kind where the keyboard's policy gives it its own (macOS).
    pub(super) fn modifiers_for(&self, kind: EventKind) -> u32 {
        self.kind_modifiers(kind).unwrap_or(self.modifiers)
    }
}

/// The keyboard on Linux: its modifiers are the platform's, alike for
/// every kind of event, and every chord is a key for Emacs.
#[cfg(target_os = "linux")]
impl RenderApp {
    /// MODS are held now.
    pub(super) fn note_held_modifiers(&mut self, mods: winit::event::Modifiers) {
        self.modifiers = super::window_events::transport_modifiers(mods.state());
    }

    /// No kind of event has modifiers of its own.
    #[expect(clippy::unused_self, reason = "macOS's twin reads the keyboard state the app holds")]
    pub(super) fn kind_modifiers(&self, _kind: EventKind) -> Option<u32> {
        None
    }

    /// The modifier each modifier key's edge stands for.
    #[expect(clippy::unused_self, reason = "macOS's twin reads the keyboard state the app holds")]
    pub(super) fn edge_families(&self) -> EdgeFamilies {
        MODIFIER_KEYS
    }

    /// No chord is the system's.
    #[expect(clippy::unused_self, reason = "macOS's twin reads the keyboard state the app holds")]
    pub(super) fn key_is_the_systems(&self, _logical: &Key) -> bool {
        false
    }
}

#[cfg(test)]
mod tests;

use romacs_display_protocol::{Px, px};
use super::*;
use romacs_display_protocol::TransportModifierBit;
use romacs_display_protocol::frame_glyphs::FrameGlyphBuffer;
use romacs_display_protocol::types::Color;
use crate::render_thread::frame_windows::{FrameLifecycle, GuiFrameRenderState};
use crate::render_thread::pointer_events::PointerOwner;
use romacs_display_protocol::PresentationId;
use winit::keyboard::{Key, NamedKey, NativeKey, SmolStr};

/// Build a minimal `RenderApp` for pointer and input tests; everything the
/// tests do not read is set to harmless defaults.
fn make_test_app(width: u32, height: u32, scale_factor: f64) -> RenderApp {
    make_test_app_with_input(width, height, scale_factor).0
}

fn make_test_app_with_input(
    width: u32,
    height: u32,
    scale_factor: f64,
) -> (RenderApp, crate::thread_comm::EmacsComms) {

    use crate::thread_comm::ThreadComms;
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();

    let mut app = RenderApp::new(render, width, height, "test".to_string());
    {
        let primary = app.frame_windows.primary_window_mut().unwrap();
        if let FrameLifecycle::Pending {
            scale_factor: sf, ..
        } = &mut primary.lifecycle
        {
            *sf = scale_factor;
        }
        primary.render.set_surface_state(
            romacs_display_protocol::SurfaceState::from_device_size(
                width,
                height,
                romacs_display_protocol::DeviceScale::new(px::narrow(scale_factor)).unwrap(),
            )
            .unwrap(),
        );
    }
    (app, emacs)
}

#[test]
fn stale_root_presentation_does_not_own_newly_exposed_surface_area() {
    let mut app = make_test_app(200, 100, 1.0);
    let window = app.frame_windows.primary_window_mut().unwrap();
    window.render.set_surface_state(
        romacs_display_protocol::SurfaceState::from_device_size(
            200,
            100,
            romacs_display_protocol::DeviceScale::new(1.0).unwrap(),
        )
        .unwrap(),
    );
    let mut stale = FrameGlyphBuffer::with_size(100.0, 50.0);
    stale.presentation_id = PresentationId::new(88);
    window
        .render
        .set_current_frame(Some(stale));

    assert_eq!(
        RenderApp::pointer_owner(window, 150.0, 25.0),
        PointerOwner::Expose {
            frame_id: 0,
            x: 150.0,
            y: 25.0,
        }
    );
    assert!(matches!(
        RenderApp::pointer_owner(window, 75.0, 25.0),
        PointerOwner::Root {
            frame_id: 0,
            x: 75.0,
            y: 25.0,
        }
    ));
}

fn make_test_device() -> Option<wgpu::Device> {
    romacs_renderer_wgpu::gpu_policy::test_gpu::device(&wgpu::DeviceDescriptor {
        label: Some("input test device"),
        ..Default::default()
    })
    .map(|(device, _queue)| device)
}

fn set_test_frame_placement(
    frame: &mut FrameGlyphBuffer,
    frame_id: u64,
    parent_id: u64,
    x: f32,
    y: f32,
    z_order: i32,
) {
    frame.frame_placement = romacs_display_protocol::PresentedFramePlacement::new(
        romacs_display_protocol::DisplayFrameId::new(frame_id),
        frame.presentation_id,
        (parent_id != 0).then(|| romacs_display_protocol::DisplayFrameId::new(parent_id)),
        romacs_display_protocol::ParentFrameRect::new(x, y, frame.width, frame.height).unwrap(),
        z_order,
    );
}

#[test]
fn wheel_input_atomically_carries_its_presentation() {
    let (mut app, emacs) = make_test_app_with_input(200, 100, 1.0);
    let window_id = winit::window::WindowId::from_raw(1);
    app.frame_windows.primary_winit_id = Some(window_id);

    let window = app.frame_windows.primary_window_mut().unwrap();
    window.render.set_emacs_frame_id(0x42);
    window.render.set_mouse_pos((50.0, 40.0));
    let mut frame = FrameGlyphBuffer::with_size(200.0, 100.0);
    frame.presentation_id = PresentationId::new(91);
    window
        .render
        .set_current_frame(Some(frame));

    app.handle_mouse_wheel(
        window_id,
        None,
        winit::event::MouseScrollDelta::LineDelta(0.0, -1.0),
        winit::event::TouchPhase::Moved,
    );

    let crate::thread_comm::InputEvent::Tracked { event, .. } = emacs.input_rx.try_recv().unwrap() else {
        panic!("a wheel event carries its arrival");
    };
    assert!(matches!(
        *event,
        crate::thread_comm::InputEvent::PositionedPointer(
            crate::thread_comm::PositionedPointerInput {
                position: crate::thread_comm::PointerPosition {
                    x: 50.0,
                    y: 40.0,
                    target_frame_id: 0x42,
                },
                target: crate::thread_comm::PointerTarget::Presented { presentation: 91 },
                action: crate::thread_comm::PointerAction::Scroll {
                    delta: crate::thread_comm::ScrollDelta::Lines { x: 0.0, y: -1.0 },
                    ..
                },
            }
        )
    ));
    assert!(emacs.input_rx.try_recv().is_err());
}

#[test]
fn continuous_x11_scroll_reaches_pixel_delivery_at_fractional_and_whole_units() {
    let (mut app, emacs) = make_test_app_with_input(200, 64, 1.0);
    let window_id = winit::window::WindowId::from_raw(1);
    app.frame_windows.primary_winit_id = Some(window_id);
    let window = app.frame_windows.primary_window_mut().unwrap();
    window.render.set_emacs_frame_id(0x42);
    window.render.set_mouse_pos((20.0, 20.0));
    let mut frame = FrameGlyphBuffer::with_size(200.0, 64.0);
    frame.presentation_id = PresentationId::new(91);
    window
        .render
        .set_current_frame(Some(frame));

    for (units, pixels) in [(0.125, 2.0), (1.5, 24.0), (2.75, 44.0)] {
        app.handle_mouse_wheel(
            window_id,
            None,
            winit::event::MouseScrollDelta::ContinuousLineDelta(0.0, -units),
            winit::event::TouchPhase::Moved,
        );
        let event = emacs
            .input_rx
            .try_recv()
            .expect("XI2 motion must reach the pixel command path");
        let crate::thread_comm::InputEvent::Tracked { event, .. } = event else { panic!("a wheel event carries its arrival: {event:?}") };
        assert!(
            matches!(*event, crate::thread_comm::InputEvent::PositionedPointer(crate::thread_comm::PositionedPointerInput { action: crate::thread_comm::PointerAction::Scroll { delta: crate::thread_comm::ScrollDelta::Pixels {x:0.0, y, ..}, .. }, .. }) if Px(y) == Px(-pixels))
        );
    }
}

#[test]
fn focus_cancellation_clears_pointer_presence() {
    let mut render = GuiFrameRenderState::new_without_device(0x42);
    render.pointer_inside = true;

    render.cancel_pointer_interaction();

    assert!(!render.pointer_inside);
}

#[test]
fn topmost_child_owns_the_pointer_over_the_root() {
    let mut app = make_test_app(800, 600, 1.0);
    let render = ensure_primary_frame(&mut app).expect("primary render");
    render.set_emacs_frame_id(0x42);
    let mut root = FrameGlyphBuffer::with_size(800.0, 600.0);
    set_test_frame_placement(&mut root, 0x42, 0, 0.0, 0.0, 0);
    render.set_current_frame(Some(root));
    let mut child = FrameGlyphBuffer::with_size(100.0, 100.0);
    set_test_frame_placement(&mut child, 0x99, 0x42, 0.0, 40.0, 0);
    render.update_child_frame(child);
    let window = app.frame_windows.primary_window().unwrap();

    assert!(matches!(
        RenderApp::pointer_owner(window, 20.0, 56.0),
        PointerOwner::Child { frame_id: 0x99, .. }
    ));
}

#[test]
fn nested_child_ime_cursor_area_uses_presented_root_relative_placement() {
    let mut app = make_test_app(800, 600, 1.0);
    let render = ensure_primary_frame(&mut app).expect("primary render");
    render.set_emacs_frame_id(0x42);

    let mut root = FrameGlyphBuffer::with_size(800.0, 600.0);
    set_test_frame_placement(&mut root, 0x42, 0, 0.0, 0.0, 0);
    render.set_current_frame(Some(root));

    let mut parent = FrameGlyphBuffer::with_size(300.0, 200.0);
    set_test_frame_placement(&mut parent, 0x50, 0x42, 100.0, 80.0, 1);
    assert!(render.update_child_frame(parent));

    let mut nested = FrameGlyphBuffer::with_size(120.0, 80.0);
    set_test_frame_placement(&mut nested, 0x51, 0x50, 15.0, 12.0, 2);
    assert!(render.update_child_frame(nested));

    let target = crate::render_thread::cursor::CursorTarget::new(9, (7.0, 9.0, 8.0, 16.0), 0x51);
    let area = RenderApp::ime_cursor_area_for_window_target(app.frame_windows.primary_window().unwrap(), &target);

    assert_eq!(
        area,
        crate::render_thread::state::ImeCursorArea {
            x: 122,
            y: 117,
            width: 8,
            height: 16,
        }
    );
}

fn ensure_primary_frame(app: &mut RenderApp) -> Option<&mut GuiFrameRenderState> {
    if app
        .frame_windows
        .primary_window()
        .map(|ws| &ws.render)
        .is_none()
    {
        let device = make_test_device()?;
        let __render = GuiFrameRenderState::new(
            0,
            &device,
            app.frame_windows
                .primary_window()
                .map_or(1.0, super::super::frame_windows::GuiFrameWindowState::scale_factor));
        if let Some(window_state) = app.frame_windows.primary_window_mut() {
            window_state.render = __render;
        }
    }
    app.frame_windows
        .primary_window_mut()
        .map(|ws| &mut ws.render)
}

// ===================================================================
// translate_key — Function keys
// ===================================================================

#[test]
fn translate_key_f1_through_f12() {
    let expected: Vec<(NamedKey, u32)> = vec![
        (NamedKey::F1, 0xffbe),
        (NamedKey::F2, 0xffbf),
        (NamedKey::F3, 0xffc0),
        (NamedKey::F4, 0xffc1),
        (NamedKey::F5, 0xffc2),
        (NamedKey::F6, 0xffc3),
        (NamedKey::F7, 0xffc4),
        (NamedKey::F8, 0xffc5),
        (NamedKey::F9, 0xffc6),
        (NamedKey::F10, 0xffc7),
        (NamedKey::F11, 0xffc8),
        (NamedKey::F12, 0xffc9),
    ];
    for (named, keysym) in expected {
        assert_eq!(
            RenderApp::translate_keysym(&Key::Named(named)),
            keysym,
            "F-key mismatch for {named:?}"
        );
    }
}

// ===================================================================
// translate_key — Navigation / editing keys
// ===================================================================

#[test]
fn translate_key_navigation_keys() {
    let cases: Vec<(NamedKey, u32)> = vec![
        (NamedKey::Escape, 0xff1b),
        (NamedKey::Enter, 0xff0d),
        (NamedKey::Tab, 0xff09),
        (NamedKey::Backspace, 0xff08),
        (NamedKey::Delete, 0xffff),
        (NamedKey::Insert, 0xff63),
        (NamedKey::Home, 0xff50),
        (NamedKey::End, 0xff57),
        (NamedKey::PageUp, 0xff55),
        (NamedKey::PageDown, 0xff56),
    ];
    for (named, keysym) in cases {
        assert_eq!(
            RenderApp::translate_keysym(&Key::Named(named)),
            keysym,
            "Navigation key mismatch for {named:?}"
        );
    }
}

// ===================================================================
// translate_key — Arrow keys
// ===================================================================

#[test]
fn translate_key_arrow_keys() {
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::ArrowLeft)),
        0xff51
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::ArrowUp)),
        0xff52
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::ArrowRight)),
        0xff53
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::ArrowDown)),
        0xff54
    );
}

// ===================================================================
// translate_key — Space
// ===================================================================

#[test]
fn translate_key_space() {
    assert_eq!(
        RenderApp::translate_key_input(&Key::Character(" ".into())),
        Some(FrontendKey::Character(' '))
    );
}

// ===================================================================
// translate_key — Other named keys (PrintScreen, ScrollLock, Pause)
// ===================================================================

#[test]
fn translate_key_other_named() {
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::PrintScreen)),
        0xff61
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::ScrollLock)),
        0xff14
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::Pause)),
        0xff13
    );
}

// ===================================================================
// translate_key — Modifier keys should return 0 (suppressed)
// ===================================================================

#[test]
fn translate_key_modifier_keys_suppressed() {
    let modifiers = vec![
        NamedKey::Shift,
        NamedKey::Control,
        NamedKey::Alt,
        NamedKey::Meta,
        NamedKey::CapsLock,
        NamedKey::NumLock,
    ];
    for named in modifiers {
        assert_eq!(
            RenderApp::translate_keysym(&Key::Named(named)),
            0,
            "Modifier {named:?} should be suppressed (return 0)"
        );
    }
}

// ===================================================================
// translate_key — Character keys
// ===================================================================

#[test]
fn translate_key_ascii_characters() {
    for ch in 'a'..='z' {
        let key = Key::Character(SmolStr::new(ch.to_string()));
        assert_eq!(
            RenderApp::translate_key_input(&key),
            Some(FrontendKey::Character(ch)),
            "Character key mismatch for '{ch}'"
        );
    }
}

#[test]
fn translate_key_digit_characters() {
    for ch in '0'..='9' {
        let key = Key::Character(SmolStr::new(ch.to_string()));
        assert_eq!(
            RenderApp::translate_key_input(&key),
            Some(FrontendKey::Character(ch)),
            "Digit key mismatch for '{ch}'"
        );
    }
}

#[test]
fn translate_key_special_characters() {
    for ch in ['!', '@', '#', '/', '-', '=', '[', ']', ';', '\''] {
        let key = Key::Character(SmolStr::new(ch.to_string()));
        assert_eq!(
            RenderApp::translate_key_input(&key),
            Some(FrontendKey::Character(ch)),
            "Special char mismatch for '{ch}'"
        );
    }
}

#[test]
fn translate_key_unicode_character() {
    // The toolkit's Unicode scalar must retain character identity.
    let key = Key::Character(SmolStr::new("\u{00e9}")); // e-acute
    assert_eq!(
        RenderApp::translate_key_input(&key),
        Some(FrontendKey::Character('é'))
    );

    let key = Key::Character(SmolStr::new("\u{4e2d}")); // CJK character
    assert_eq!(
        RenderApp::translate_key_input(&key),
        Some(FrontendKey::Character('中'))
    );
}

#[test]
fn translate_key_empty_character_string() {
    let key = Key::Character(SmolStr::new(""));
    assert_eq!(RenderApp::translate_key_input(&key), None);
}

// ===================================================================
// translate_key — Unrecognized / dead keys
// ===================================================================

#[test]
fn translate_key_dead_returns_zero() {
    let key = Key::Dead(None);
    assert_eq!(RenderApp::translate_keysym(&key), 0);
}

#[test]
fn translate_key_unidentified_returns_zero() {
    let key = Key::Unidentified(winit::keyboard::NativeKey::Unidentified);
    assert_eq!(RenderApp::translate_keysym(&key), 0);
}

#[test]
fn translate_committed_text_prefers_uppercase_ascii_without_command_modifiers() {
    assert_eq!(
        RenderApp::translate_committed_text("A", 0),
        Some(vec![FrontendKey::Character('A')])
    );
}

#[test]
fn translate_committed_text_prefers_shifted_punctuation_without_command_modifiers() {
    assert_eq!(
        RenderApp::translate_committed_text("!", 0),
        Some(vec![FrontendKey::Character('!')])
    );
}

#[test]
fn translate_committed_text_ignores_control_only_text() {
    assert_eq!(RenderApp::translate_committed_text("\u{8}", 0), None);
    assert_eq!(RenderApp::translate_committed_text("\r", 0), None);
}

#[test]
fn named_backspace_does_not_use_control_text_path() {
    assert!(!RenderApp::should_use_committed_text(&Key::Named(
        NamedKey::Backspace
    )));
    assert!(!RenderApp::should_use_committed_text(&Key::Named(
        NamedKey::Delete
    )));
    assert!(RenderApp::should_use_committed_text(&Key::Character(
        "x".into()
    )));
}

#[test]
fn translate_committed_text_skips_command_modified_input() {
    assert_eq!(
        RenderApp::translate_committed_text("x", TransportModifierBit::Meta.mask()),
        None
    );
    assert_eq!(
        RenderApp::translate_committed_text("x", TransportModifierBit::Ctrl.mask()),
        None
    );
    assert_eq!(
        RenderApp::translate_committed_text("x", TransportModifierBit::Super.mask()),
        None
    );
}

/// A control-text press is the layout's character, so Ctrl+m is not the
/// RET its byte says; a logical key that is no printable character keeps
/// the byte.
#[test]
fn translate_control_text_is_the_layout_character() {
    let key = |text: &str| Key::Character(text.into());
    assert_eq!(RenderApp::translate_control_text("\u{0e}", &key("n")), Some(FrontendKey::Character('n'))); // C-n
    assert_eq!(RenderApp::translate_control_text("\r", &key("m")), Some(FrontendKey::Character('m')));
    assert_eq!(RenderApp::translate_control_text("\r", &key("M")), Some(FrontendKey::Character('M')));
    assert_eq!(RenderApp::translate_control_text("\u{1b}", &key("[")), Some(FrontendKey::Character('[')));
    assert_eq!(RenderApp::translate_control_text("\r", &key("\r")), Some(FrontendKey::Keysym(0x0d)));
    assert_eq!(RenderApp::translate_control_text("\u{10}", &Key::Named(NamedKey::Enter)), Some(FrontendKey::Keysym(0x10)));
}

#[test]
fn translate_control_text_ignores_printable_and_multi_char_text() {
    let key = Key::Character("n".into());
    assert_eq!(RenderApp::translate_control_text("n", &key), None);
    assert_eq!(RenderApp::translate_control_text("np", &key), None);
    assert_eq!(RenderApp::translate_control_text("", &key), None);
}

// ===================================================================
// detect_resize_edge — decorations enabled (always None)
// ===================================================================

// ===================================================================
// detect_resize_edge — corners (5px border zone)
// ===================================================================

// ===================================================================
// detect_resize_edge — edges (not corners)
// ===================================================================

// ===================================================================
// detect_resize_edge — interior (no edge)
// ===================================================================

// ===================================================================
// detect_resize_edge — boundary values at exactly the border threshold
// ===================================================================

// ===================================================================
// detect_resize_edge — small window where border zones might overlap
// ===================================================================

// ===================================================================
// titlebar_hit_test — decorations enabled (always 0)
// ===================================================================

// ===================================================================
// titlebar_hit_test — zero titlebar height (always 0)
// ===================================================================

// ===================================================================
// titlebar_hit_test — below title bar (always 0)
// ===================================================================

// ===================================================================
// titlebar_hit_test — button areas
// Window width (logical) = 800 / 1.0 = 800.  btn_w = 46.
//   close:    x >= 800-46  = 754
//   maximize: x >= 800-92  = 708  and x < 754
//   minimize: x >= 800-138 = 662  and x < 708
//   drag:     x < 662
// ===================================================================

// ===================================================================
// titlebar_hit_test — with scale_factor > 1
// Logical width = physical_width / scale_factor = 1600 / 2.0 = 800
// So button positions in logical pixels are the same as the 800px case.
// ===================================================================

// ===================================================================
// titlebar_hit_test — boundary between buttons
// ===================================================================

// ===================================================================
// titlebar_hit_test — y boundary at titlebar_height
// ===================================================================

// ===================================================================
// titlebar_hit_test — custom titlebar height
// ===================================================================

// ===================================================================
// TITLEBAR_BUTTON_WIDTH constant
// ===================================================================

// ===================================================================
// translate_key — keys outside the old F1-F12 / navigation table
//
// GNU names whatever the backend reports (keyboard.c `modify_event_symbol`:
// system-key-alist -> the toolkit's keysym name -> a synthesized `key-N`), so
// a key no table listed is still a bindable event rather than a silent gap.
// ===================================================================

/// F13-F35: winit's `NamedKey` carries them and the X11 keysym block is
/// contiguous from `XK_F13` (0xffca) to `XK_F35` (0xffe0).
#[test]
fn translate_key_f13_through_f35() {
    let expected: Vec<(NamedKey, u32)> = vec![
        (NamedKey::F13, 0xffca),
        (NamedKey::F14, 0xffcb),
        (NamedKey::F15, 0xffcc),
        (NamedKey::F16, 0xffcd),
        (NamedKey::F17, 0xffce),
        (NamedKey::F18, 0xffcf),
        (NamedKey::F19, 0xffd0),
        (NamedKey::F20, 0xffd1),
        (NamedKey::F21, 0xffd2),
        (NamedKey::F22, 0xffd3),
        (NamedKey::F23, 0xffd4),
        (NamedKey::F24, 0xffd5),
        (NamedKey::F25, 0xffd6),
        (NamedKey::F26, 0xffd7),
        (NamedKey::F27, 0xffd8),
        (NamedKey::F28, 0xffd9),
        (NamedKey::F29, 0xffda),
        (NamedKey::F30, 0xffdb),
        (NamedKey::F31, 0xffdc),
        (NamedKey::F32, 0xffdd),
        (NamedKey::F33, 0xffde),
        (NamedKey::F34, 0xffdf),
        (NamedKey::F35, 0xffe0),
    ];
    for (named, keysym) in expected {
        assert_eq!(
            RenderApp::translate_keysym(&Key::Named(named)),
            keysym,
            "{named:?}"
        );
    }
}

/// The 0xff65-0xff69 misc-function band, which GNU spells `undo`, `redo`,
/// `menu`, `find` and `cancel`.
#[test]
fn translate_key_misc_function_band() {
    let expected: Vec<(NamedKey, u32)> = vec![
        (NamedKey::Undo, 0xff65),
        (NamedKey::Redo, 0xff66),
        (NamedKey::ContextMenu, 0xff67),
        (NamedKey::Find, 0xff68),
        (NamedKey::Cancel, 0xff69),
    ];
    for (named, keysym) in expected {
        assert_eq!(
            RenderApp::translate_keysym(&Key::Named(named)),
            keysym,
            "{named:?}"
        );
    }
}

/// The XF86 band: what the XF86Back/XF86Forward/XF86Copy keys arrive as on
/// X11/Wayland, and what GNU binds as `<XF86Back>`.
#[test]
fn translate_key_xf86_band() {
    let expected: Vec<(NamedKey, u32)> = vec![
        (NamedKey::BrowserBack, 0x1008_ff26),
        (NamedKey::BrowserForward, 0x1008_ff27),
        (NamedKey::Copy, 0x1008_ff57),
        (NamedKey::Cut, 0x1008_ff58),
        (NamedKey::Paste, 0x1008_ff6d),
    ];
    for (named, keysym) in expected {
        assert_eq!(
            RenderApp::translate_keysym(&Key::Named(named)),
            keysym,
            "{named:?}"
        );
    }
}

/// A key no table names still carries an identity, so it stays bindable:
/// X11/Wayland hand over the raw keysym.
#[test]
fn translate_key_keeps_unmapped_native_keys() {
    assert_eq!(
        RenderApp::translate_keysym(&Key::Unidentified(NativeKey::Xkb(0x1008_ff50))),
        0x1008_ff50,
        "the raw keysym is the identity"
    );
}

/// Modifiers are not key events — they arrive through `ModifiersChanged` — and
/// the mapping says so with an arm of its own instead of relying on an
/// unlisted key falling through to zero.  `Hyper` is in the list because
/// winit's xkb keymap still delivers it for `Hyper_L/R` even though the spec
/// calls it legacy (see the arm's own note).
#[allow(deprecated)]
#[test]
fn translate_key_suppresses_modifiers() {
    for modifier in [
        NamedKey::Shift,
        NamedKey::Control,
        NamedKey::Alt,
        NamedKey::CapsLock,
        NamedKey::Hyper,
    ] {
        assert_eq!(
            RenderApp::translate_keysym(&Key::Named(modifier)),
            0,
            "{modifier:?}"
        );
    }
}

/// Every other `NamedKey` winit's xkb keymap can produce: the media, launch,
/// browser, mail, power, IME, 3270 and ISO group families.  The values come
/// from inverting that keymap, so each is the keysym an X11 or Wayland backend
/// hands GNU, and the trailing comment is the symbol the key becomes.  With
/// these, nothing winit can name reaches the "no keysym mapping yet" log.
#[test]
fn translate_key_names_the_media_launch_and_ime_families() {
    for (key, expected) in [
        (NamedKey::AllCandidates, 0xff3d),         // MultipleCandidate
        (NamedKey::Alphanumeric, 0xff2f),          // eisu-shift
        (NamedKey::Attn, 0xfd0e),                  // 3270_Attn
        (NamedKey::AudioVolumeDown, 0x1008_ff11),     // XF86AudioLowerVolume
        (NamedKey::AudioVolumeMute, 0x1008_ff12),     // XF86AudioMute
        (NamedKey::AudioVolumeUp, 0x1008_ff13),       // XF86AudioRaiseVolume
        (NamedKey::BrightnessDown, 0x1008_ff03),      // XF86MonBrightnessDown
        (NamedKey::BrightnessUp, 0x1008_ff02),        // XF86MonBrightnessUp
        (NamedKey::BrowserFavorites, 0x1008_ff30),    // XF86Favorites
        (NamedKey::BrowserHome, 0x1008_ff18),         // XF86HomePage
        (NamedKey::BrowserRefresh, 0x1008_ff29),      // XF86Refresh
        (NamedKey::BrowserSearch, 0x1008_ff1b),       // XF86Search
        (NamedKey::Clear, 0xff0b),                 // clear
        (NamedKey::Close, 0x1008_ff56),               // XF86Close
        (NamedKey::CodeInput, 0xff37),             // Codeinput
        (NamedKey::Compose, 0xff20),               // Multi_key
        (NamedKey::Convert, 0xff23),               // henkan
        (NamedKey::CrSel, 0xfd1c),                 // 3270_CursorSelect
        (NamedKey::Eject, 0x1008_ff2c),               // XF86Eject
        (NamedKey::EraseEof, 0xfd06),              // 3270_EraseEOF
        (NamedKey::ExSel, 0xfd1b),                 // 3270_ExSelect
        (NamedKey::Execute, 0xff62),               // execute
        (NamedKey::GroupFirst, 0xfe0c),            // key-12
        (NamedKey::GroupLast, 0xfe0e),             // key-14
        (NamedKey::GroupNext, 0xfe08),             // key-8
        (NamedKey::GroupPrevious, 0xfe0a),         // key-10
        (NamedKey::Hankaku, 0xff29),               // hankaku
        (NamedKey::Help, 0xff6a),                  // help
        (NamedKey::Hibernate, 0x1008_ffa8),           // XF86Hibernate
        (NamedKey::Hiragana, 0xff25),              // hiragana
        (NamedKey::HiraganaKatakana, 0xff27),      // hiragana-katakana
        (NamedKey::KanaMode, 0xff2d),              // kana-lock
        (NamedKey::KanjiMode, 0xff21),             // kanji
        (NamedKey::LaunchApplication1, 0x1008_ff33),  // XF86MyComputer
        (NamedKey::LaunchApplication2, 0x1008_ff1d),  // XF86Calculator
        (NamedKey::LaunchCalendar, 0x1008_ff20),      // XF86Calendar
        (NamedKey::LaunchMail, 0x1008_ff19),          // XF86Mail
        (NamedKey::LaunchMediaPlayer, 0x1008_ff87),   // XF86Video
        (NamedKey::LaunchMusicPlayer, 0x1008_ff92),   // XF86Music
        (NamedKey::LaunchPhone, 0x1008_ff6e),         // XF86Phone
        (NamedKey::LaunchScreenSaver, 0x1008_ff2d),   // XF86ScreenSaver
        (NamedKey::LaunchSpreadsheet, 0x1008_ff5c),   // XF86Excel
        (NamedKey::LaunchWebBrowser, 0x1008_ff2e),    // XF86WWW
        (NamedKey::LaunchWebCam, 0x1008_ff8f),        // XF86WebCam
        (NamedKey::LaunchWordProcessor, 0x1008_ff89), // XF86Word
        (NamedKey::LogOff, 0x1008_ff61),              // XF86LogOff
        (NamedKey::MailForward, 0x1008_ff90),         // XF86MailForward
        (NamedKey::MailReply, 0x1008_ff72),           // XF86Reply
        (NamedKey::MailSend, 0x1008_ff7b),            // XF86Send
        (NamedKey::MediaAudioTrack, 0x1008_ff9b),     // XF86AudioCycleTrack
        (NamedKey::MediaFastForward, 0x1008_ff97),    // XF86AudioForward
        (NamedKey::MediaPause, 0x1008_ff31),          // XF86AudioPause
        (NamedKey::MediaPlay, 0x1008_ff14),           // XF86AudioPlay
        (NamedKey::MediaRecord, 0x1008_ff1c),         // XF86AudioRecord
        (NamedKey::MediaRewind, 0x1008_ff3e),         // XF86AudioRewind
        (NamedKey::MediaStop, 0x1008_ff15),           // XF86AudioStop
        (NamedKey::MediaTrackNext, 0x1008_ff17),      // XF86AudioNext
        (NamedKey::MediaTrackPrevious, 0x1008_ff16),  // XF86AudioPrev
        (NamedKey::ModeChange, 0xff7e),            // Mode_switch
        (NamedKey::New, 0x1008_ff68),                 // XF86New
        (NamedKey::NonConvert, 0xff22),            // muhenkan
        (NamedKey::Open, 0x1008_ff6b),                // XF86Open
        (NamedKey::Play, 0xfd16),                  // 3270_Play
        (NamedKey::Power, 0x1008_ff21),               // XF86PowerDown
        (NamedKey::PreviousCandidate, 0xff3e),     // PreviousCandidate
        (NamedKey::RandomToggle, 0x1008_ff99),        // XF86AudioRandomPlay
        (NamedKey::Romaji, 0xff24),                // romaji
        (NamedKey::Save, 0x1008_ff77),                // XF86Save
        (NamedKey::Select, 0xff60),                // select
        (NamedKey::SingleCandidate, 0xff3c),       // SingleCandidate
        (NamedKey::SpellCheck, 0x1008_ff7c),          // XF86Spell
        (NamedKey::SplitScreenToggle, 0x1008_ff7d),   // XF86SplitScreen
        (NamedKey::Standby, 0x1008_ff10),             // XF86Standby
        (NamedKey::Subtitle, 0x1008_ff9a),            // XF86Subtitle
        (NamedKey::VideoModeNext, 0x1008_fe22),       // XF86Next_VMode
        (NamedKey::WakeUp, 0x1008_ff2b),              // XF86WakeUp
        (NamedKey::Zenkaku, 0xff28),               // zenkaku
        (NamedKey::ZenkakuHankaku, 0xff2a),        // zenkaku-hankaku
        (NamedKey::ZoomIn, 0x1008_ff8b),              // XF86ZoomIn
        (NamedKey::ZoomOut, 0x1008_ff8c),             // XF86ZoomOut
    ] {
        assert_eq!(
            RenderApp::translate_keysym(&Key::Named(key)),
            expected,
            "{key:?}"
        );
    }
}

/// A pointer over a `(surface :id ID ...)` glyph names the surface, the
/// place in it as a fraction, and whose it is, from the one hit test every
/// pointer event makes (`resolve_surface_hit`).
#[test]
fn a_pointer_over_a_surface_says_where_in_it_and_whose_it_is() {
    use romacs_display_protocol::types::{Color, DisplayFrameId};
    let mut app = make_test_app(800, 600, 2.0);
    let window = app.frame_windows.primary_window_mut().unwrap();
    window.render.set_emacs_frame_id(0x42);
    let mut frame = FrameGlyphBuffer::with_size(800.0, 600.0);
    crate::render_thread::place_frame(&mut frame, DisplayFrameId::new(0x42), DisplayFrameId::new(0), 0.0, 0.0, 0, 0.0, Color::BLACK, 1.0);
    frame.presentation_id = PresentationId::new(5);
    let mut frame_b = romacs_display_protocol::FrameGlyphBuilder::new(&mut frame);
    frame_b.add_surface((romacs_display_protocol::SurfaceId::new(9), romacs_display_protocol::SurfacePresentation::default()), (240.0, 20.0, frame_b.slot_row(20.0)), (80.0, 40.0), romacs_display_protocol::FaceId::new(0));
    window.render.set_current_frame(Some(frame));
    let window = app.frame_windows.primary_window().unwrap();
    let hit = |x, y| app.resolve_surface_hit(window, (x, y, 0x42));
    let role = crate::render_thread::pointer_events::SurfaceRole::Lisp;
    assert_eq!(hit(260.0, 30.0), Some(crate::render_thread::pointer_events::SurfaceHitAt { id: 9, u: 0.25, v: 0.25, role }));
    assert_eq!(hit(10.0, 10.0), None, "no surface there");
    assert_eq!(RenderApp::surface_target_for_frame_window(&window.render, 0x42, (260.0, 30.0), RenderApp::surfaces_of(None, window)), Some((9, 0.25, 0.25)), "the shader's fraction, as before");
}

/// A press over a `(surface :id ID ...)` glyph reaches the evaluator in the
/// frame's logical pixels at any scale: the device position divided by the
/// window's scale factor. The evaluator's posn for that point names the
/// surface and the place in it in those pixels (romacs-vm's
/// `tests/surface_pointer.rs`); the surface's own fraction is the same at
/// every scale.
#[test]
fn a_press_over_a_surface_reaches_the_evaluator_in_logical_pixels_at_any_scale() {
    use romacs_display_protocol::types::DisplayFrameId;
    use winit::dpi::PhysicalPosition;
    use winit::event::{ElementState, MouseButton};
    for scale in [1.0_f32, 2.0] {
        let (mut app, emacs) = make_test_app_with_input(800, 600, f64::from(scale));
        let window_id = winit::window::WindowId::from_raw(1);
        app.frame_windows.primary_winit_id = Some(window_id);
        let window = app.frame_windows.primary_window_mut().unwrap();
        window.render.set_emacs_frame_id(0x42);
        let mut frame = FrameGlyphBuffer::with_size(800.0, 600.0);
        crate::render_thread::place_frame(&mut frame, DisplayFrameId::new(0x42), DisplayFrameId::new(0), 0.0, 0.0, 0, 0.0, Color::BLACK, 1.0);
        frame.presentation_id = PresentationId::new(5);
        let at = (240.0, 20.0, frame.slot_row(20.0));
        romacs_display_protocol::FrameGlyphBuilder::new(&mut frame).add_surface((romacs_display_protocol::SurfaceId::new(9), romacs_display_protocol::SurfacePresentation::default()), at, (80.0, 40.0), romacs_display_protocol::FaceId::new(0));
        window.render.set_current_frame(Some(frame));

        app.handle_cursor_moved(window_id, PhysicalPosition::new(f64::from(260.0 * scale), f64::from(30.0 * scale)));
        app.handle_mouse_input(window_id, ElementState::Pressed, MouseButton::Left);
        let presses: Vec<_> = std::iter::from_fn(|| emacs.input_rx.try_recv().ok())
            .map(|event| match event {
                crate::thread_comm::InputEvent::Tracked { event, .. } => *event,
                event => event,
            })
            .filter_map(|event| match event {
                crate::thread_comm::InputEvent::PositionedPointer(input)
                    if matches!(input.action, crate::thread_comm::PointerAction::Button { pressed: true, .. }) =>
                {
                    Some((input.position.x, input.position.y))
                }
                _ => None,
            })
            .collect();
        assert_eq!(presses, [(260.0, 30.0)], "at scale {scale}");
        let window = app.frame_windows.primary_window().unwrap();
        let fraction = RenderApp::surface_target_for_frame_window(&window.render, 0x42, (260.0, 30.0), RenderApp::surfaces_of(None, window));
        assert_eq!(fraction, Some((9, 0.25, 0.25)), "at scale {scale}");
    }
}

/// The edges the evaluator got, in order.
fn key_edges(emacs: &crate::thread_comm::EmacsComms) -> Vec<KeyEdge> {
    std::iter::from_fn(|| emacs.input_rx.try_recv().ok())
        .filter_map(|event| match event {
            crate::thread_comm::InputEvent::KeyEdge(edge) => Some(edge),
            _ => None,
        })
        .collect()
}

#[test]
fn physical_keys_are_named_by_their_w3c_codes() {
    use winit::keyboard::NativeKeyCode;
    let code = |key| physical_key_code(PhysicalKey::Code(key));
    assert_eq!(code(KeyCode::KeyW), Some("KeyW"));
    assert_eq!(code(KeyCode::Digit0), Some("Digit0"));
    assert_eq!(code(KeyCode::ControlLeft), Some("ControlLeft"));
    assert_eq!(code(KeyCode::MetaRight), Some("SuperRight"));
    assert_eq!(code(KeyCode::F12), Some("F12"));
    assert_eq!(code(KeyCode::NumpadAdd), None);
    assert_eq!(physical_key_code(PhysicalKey::Unidentified(NativeKeyCode::Xkb(9))), None);
}

/// No edge goes while the evaluator has not asked for them: the default.
#[test]
fn key_edges_go_only_while_asked_for() {
    let (mut app, emacs) = make_test_app_with_input(200, 100, 1.0);
    app.send_key_edge(PhysicalKey::Code(KeyCode::KeyW), true, false);
    app.reset_key_edges();
    assert!(key_edges(&emacs).is_empty(), "off by default");

    app.handle_config(crate::thread_comm::ConfigCommand::KeyEdges(true));
    app.send_key_edge(PhysicalKey::Code(KeyCode::ControlLeft), true, false);
    app.modifiers = TransportModifierBit::Ctrl.mask();
    app.send_key_edge(PhysicalKey::Code(KeyCode::KeyW), true, false);
    app.send_key_edge(PhysicalKey::Code(KeyCode::KeyW), true, true);
    app.send_key_edge(PhysicalKey::Code(KeyCode::NumpadAdd), true, false);
    app.send_key_edge(PhysicalKey::Code(KeyCode::KeyW), false, false);
    app.reset_key_edges();
    let ctrl = TransportModifierBit::Ctrl.mask();
    let edge = |code, pressed, repeat| KeyEdge { code: Some(code), pressed, repeat, modifiers: ctrl };
    assert_eq!(key_edges(&emacs), [edge("ControlLeft", true, false), edge("KeyW", true, false), edge("KeyW", true, true), edge("KeyW", false, false), KeyEdge::RESET]);

    app.handle_config(crate::thread_comm::ConfigCommand::KeyEdges(false));
    app.send_key_edge(PhysicalKey::Code(KeyCode::KeyW), true, false);
    assert!(key_edges(&emacs).is_empty(), "off again");
}

#[test]
fn modifier_state_survives_a_gap_in_edge_delivery() {
    use crate::thread_comm::ConfigCommand::KeyEdges;
    for (native_first, held) in [(true, false), (false, false), (true, true), (false, true)] {
        let (mut app, emacs) = make_test_app_with_input(200, 100, 1.0);
        let ctrl = TransportModifierBit::Ctrl.mask();
        let send = |app: &mut crate::render_thread::RenderApp, code, pressed, mask| {
            if native_first { app.modifiers = mask; }
            app.send_key_edge(PhysicalKey::Code(code), pressed, false);
            if !native_first { app.modifiers = mask; }
        };
        app.handle_config(KeyEdges(true));
        if !held {
            send(&mut app, KeyCode::ControlLeft, true, ctrl);
            assert_eq!(key_edges(&emacs).len(), 1);
        }
        app.handle_config(KeyEdges(false));
        let expected = if held { ctrl } else { 0 };
        send(&mut app, KeyCode::ControlLeft, held, expected);
        assert!(key_edges(&emacs).is_empty());
        app.handle_config(KeyEdges(true));
        send(&mut app, KeyCode::ControlRight, true, ctrl);
        send(&mut app, KeyCode::ControlRight, false, expected);
        let got: Vec<_> = key_edges(&emacs).into_iter().map(|edge| (edge.pressed, edge.modifiers)).collect();
        assert_eq!(got, [(true, ctrl), (false, expected)], "native first {native_first}, left held {held}");
    }
}

/// A bare modifier's own edges say it held as it goes down and let go as
/// it comes up, before the platform's `ModifiersChanged` (Wayland sends it
/// after the key) and after it alike.
#[test]
fn a_bare_modifier_edge_carries_its_own_bit() {
    let (mut app, emacs) = make_test_app_with_input(200, 100, 1.0);
    app.handle_config(crate::thread_comm::ConfigCommand::KeyEdges(true));
    let (ctrl, alt) = (TransportModifierBit::Ctrl.mask(), TransportModifierBit::Meta.mask());
    app.send_key_edge(PhysicalKey::Code(KeyCode::ControlLeft), true, false);
    app.modifiers = ctrl;
    app.send_key_edge(PhysicalKey::Code(KeyCode::ControlLeft), false, false);
    app.modifiers = 0;
    app.send_key_edge(PhysicalKey::Code(KeyCode::AltRight), true, false);
    app.modifiers = alt | ctrl;
    app.send_key_edge(PhysicalKey::Code(KeyCode::ShiftLeft), true, false);
    let got: Vec<(Option<&str>, bool, u32)> = key_edges(&emacs).into_iter().map(|edge| (edge.code, edge.pressed, edge.modifiers)).collect();
    let shift = TransportModifierBit::Shift.mask();
    assert_eq!(got, [(Some("ControlLeft"), true, ctrl), (Some("ControlLeft"), false, 0), (Some("AltRight"), true, alt),
                     (Some("ShiftLeft"), true, alt | ctrl | shift)]);
}

/// Both of a family's keys down, one let go: the family is still held,
/// until the other goes too; focus loss forgets what was held.
#[test]
fn a_family_stays_held_while_either_key_is_down() {
    let (mut app, emacs) = make_test_app_with_input(200, 100, 1.0);
    app.handle_config(crate::thread_comm::ConfigCommand::KeyEdges(true));
    let ctrl = TransportModifierBit::Ctrl.mask();
    for (key, pressed) in [(KeyCode::ControlLeft, true), (KeyCode::ControlRight, true), (KeyCode::ControlLeft, false), (KeyCode::ControlRight, false)] {
        app.send_key_edge(PhysicalKey::Code(key), pressed, false);
        app.modifiers = ctrl;
    }
    let got: Vec<(Option<&str>, bool, u32)> = key_edges(&emacs).into_iter().map(|edge| (edge.code, edge.pressed, edge.modifiers)).collect();
    assert_eq!(got, [(Some("ControlLeft"), true, ctrl), (Some("ControlRight"), true, ctrl),
                     (Some("ControlLeft"), false, ctrl), (Some("ControlRight"), false, 0)]);
    app.modifiers = 0;
    app.send_key_edge(PhysicalKey::Code(KeyCode::ShiftRight), true, false);
    app.forget_held_keys();
    app.send_key_edge(PhysicalKey::Code(KeyCode::ShiftLeft), false, false);
    let got: Vec<u32> = key_edges(&emacs).into_iter().map(|edge| edge.modifiers).collect();
    assert_eq!(got, [TransportModifierBit::Shift.mask(), 0, 0], "the reset, then a release after it holds nothing");
}

/// A key that names no character is a function key to a policy that
/// tells them apart; a character, typed or by its keysym, is ordinary.
#[test]
fn keys_that_name_no_character_are_function_keys() {
    use romacs_display_protocol::modifier_policy::EventKind::{Function, Ordinary};
    assert_eq!(key_kind(FrontendKey::Character('q')), Ordinary);
    assert_eq!(key_kind(FrontendKey::Keysym(0x61)), Ordinary);
    assert_eq!(key_kind(FrontendKey::Keysym(0x0100_00e9)), Ordinary);
    assert_eq!(key_kind(FrontendKey::Event("ns-power-off")), Ordinary);
    for named in [0xff51, 0xff0d, 0xff09, 0xffbe, 0xffff] {
        assert_eq!(key_kind(FrontendKey::Keysym(named)), Function, "keysym {named:#x}");
    }
}

/// A control-text key gets Ctrl added where the platform's Control is
/// always Emacs's; where a policy cooked the mask (macOS), it stands, so
/// a Control key remapped to super is not made Ctrl again.
#[test]
fn control_text_adds_ctrl_only_to_an_uncooked_mask() {
    let (ctrl, super_) = (TransportModifierBit::Ctrl.mask(), TransportModifierBit::Super.mask());
    assert_eq!(control_text_modifiers(0, true), ctrl);
    assert_eq!(control_text_modifiers(super_, false), super_);
    assert_eq!(control_text_modifiers(ctrl, false), ctrl);
}

/// A modifier key that stands for no modifier (`none`) holds nothing in a
/// key edge, and its release leaves the other keys' bits alone.
#[test]
fn an_edge_of_a_key_that_is_no_modifier_holds_nothing() {
    let mut families = MODIFIER_KEYS;
    families[6].1 = None;
    families[4].1 = Some(TransportModifierBit::Super);
    let super_ = TransportModifierBit::Super.mask();
    let (mask, held) = edge_modifiers(&families, 0, 0, winit::keyboard::KeyCode::MetaLeft, true);
    assert_eq!(mask, 0);
    let (mask, held) = edge_modifiers(&families, mask, held, winit::keyboard::KeyCode::AltLeft, true);
    assert_eq!(mask, super_);
    let (mask, _) = edge_modifiers(&families, mask, held, winit::keyboard::KeyCode::MetaLeft, false);
    assert_eq!(mask, super_, "Option, super here, is still down");
}

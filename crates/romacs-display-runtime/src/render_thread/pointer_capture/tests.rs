//! Capture: the grab falls back from locking to confining where locking is
//! not supported (X11), raw motion sums into one relative event, buttons
//! are the surface's, and the render thread lets go on its own.

use super::*;
use crate::render_thread::surface_pointer::PointerCommand;
use crate::render_thread::surface_pointer::tests::{WINDOW, app_with_surface, pointer_events};
use crate::render_thread::window_events::transport_modifiers;
use crate::thread_comm::InputEvent;
use winit::error::NotSupportedError;
use winit::event::{KeyEvent, MouseButton};
use winit::keyboard::{KeyCode, KeyLocation, ModifiersState, PhysicalKey};

#[test]
fn locking_falls_back_to_confining_where_it_is_not_supported() {
    let asked = std::cell::RefCell::new(Vec::new());
    let x11 = |mode| {
        asked.borrow_mut().push(mode);
        match mode {
            CursorGrabMode::Locked => Err(NotSupportedError::new("locked cursor is not implemented on X11").into()),
            _ => Ok(()),
        }
    };
    assert_eq!(grab_pointer(x11), Ok(CursorGrabMode::Confined));
    assert_eq!(*asked.borrow(), [CursorGrabMode::Locked, CursorGrabMode::Confined]);
    assert_eq!(grab_pointer(|_| Ok(())), Ok(CursorGrabMode::Locked), "Wayland locks");
    assert_eq!(grab_pointer(|_| Err(RequestError::Ignored)), Err("the pointer could not be locked"));
    let neither = |mode| match mode {
        CursorGrabMode::Locked => Err(NotSupportedError::new("no").into()),
        _ => Err(RequestError::Ignored),
    };
    assert_eq!(grab_pointer(neither), Err("the pointer could not be confined"));
}

/// The app with surface 9 captured in `WINDOW`, as a successful grab
/// leaves it, the capture's own events read.
pub(in crate::render_thread) fn captured() -> (crate::render_thread::RenderApp, crate::thread_comm::EmacsComms) {
    let (mut app, emacs) = app_with_surface();
    let events = app.surface_pointers.captured(ActiveCapture { window_id: WINDOW, surface_id: 9, generation: 1 });
    app.send_surface_pointer(events);
    assert_eq!(pointer_events(&emacs).iter().map(|e| e.kind).collect::<Vec<_>>(),
               [SurfacePointerKind::Capture(PointerCaptureState::Active)]);
    (app, emacs)
}

#[test]
fn a_capture_with_no_focused_window_fails_and_says_why() {
    let (mut app, emacs) = app_with_surface();
    app.handle_pointer_command(PointerCommand::Capture { surface_id: 9, generation: 1, refusal: None });
    let failed = SurfacePointerKind::Capture(PointerCaptureState::Failed("the window is not focused"));
    assert_eq!(pointer_events(&emacs).iter().map(|e| (e.surface_id, e.kind)).collect::<Vec<_>>(), [(9, failed)]);
    assert!(app.surface_pointers.capture.is_none());
}

#[test]
fn raw_motion_sums_into_one_relative_event_and_buttons_are_the_surfaces() {
    let (mut app, emacs) = captured();
    for _ in 0..100 {
        app.pointer_device_motion(None, (2.0, -1.0));
    }
    app.handle_mouse_input(WINDOW, winit::event::ElementState::Pressed, MouseButton::Forward);
    app.handle_cursor_moved(WINDOW, winit::dpi::PhysicalPosition::new(260.0, 30.0));
    let all: Vec<_> = std::iter::from_fn(|| emacs.input_rx.try_recv().ok()).collect();
    assert!(!all.iter().any(|event| !matches!(event, InputEvent::SurfacePointer(_))), "no click or motion for Lisp's mouse: {all:?}");
    let kinds: Vec<_> = all.iter().filter_map(|event| match event { InputEvent::SurfacePointer(e) => Some(e.kind), _ => None }).collect();
    assert_eq!(kinds, [
        SurfacePointerKind::Relative { dx: 200.0, dy: -100.0 },
        SurfacePointerKind::Button { button: 5, pressed: true, u: None, v: None },
    ]);
}

#[test]
fn raw_motion_without_a_capture_sends_nothing() {
    let (mut app, emacs) = app_with_surface();
    app.pointer_device_motion(None, (5.0, 5.0));
    app.flush_surface_pointer_now();
    assert!(pointer_events(&emacs).is_empty());
}

fn key_g(state: winit::event::ElementState) -> WindowEvent {
    key(state, KeyCode::KeyG, "g", None)
}

fn key(state: winit::event::ElementState, code: KeyCode, logical: &str, text: Option<&str>) -> WindowEvent {
    WindowEvent::KeyboardInput {
        device_id: None,
        event: KeyEvent {
            physical_key: PhysicalKey::Code(code),
            logical_key: Key::Character(logical.into()),
            text: text.map(Into::into),
            location: KeyLocation::Standard,
            state,
            repeat: false,
            text_with_all_modifiers: None,
            key_without_modifiers: Key::Character(logical.into()),
        },
        is_synthetic: false,
    }
}

/// Each escape lets the capture go at once, without the evaluator: the
/// surface hears the reset, then the release.
#[test]
fn the_render_thread_lets_go_on_quit_focus_loss_occlusion_and_destruction() {
    let quit = || {
        let (mut app, emacs) = captured();
        app.modifiers = transport_modifiers(ModifiersState::CONTROL);
        app.pointer_window_event(WINDOW, &key_g(winit::event::ElementState::Pressed));
        (app, emacs)
    };
    let on = |event: WindowEvent| move || {
        let (mut app, emacs) = captured();
        app.pointer_window_event(WINDOW, &event);
        (app, emacs)
    };
    let cases: [(PointerResetReason, Box<dyn Fn() -> _>); 4] = [
        (PointerResetReason::Quit, Box::new(quit)),
        (PointerResetReason::FocusLost, Box::new(on(WindowEvent::Focused(false)))),
        (PointerResetReason::Occluded, Box::new(on(WindowEvent::Occluded(true)))),
        (PointerResetReason::Destroyed, Box::new(on(WindowEvent::Destroyed))),
    ];
    for (reason, escape) in cases {
        let (app, emacs) = escape();
        assert!(app.surface_pointers.capture.is_none(), "{reason:?}");
        assert_eq!(pointer_events(&emacs).iter().map(|e| (e.surface_id, e.kind)).collect::<Vec<_>>(), [
            (9, SurfacePointerKind::Reset(reason)),
            (9, SurfacePointerKind::Capture(PointerCaptureState::Released)),
        ], "{reason:?}");
    }
}

#[test]
fn g_alone_or_with_meta_is_no_quit() {
    for modifiers in [ModifiersState::empty(), ModifiersState::CONTROL | ModifiersState::ALT] {
        let (mut app, emacs) = captured();
        app.modifiers = transport_modifiers(modifiers);
        app.pointer_window_event(WINDOW, &key_g(winit::event::ElementState::Pressed));
        assert!(app.surface_pointers.capture.is_some(), "{modifiers:?}");
        assert!(pointer_events(&emacs).is_empty());
    }
}

/// Whatever the quit reads as C-g lets go: Caps Lock's G, another
/// layout's letter on the G key, or C-g's committed text alone.
#[test]
fn every_spelling_of_the_quit_lets_go() {
    use winit::event::ElementState::Pressed;
    for (event, modifiers) in [
        (key(Pressed, KeyCode::KeyG, "G", None), ModifiersState::CONTROL),
        (key(Pressed, KeyCode::KeyG, "\u{43f}", None), ModifiersState::CONTROL | ModifiersState::SHIFT),
        (key(Pressed, KeyCode::KeyU, "\u{43f}", Some("\u{7}")), ModifiersState::empty()),
    ] {
        let (mut app, _) = captured();
        app.modifiers = transport_modifiers(modifiers);
        app.pointer_window_event(WINDOW, &event);
        assert!(app.surface_pointers.capture.is_none(), "{event:?}");
    }
}

#[test]
fn a_release_lisp_asks_for_is_idempotent() {
    let (mut app, emacs) = captured();
    app.handle_pointer_command(PointerCommand::Release(PointerResetReason::Released));
    app.handle_pointer_command(PointerCommand::Release(PointerResetReason::BufferChanged));
    assert_eq!(pointer_events(&emacs).iter().map(|e| e.kind).collect::<Vec<_>>(), [
        SurfacePointerKind::Reset(PointerResetReason::Released),
        SurfacePointerKind::Capture(PointerCaptureState::Released),
    ]);
}

/// Without a capture, focus loss tells the surface holding a press that
/// no release will come.
#[test]
fn focus_loss_resets_a_held_press() {
    let (mut app, emacs) = app_with_surface();
    app.handle_pointer_command(PointerCommand::Subscribe(true));
    app.handle_cursor_moved(WINDOW, winit::dpi::PhysicalPosition::new(260.0, 30.0));
    app.handle_mouse_input(WINDOW, winit::event::ElementState::Pressed, MouseButton::Left);
    app.pointer_window_event(WINDOW, &WindowEvent::Focused(false));
    let kinds: Vec<_> = pointer_events(&emacs).iter().map(|e| e.kind).collect();
    assert_eq!(kinds.last(), Some(&SurfacePointerKind::Reset(PointerResetReason::FocusLost)));
}

/// Lisp's mouse button events, as `(button, pressed)`, and the surface's
/// pointer events, in the order the evaluator got them.
fn buttons_and_pointer(emacs: &crate::thread_comm::EmacsComms) -> (Vec<(u32, bool)>, Vec<SurfacePointerKind>) {
    let (mut buttons, mut pointer) = (Vec::new(), Vec::new());
    for event in std::iter::from_fn(|| emacs.input_rx.try_recv().ok()) {
        let event = match event { InputEvent::Tracked { event, .. } => *event, event => event };
        match event {
            InputEvent::PositionedPointer(input) => {
                if let crate::thread_comm::PointerAction::Button { button, pressed, .. } = input.action {
                    buttons.push((button, pressed));
                }
            }
            InputEvent::SurfacePointer(event) => pointer.push(event.kind),
            _ => {}
        }
    }
    (buttons, pointer)
}

/// A handler that captures on `down`: the press Lisp's mouse got before
/// the capture gets its release, so the command loop holds no button
/// (`mouse-drag-region`, the prompt's pressed state); a click made while
/// captured stays the surface's alone.
#[test]
fn a_press_made_before_a_capture_is_released_to_lisp() {
    use winit::event::ElementState::{Pressed, Released};
    let (mut app, emacs) = app_with_surface();
    app.handle_pointer_command(PointerCommand::Subscribe(true));
    app.handle_cursor_moved(WINDOW, winit::dpi::PhysicalPosition::new(260.0, 30.0));
    app.handle_mouse_input(WINDOW, Pressed, MouseButton::Left);
    let events = app.surface_pointers.captured(ActiveCapture { window_id: WINDOW, surface_id: 9, generation: 1 });
    app.send_surface_pointer(events);
    app.handle_mouse_input(WINDOW, Released, MouseButton::Left);
    app.handle_mouse_input(WINDOW, Pressed, MouseButton::Left);
    app.handle_mouse_input(WINDOW, Released, MouseButton::Left);
    app.flush_surface_pointer_now();
    let (buttons, pointer) = buttons_and_pointer(&emacs);
    assert_eq!(buttons, [(1, true), (1, false)], "the press before the capture, and its release");
    let button = |pressed| SurfacePointerKind::Button { button: 1, pressed, u: None, v: None };
    assert_eq!(pointer.iter().filter(|kind| matches!(kind, SurfacePointerKind::Button { .. })).count(), 4);
    assert_eq!(pointer[pointer.len() - 3..], [button(false), button(true), button(false)]);
}

/// While captured, a button past 5 is neither the surface's nor Lisp's,
/// as uncaptured it is no surface's.
#[test]
fn a_captured_button_past_five_goes_nowhere() {
    let (mut app, emacs) = captured();
    app.handle_mouse_input(WINDOW, winit::event::ElementState::Pressed, MouseButton::Button7);
    app.handle_mouse_input(WINDOW, winit::event::ElementState::Released, MouseButton::Button7);
    app.flush_surface_pointer_now();
    assert_eq!(buttons_and_pointer(&emacs), (vec![], vec![]));
}

/// A shader's click made before a capture ends when its button comes up
/// while captured: its `iMouse.zw` turn negative, as uncaptured. (Its
/// device is the DMA-BUF importer's, Linux's alone.)
#[cfg(target_os = "linux")]
#[test]
fn a_shader_click_made_before_a_capture_ends_with_its_release() {
    use winit::event::ElementState::{Pressed, Released};
    let Some((device, queue)) = crate::external_frames::helper_tests::importing_device() else {
        println!("skipped: no GPU");
        return;
    };
    let (mut app, _emacs) = app_with_surface();
    let mut renderer = romacs_renderer_wgpu::WgpuRenderer::offscreen(std::sync::Arc::new(device), std::sync::Arc::new(queue), 800, 600);
    let wgsl = "fn mainImage(fragCoord: vec2<f32>) -> vec4<f32> { return vec4<f32>(u.iMouse.xy, 0.0, 1.0); }";
    renderer.create_shader_surface(9, romacs_renderer_wgpu::shader_surface::SurfaceShaderLanguage::Wgsl, wgsl, &[], 80, 40, false, None, None, false).expect("a shader");
    app.renderer = Some(renderer);
    app.handle_cursor_moved(WINDOW, winit::dpi::PhysicalPosition::new(260.0, 30.0));
    app.handle_mouse_input(WINDOW, Pressed, MouseButton::Left);
    let mouse = |app: &crate::render_thread::RenderApp| app.renderer.as_ref().and_then(|renderer| renderer.surface_mouse(9)).expect("its iMouse");
    assert!(mouse(&app)[2] > 0.0, "clicked: {:?}", mouse(&app));
    let events = app.surface_pointers.captured(ActiveCapture { window_id: WINDOW, surface_id: 9, generation: 1 });
    app.send_surface_pointer(events);
    app.handle_mouse_input(WINDOW, Released, MouseButton::Left);
    assert!(mouse(&app)[2] < 0.0 && mouse(&app)[3] < 0.0, "released: {:?}", mouse(&app));
}

/// The evaluator's queue full: a capture's motion, clicks and focus-loss
/// release never hold the render thread, and reach the evaluator in the
/// order they came once it reads again, the motion waiting at the reset
/// dropped.
#[test]
fn a_full_queue_neither_holds_the_render_thread_nor_reorders() {
    use winit::event::ElementState::{Pressed, Released};
    let (mut app, emacs) = captured();
    let filler = SurfacePointerEvent { surface_id: 0, kind: SurfacePointerKind::Leave, modifiers: 0, generation: 0 };
    while app.comms.input_tx.try_send(InputEvent::SurfacePointer(filler)).is_ok() {}
    let input = emacs.input_rx.clone();
    // The evaluator reads again only later.
    let reader = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        std::iter::from_fn(|| input.recv_timeout(std::time::Duration::from_millis(500)).ok()).collect::<Vec<_>>()
    });
    let start = std::time::Instant::now();
    app.pointer_device_motion(None, (2.0, 0.0));
    app.handle_mouse_input(WINDOW, Pressed, MouseButton::Left);
    app.pointer_device_motion(None, (3.0, 0.0));
    app.handle_mouse_input(WINDOW, Released, MouseButton::Left);
    app.pointer_device_motion(None, (5.0, 0.0));
    app.pointer_window_event(WINDOW, &WindowEvent::Focused(false));
    let held = start.elapsed();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    // The loop's passes, each about to wait, until nothing waits.
    loop {
        app.flush_surface_pointer(romacs_display_protocol::frame_time::observe_platform_now());
        if app.surface_pointers.deadline().is_none() || std::time::Instant::now() > deadline { break }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let kinds: Vec<_> = reader.join().expect("the reader").into_iter()
        .filter_map(|event| match event { InputEvent::SurfacePointer(e) if e.surface_id == 9 => Some(e.kind), _ => None })
        .collect();
    assert!(held < std::time::Duration::from_millis(150), "the render thread waited {held:?}");
    let button = |pressed| SurfacePointerKind::Button { button: 1, pressed, u: None, v: None };
    assert_eq!(kinds, [
        SurfacePointerKind::Relative { dx: 2.0, dy: 0.0 },
        button(true),
        SurfacePointerKind::Relative { dx: 3.0, dy: 0.0 },
        button(false),
        SurfacePointerKind::Reset(PointerResetReason::FocusLost),
        SurfacePointerKind::Capture(PointerCaptureState::Released),
    ]);
}

/// Capturing the captured surface again ends the capture held, which hears
/// its own reset and release, before the new one answers as itself.
#[test]
fn a_capture_asked_again_ends_the_one_held_first() {
    let (mut app, emacs) = captured();
    app.handle_pointer_command(PointerCommand::Capture { surface_id: 9, generation: 2, refusal: None });
    let failed = SurfacePointerKind::Capture(PointerCaptureState::Failed("the window is not focused"));
    assert_eq!(pointer_events(&emacs).iter().map(|e| (e.kind, e.generation)).collect::<Vec<_>>(), [
        (SurfacePointerKind::Reset(PointerResetReason::Released), 1),
        (SurfacePointerKind::Capture(PointerCaptureState::Released), 1),
        (failed, 2),
    ]);
}

/// A press Lisp's mouse got before a capture, released while captured on
/// a full queue: neither its surface release nor Lisp's holds the render
/// thread, and Lisp's goes after the surface's, before the focus loss's
/// reset.
#[test]
fn a_release_lisp_gets_while_captured_waits_in_order_on_a_full_queue() {
    use winit::event::ElementState::{Pressed, Released};
    let (mut app, emacs) = app_with_surface();
    app.handle_pointer_command(PointerCommand::Subscribe(true));
    app.handle_cursor_moved(WINDOW, winit::dpi::PhysicalPosition::new(260.0, 30.0));
    app.handle_mouse_input(WINDOW, Pressed, MouseButton::Left);
    let events = app.surface_pointers.captured(ActiveCapture { window_id: WINDOW, surface_id: 9, generation: 1 });
    app.send_surface_pointer(events);
    let _ = buttons_and_pointer(&emacs);
    let filler = SurfacePointerEvent { surface_id: 0, kind: SurfacePointerKind::Leave, modifiers: 0, generation: 0 };
    while app.comms.input_tx.try_send(InputEvent::SurfacePointer(filler)).is_ok() {}
    let input = emacs.input_rx.clone();
    let reader = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        std::iter::from_fn(|| input.recv_timeout(std::time::Duration::from_millis(500)).ok()).collect::<Vec<_>>()
    });
    let start = std::time::Instant::now();
    app.handle_mouse_input(WINDOW, Released, MouseButton::Left);
    app.pointer_window_event(WINDOW, &WindowEvent::Focused(false));
    let held = start.elapsed();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        app.flush_surface_pointer(romacs_display_protocol::frame_time::observe_platform_now());
        if app.surface_pointers.deadline().is_none() || std::time::Instant::now() > deadline { break }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let heard: Vec<String> = reader.join().expect("the reader").into_iter()
        .map(|event| match event { InputEvent::Tracked { event, .. } => *event, event => event })
        .filter_map(|event| match event {
            InputEvent::SurfacePointer(e) if e.surface_id == 9 => Some(format!("surface {:?}", e.kind)),
            InputEvent::PositionedPointer(input) => Some(format!("lisp {:?}", input.action)),
            _ => None,
        })
        .collect();
    assert!(held < std::time::Duration::from_millis(150), "the render thread waited {held:?}");
    assert_eq!(heard.len(), 4, "{heard:#?}");
    assert!(heard[0].starts_with("surface Button { button: 1, pressed: false"), "{heard:#?}");
    assert!(heard[1].starts_with("lisp Button { button: 1, pressed: false"), "{heard:#?}");
    assert_eq!(heard[2..], ["surface Reset(FocusLost)", "surface Capture(Released)"]);
}

/// Under X11's confining grab each raw motion of the grabbed pointer
/// comes twice: the capture takes it once, and a motion repeated for real
/// twice; another master pointer's motion is not the capture's. A locking
/// grab's motion is taken as it comes.
#[test]
fn a_confining_grab_takes_its_own_pointers_raw_motion_once() {
    let grabbed = winit::event::DeviceId::from_raw(2);
    let other = winit::event::DeviceId::from_raw(8);
    let relative = |confined: bool, known: Option<winit::event::DeviceId>, deltas: &[(winit::event::DeviceId, (f64, f64))]| {
        let (mut app, emacs) = captured();
        if confined {
            app.surface_pointers.confine(ConfinedMotion::of(known));
        }
        for &(device, delta) in deltas {
            app.pointer_device_motion(Some(device), delta);
        }
        app.flush_surface_pointer_now();
        pointer_events(&emacs).iter().map(|e| e.kind).collect::<Vec<_>>()
    };
    let moved = |dx, dy| vec![SurfacePointerKind::Relative { dx, dy }];
    let ours = (grabbed, (3.0, 5.0));
    let theirs = (other, (3.0, 5.0));
    assert_eq!(relative(true, Some(grabbed), &[ours, ours]), moved(3.0, 5.0));
    assert_eq!(relative(true, Some(grabbed), &[ours, ours, ours, ours]), moved(6.0, 10.0), "a real repeat");
    assert_eq!(relative(true, Some(grabbed), &[theirs, ours, theirs, ours, theirs]), moved(3.0, 5.0), "another pointer's");
    assert_eq!(relative(true, None, &[ours, ours, theirs, ours, ours]), moved(6.0, 10.0), "the first to move, unknown");
    assert_eq!(relative(false, Some(grabbed), &[ours, ours]), moved(6.0, 10.0), "a lock's motion comes once");
}

/// Motion under a confining grab waits while the X server is asked which
/// pointer the grab holds: an answer for another capture is nothing; with
/// none come by the eighth motion, the pointer that moved first is taken,
/// and what waited goes as the capture takes it; and when the answer then
/// names another pointer, that one is the capture's from then on.
#[test]
fn motion_waits_for_the_grabbed_pointer_at_most_eight_motions() {
    let (two, eight) = (winit::event::DeviceId::from_raw(2), winit::event::DeviceId::from_raw(8));
    let mut motion = ConfinedMotion::asking(4);
    for step in 1..8 {
        assert_eq!(motion.take(Some(if step % 2 == 0 { two } else { eight }), (f64::from(step), 0.0)), None, "waits");
    }
    assert_eq!(motion.answered(3, Some(two)), None, "another capture's answer");
    assert_eq!(motion.take(Some(two), (8.0, 0.0)), Some((1.0 + 3.0 + 5.0 + 7.0, 0.0)), "the first to move, 8, guessed");
    assert_eq!(motion.take(Some(eight), (2.0, 1.0)), Some((2.0, 1.0)));
    assert_eq!(motion.answered(3, Some(two)), None, "another capture's answer still");
    assert_eq!(motion.take(Some(eight), (4.0, 1.0)), Some((4.0, 1.0)), "8 is still the guess");
    assert_eq!(motion.answered(4, Some(two)), None, "the answer names 2");
    assert_eq!(motion.take(Some(eight), (2.0, 1.0)), None, "8 is not the capture's now");
    assert_eq!(motion.take(Some(two), (3.0, 5.0)), Some((3.0, 5.0)));
    assert_eq!(motion.take(Some(two), (3.0, 5.0)), None, "its twin");
}

/// Once the X server named the grabbed pointer, a click settling the
/// motion changes nothing: another pointer's motion stays out, and the
/// grabbed one's twin is still dropped.
#[test]
fn settling_after_the_answer_keeps_the_named_pointer() {
    let (two, eight) = (winit::event::DeviceId::from_raw(2), winit::event::DeviceId::from_raw(8));
    let mut motion = ConfinedMotion::asking(4);
    assert_eq!(motion.answered(4, Some(two)), None);
    assert_eq!(motion.settle(), None);
    assert_eq!(motion.take(Some(eight), (3.0, 5.0)), None, "not the grabbed pointer");
    assert_eq!(motion.take(Some(two), (3.0, 5.0)), Some((3.0, 5.0)));
    assert_eq!(motion.take(Some(two), (3.0, 5.0)), None, "its twin");
}

/// A guess the answer confirms keeps the twin it awaits: a motion let
/// through on the guess, its twin coming after the answer, goes once.
#[test]
fn an_answer_confirming_the_guess_keeps_its_twin() {
    let two = winit::event::DeviceId::from_raw(2);
    let mut motion = ConfinedMotion::asking(4);
    assert_eq!(motion.take(Some(two), (3.0, 5.0)), None, "waits");
    assert_eq!(motion.settle(), Some((3.0, 5.0)), "a click: 2 guessed");
    assert_eq!(motion.answered(4, Some(two)), None, "2 named");
    assert_eq!(motion.take(Some(two), (3.0, 5.0)), None, "the twin");
    assert_eq!(motion.take(Some(two), (3.0, 5.0)), Some((3.0, 5.0)), "a real repeat");
}

/// The app captured in `WINDOW`, its grab's pointer asked of LOOKUP.
fn confined_asking(lookup: impl Fn(u32) -> Option<winit::event::DeviceId> + Send + 'static)
    -> (crate::render_thread::RenderApp, crate::thread_comm::EmacsComms) {
    let (mut app, emacs) = captured();
    app.surface_pointers.client_pointers = ClientPointers::with_lookup(lookup);
    app.confine_capture(Some(7), 1);
    (app, emacs)
}

/// An X server that never answers, its connection stalled at setup:
/// confining takes no time, and C-g lets go at once.
#[test]
fn a_stalled_lookup_holds_neither_the_capture_nor_its_quit() {
    let (stall, stalled) = std::sync::mpsc::channel::<()>();
    let start = std::time::Instant::now();
    let (mut app, emacs) = confined_asking(move |_| { let _ = stalled.recv(); None });
    assert!(start.elapsed() < std::time::Duration::from_millis(50), "confining waited {:?}", start.elapsed());
    app.pointer_device_motion(Some(winit::event::DeviceId::from_raw(2)), (3.0, 5.0));
    let start = std::time::Instant::now();
    quit(&mut app);
    assert!(start.elapsed() < std::time::Duration::from_millis(50), "the quit waited {:?}", start.elapsed());
    assert!(app.surface_pointers.capture.is_none());
    assert_eq!(pointer_events(&emacs).iter().map(|e| e.kind).collect::<Vec<_>>(),
               [SurfacePointerKind::Reset(PointerResetReason::Quit), SurfacePointerKind::Capture(PointerCaptureState::Released)]);
    drop(stall);
}

/// The X server names pointer 2 after motion of pointers 8 and 2 came:
/// pointer 2's, without its twin, goes; pointer 8's does not.
#[test]
fn motion_that_waited_goes_once_the_grabbed_pointer_is_named() {
    let (two, eight) = (winit::event::DeviceId::from_raw(2), winit::event::DeviceId::from_raw(8));
    let (answer, answered) = std::sync::mpsc::channel::<()>();
    let (mut app, emacs) = confined_asking(move |window| {
        assert_eq!(window, 7);
        answered.recv().ok().map(|()| winit::event::DeviceId::from_raw(2))
    });
    for device in [eight, two, two] {
        app.pointer_device_motion(Some(device), (3.0, 5.0));
    }
    assert!(pointer_events(&emacs).is_empty(), "waits for the answer");
    answer.send(()).expect("the lookup");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let heard = loop {
        // What a loop pass runs: no settling, the answer awaited.
        app.flush_surface_pointer(romacs_display_protocol::frame_time::observe_platform_now().plus(std::time::Duration::from_secs(1)));
        let heard = pointer_events(&emacs);
        if !heard.is_empty() || std::time::Instant::now() > deadline { break heard }
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    assert_eq!(heard.iter().map(|e| e.kind).collect::<Vec<_>>(), [SurfacePointerKind::Relative { dx: 3.0, dy: 5.0 }]);
}

/// The X server's answer wakes the event loop, and the motion that waited
/// goes on that wake alone, with no other event.
#[test]
fn an_answer_wakes_the_loop_and_what_waited_goes() {
    let (answer, answered) = std::sync::mpsc::channel::<()>();
    let (woke, wakes) = std::sync::mpsc::channel::<()>();
    let (mut app, emacs) = captured();
    app.surface_pointers.client_pointers = ClientPointers::with_lookup(move |_| answered.recv().ok().map(|()| winit::event::DeviceId::from_raw(2)));
    let woke = std::sync::Mutex::new(woke);
    app.surface_pointers.client_pointers.wake_with(move || { let _ = woke.lock().expect("the waker").send(()); });
    app.confine_capture(Some(7), 1);
    app.pointer_device_motion(Some(winit::event::DeviceId::from_raw(2)), (3.0, 5.0));
    assert!(pointer_events(&emacs).is_empty(), "waits for the answer");
    answer.send(()).expect("the lookup");
    wakes.recv_timeout(std::time::Duration::from_secs(5)).expect("the loop woken");
    // What the woken loop runs before it waits again.
    app.flush_surface_pointer(romacs_display_protocol::frame_time::observe_platform_now().plus(std::time::Duration::from_secs(1)));
    assert_eq!(pointer_events(&emacs).iter().map(|e| e.kind).collect::<Vec<_>>(), [SurfacePointerKind::Relative { dx: 3.0, dy: 5.0 }]);
}

/// A click while the grabbed pointer is still asked for comes after the
/// motion before it, never ahead of it; the wheel too.
#[test]
fn a_click_or_wheel_never_overtakes_the_motion_that_waits() {
    let (stall, stalled) = std::sync::mpsc::channel::<()>();
    let (mut app, emacs) = confined_asking(move |_| { let _ = stalled.recv(); None });
    let two = winit::event::DeviceId::from_raw(2);
    app.pointer_device_motion(Some(two), (3.0, 5.0));
    app.handle_mouse_input(WINDOW, winit::event::ElementState::Pressed, MouseButton::Left);
    app.pointer_device_motion(Some(two), (1.0, 0.0));
    app.handle_mouse_wheel(WINDOW, Some(two), winit::event::MouseScrollDelta::LineDelta(0.0, 1.0), winit::event::TouchPhase::Moved);
    app.flush_surface_pointer_now();
    assert_eq!(pointer_events(&emacs).iter().map(|e| e.kind).collect::<Vec<_>>(), [
        SurfacePointerKind::Relative { dx: 3.0, dy: 5.0 },
        SurfacePointerKind::Button { button: 1, pressed: true, u: None, v: None },
        SurfacePointerKind::Relative { dx: 1.0, dy: 0.0 },
        SurfacePointerKind::Wheel { dx: 0.0, dy: 1.0, u: 0.5, v: 0.5 },
    ]);
    drop(stall);
}

/// A key while the grabbed pointer is still asked for never overtakes the
/// motion before it: that has gone when the key goes on to Lisp.
#[test]
fn a_key_never_overtakes_the_motion_that_waits() {
    let (stall, stalled) = std::sync::mpsc::channel::<()>();
    let (mut app, emacs) = confined_asking(move |_| { let _ = stalled.recv(); None });
    app.pointer_device_motion(Some(winit::event::DeviceId::from_raw(2)), (3.0, 5.0));
    assert!(pointer_events(&emacs).is_empty(), "waits");
    // The window's events reach this first, then the key goes to Lisp.
    app.pointer_window_event(WINDOW, &key(winit::event::ElementState::Pressed, KeyCode::KeyA, "a", Some("a")));
    assert_eq!(pointer_events(&emacs).iter().map(|e| e.kind).collect::<Vec<_>>(), [SurfacePointerKind::Relative { dx: 3.0, dy: 5.0 }]);
    drop(stall);
}

/// On a full input queue, motion settled into the outbox by a key stays
/// ahead of that key and its key edge: they wait behind it, and the render
/// thread waits for neither.
#[test]
fn a_key_on_a_full_queue_waits_behind_the_motion_before_it() {
    use crate::host_types::FrontendKey;
    let (mut app, emacs) = captured();
    app.key_edges = true;
    app.pointer_device_motion(None, (3.0, 5.0));
    let filler = SurfacePointerEvent { surface_id: 0, kind: SurfacePointerKind::Leave, modifiers: 0, generation: 0 };
    while app.comms.input_tx.try_send(InputEvent::SurfacePointer(filler)).is_ok() {}
    let input = emacs.input_rx.clone();
    let reader = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        std::iter::from_fn(|| input.recv_timeout(std::time::Duration::from_millis(500)).ok()).collect::<Vec<_>>()
    });
    let start = std::time::Instant::now();
    // As the window's key event goes: the capture's flush, the edge, the key.
    let a = key(winit::event::ElementState::Pressed, KeyCode::KeyA, "a", Some("a"));
    app.pointer_window_event(WINDOW, &a);
    app.send_key_edge(PhysicalKey::Code(KeyCode::KeyA), true, false);
    let pressed = InputEvent::Key { key: FrontendKey::Character('a'), modifiers: 0, pressed: true, emacs_frame_id: 0x42 };
    app.send_native_key(WINDOW, PhysicalKey::Code(KeyCode::KeyA), pressed, None);
    let held = start.elapsed();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        app.flush_surface_pointer(romacs_display_protocol::frame_time::observe_platform_now());
        if app.surface_pointers.deadline().is_none() || std::time::Instant::now() > deadline { break }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let heard: Vec<String> = reader.join().expect("the reader").into_iter()
        .map(|event| match event { InputEvent::Tracked { event, .. } => *event, event => event })
        .filter_map(|event| match event {
            InputEvent::SurfacePointer(e) if e.surface_id == 9 => Some(format!("surface {}", e.kind.name())),
            InputEvent::KeyEdge(_) => Some("key edge".to_owned()),
            InputEvent::Key { .. } => Some("key".to_owned()),
            _ => None,
        })
        .collect();
    assert!(held < std::time::Duration::from_millis(150), "the render thread waited {held:?}");
    assert_eq!(heard, ["surface relative", "key edge", "key"]);
}

/// An IME commit never overtakes the motion before it, waiting for the
/// grabbed pointer or to be sent: that has gone when the text goes.
#[test]
fn an_ime_commit_never_overtakes_the_motion_that_waits() {
    let (stall, stalled) = std::sync::mpsc::channel::<()>();
    let (mut app, emacs) = confined_asking(move |_| { let _ = stalled.recv(); None });
    app.pointer_device_motion(Some(winit::event::DeviceId::from_raw(2)), (3.0, 5.0));
    assert!(pointer_events(&emacs).is_empty(), "waits");
    app.pointer_window_event(WINDOW, &WindowEvent::Ime(winit::event::Ime::Commit("é".into())));
    assert_eq!(pointer_events(&emacs).iter().map(|e| e.kind).collect::<Vec<_>>(), [SurfacePointerKind::Relative { dx: 3.0, dy: 5.0 }]);
    drop(stall);
}

/// Focus lost on a full input queue: the evaluator hears it behind the
/// capture's end and the key edges' reset, and the render thread waits
/// for none of them.
#[test]
fn focus_lost_on_a_full_queue_comes_behind_its_resets() {
    let (mut app, emacs) = captured();
    app.key_edges = true;
    let filler = SurfacePointerEvent { surface_id: 0, kind: SurfacePointerKind::Leave, modifiers: 0, generation: 0 };
    while app.comms.input_tx.try_send(InputEvent::SurfacePointer(filler)).is_ok() {}
    let input = emacs.input_rx.clone();
    let reader = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        std::iter::from_fn(|| input.recv_timeout(std::time::Duration::from_millis(500)).ok()).collect::<Vec<_>>()
    });
    let start = std::time::Instant::now();
    // As the window's focus loss goes: the capture's escape, then focus.
    app.pointer_window_event(WINDOW, &WindowEvent::Focused(false));
    app.handle_native_focus(WINDOW, false);
    let held = start.elapsed();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        app.flush_surface_pointer(romacs_display_protocol::frame_time::observe_platform_now());
        if app.surface_pointers.deadline().is_none() || std::time::Instant::now() > deadline { break }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let heard: Vec<String> = reader.join().expect("the reader").into_iter()
        .map(|event| match event { InputEvent::Tracked { event, .. } => *event, event => event })
        .filter_map(|event| match event {
            InputEvent::SurfacePointer(e) if e.surface_id == 9 => Some(format!("surface {}", e.kind.name())),
            InputEvent::KeyEdge(_) => Some("key edge".to_owned()),
            InputEvent::WindowFocus { focused, .. } => Some(format!("focus {focused}")),
            _ => None,
        })
        .collect();
    assert!(held < std::time::Duration::from_millis(150), "the render thread waited {held:?}");
    assert_eq!(heard, ["surface reset", "surface capture", "key edge", "focus false"]);
}

/// Lisp asking for capture GENERATION of surface 9, as `PaintSender` does:
/// the command enters the channel, full or not.
fn ask(emacs: &crate::thread_comm::EmacsComms, generation: u64) {
    use crate::thread_comm::{ConfigCommand, RenderCommand};
    let command = PointerCommand::Capture { surface_id: 9, generation, refusal: None };
    emacs.cmd_tx.try_send(RenderCommand::Config(ConfigCommand::Pointer(command))).expect("sent");
}

fn captures_heard(emacs: &crate::thread_comm::EmacsComms) -> Vec<(SurfacePointerKind, u64)> {
    pointer_events(emacs).iter().map(|e| (e.kind, e.generation)).collect()
}

fn failed(reason: &'static str) -> SurfacePointerKind {
    SurfacePointerKind::Capture(PointerCaptureState::Failed(reason))
}

fn quit(app: &mut crate::render_thread::RenderApp) {
    app.modifiers = transport_modifiers(ModifiersState::CONTROL);
    app.pointer_window_event(WINDOW, &key_g(winit::event::ElementState::Pressed));
}

#[test]
fn late_events_after_retirement_cannot_refuse_a_new_grab() {
    let (mut app, emacs) = app_with_surface();
    app.retire_primary_window();
    app.frame_windows.prepare_primary(0x43, 800, 600, "replacement".into());
    app.frame_windows.primary_winit_id = Some(WindowId::from_raw(2));
    ask(&emacs, 1);
    for late in [WindowEvent::Focused(false), WindowEvent::Occluded(true), WindowEvent::Destroyed] {
        app.pointer_window_event(WINDOW, &late);
    }
    app.process_commands();
    // The grab reaches the native path, where this fixture has no focused window.
    assert_eq!(captures_heard(&emacs), [(failed("the window is not focused"), 1)]);
    ask(&emacs, 2);
    quit(&mut app);
    app.process_commands();
    assert_eq!(captures_heard(&emacs), [(failed("a quit came before the capture was taken"), 2)]);
}

#[test]
fn retirement_releases_a_grab_without_waiting_for_destroyed() {
    let (mut app, emacs) = captured();
    app.retire_primary_window();
    assert!(app.surface_pointers.capture.is_none());
    app.pointer_window_event(WINDOW, &WindowEvent::Destroyed);
    assert_eq!(captures_heard(&emacs), [
        (SurfacePointerKind::Reset(PointerResetReason::Destroyed), 1),
        (SurfacePointerKind::Capture(PointerCaptureState::Released), 1),
    ]);
}

#[test]
fn regaining_focus_before_dispatch_does_not_revive_a_waiting_capture() {
    for staged in [false, true] {
        let (mut app, emacs) = app_with_surface();
        ask(&emacs, 1);
        if staged {
            app.startup_commands.push_back(app.comms.cmd_rx.try_recv().unwrap());
        }
        app.pointer_window_event(WINDOW, &WindowEvent::Focused(false));
        app.pointer_window_event(WINDOW, &WindowEvent::Focused(true));
        app.process_commands();
        assert_eq!(captures_heard(&emacs), [(failed("the window lost focus before the capture was taken"), 1)]);
    }
}

#[test]
fn a_new_capture_after_focus_returns_can_supersede_the_old_one_before_dispatch() {
    let (mut app, emacs) = app_with_surface();
    ask(&emacs, 1);
    app.pointer_window_event(WINDOW, &WindowEvent::Focused(false));
    app.pointer_window_event(WINDOW, &WindowEvent::Focused(true));
    ask(&emacs, 2);
    app.process_commands();
    // The new request reaches the native grab path. This fixture has no native window.
    assert_eq!(captures_heard(&emacs), [(failed("the window is not focused"), 2)]);
}

/// A capture Lisp asked for before a C-g the render thread saw first is
/// refused at the drain that follows, never grabbed, and its generation
/// hears why; one asked for after that drain is tried as ever (here it
/// finds no focused window).
#[test]
fn a_capture_queued_before_a_quit_is_refused_at_the_next_drain() {
    let (mut app, emacs) = app_with_surface();
    ask(&emacs, 1);
    quit(&mut app);
    app.process_commands();
    assert!(app.surface_pointers.capture.is_none());
    assert_eq!(captures_heard(&emacs), [(failed("a quit came before the capture was taken"), 1)]);
    ask(&emacs, 2);
    app.process_commands();
    assert_eq!(captures_heard(&emacs), [(failed("the window is not focused"), 2)]);
}

/// A capture asked for while the command channel is full waits for no
/// room: it is queued at once, in order, so a C-g after it refuses it at
/// the next drain, never on a later one after the quit was forgotten.
#[test]
fn a_capture_asked_on_a_full_channel_is_queued_before_a_quit() {
    use crate::thread_comm::{ConfigCommand, RenderCommand};
    let (mut app, emacs) = app_with_surface();
    while emacs.cmd_tx.try_send(RenderCommand::Config(ConfigCommand::KeyEdges(false))).is_ok() {}
    ask(&emacs, 1);
    quit(&mut app);
    app.process_commands();
    assert!(app.surface_pointers.capture.is_none());
    assert_eq!(captures_heard(&emacs), [(failed("a quit came before the capture was taken"), 1)]);
    ask(&emacs, 2);
    app.process_commands();
    assert_eq!(captures_heard(&emacs), [(failed("the window is not focused"), 2)]);
}

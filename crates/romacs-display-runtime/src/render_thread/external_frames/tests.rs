//! The render thread's side of the frame socket, through its command
//! drains, with a stand-in for the helper on a socketpair.

use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use romacs_browser_proto::FRAME_CLASS;
use romacs_browser_proto::frame::{self, Paint, Plane};
use romacs_record::{Decoder, Hello};

use crate::external_frames::{Key, StreamId};
use crate::thread_comm::{AssetCommand, EmacsComms, InputEvent, RenderCommand, ThreadComms};
use romacs_display_protocol::SurfaceStreamEnd;
use crate::render_thread::RenderApp;

/// The stream the tests attach, and its producer KEY.
const STREAM: StreamId = StreamId(1);
fn page(producer: u64) -> Key { Key { stream: STREAM, producer } }

/// The longest a helper waits for an ack before dropping the paint.
const ACK_BOUND: Duration = Duration::from_millis(50);

/// An event loop's waker that counts its wakes.
#[derive(Debug, Default)]
struct Wakes(AtomicUsize);

impl winit::event_loop::EventLoopProxyProvider for Wakes {
    fn wake_up(&self) { self.0.fetch_add(1, Ordering::Relaxed); }
}

fn app() -> (RenderApp, EmacsComms) {
    let (emacs, render) = ThreadComms::new().split();
    let app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string()
    );
    (app, emacs)
}

/// Attach a socket as stream 1, as the session's sender does: open, then
/// sent to the render thread. The helper's end.
fn attach(app: &RenderApp, emacs: &EmacsComms) -> UnixStream {
    let (ours, theirs) = UnixStream::pair().expect("a socketpair");
    app.external_frames.shared.open_stream(STREAM);
    emacs.cmd_tx.try_send(RenderCommand::Asset(AssetCommand::ExternalFramesAttach { stream_id: 1, stream: theirs })).expect("sent");
    ours
}

/// As the helper: read the display's hello, send a paint of page 1 (bound
/// to nothing), and time its ack.
fn paint_and_time_the_ack(helper: &UnixStream) -> Duration {
    helper.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
    let mut decoder = Decoder::default();
    let mut buffer = [0u8; 4096];
    let mut next = |decoder: &mut Decoder| loop {
        if let Some(record) = decoder.pop().expect("records") {
            return record;
        }
        let count = romacs_record::channel::receive(helper, &mut buffer, &mut Vec::new()).expect("the display answered");
        assert!(count > 0, "the display hung up");
        decoder.push(&buffer[..count]);
    };
    assert!(Hello::read(&next(&mut decoder)).is_ok(), "the display greets first");
    let file = std::fs::File::open("/dev/null").expect("a descriptor to send");
    let paint = Paint { page: 1, seq: 1, width: 4, height: 4, format: u32::from_le_bytes(*b"AR24"), modifier: 0, planes: vec![Plane { stride: 16, offset: 0, size: 64 }] };
    let mut bytes = Vec::new();
    romacs_record::record::encode(1, FRAME_CLASS, frame::PAINT, &paint.encode(), &mut bytes);
    // CLOCK: a stopwatch around one paint's round trip, in a test.
    let start = Instant::now();
    romacs_record::channel::send_all(helper, &bytes, &[std::os::fd::AsFd::as_fd(&file)]).expect("the paint went");
    let ack = next(&mut decoder);
    let took = start.elapsed();
    assert_eq!((ack.class, ack.kind), (FRAME_CLASS, frame::ACK));
    assert_eq!(frame::read_ack(&ack.payload).expect("an ack"), (1, 1));
    took
}

/// B6: on an idle loop, the attach's own wake is the one drain that runs:
/// it starts the import thread, which acks the first paint within the
/// helper's bound, with no other wake.
#[test]
fn an_attach_on_an_idle_loop_is_read_at_once() {
    let (mut app, emacs) = app();
    let waker = winit::event_loop::EventLoopProxy::new(Arc::new(Wakes::default()));
    assert!(!app.process_commands_with_waker(Some(waker.clone())), "the loop ran once and went idle");
    let helper = attach(&app, &emacs);
    assert!(!app.process_commands_with_waker(Some(waker)));
    let took = paint_and_time_the_ack(&helper);
    println!("attach on an idle loop: first paint acked in {took:?}");
    assert!(took < ACK_BOUND, "acked in {took:?}");
    assert!(app.external_frames.pending.is_empty() && !app.external_frames.reading.is_empty());
}

/// A socket attached before the loop runs (no waker yet) is read from the
/// loop's first drain.
#[test]
fn an_attach_before_the_loop_runs_is_read_from_its_first_drain() {
    let (mut app, emacs) = app();
    let helper = attach(&app, &emacs);
    assert!(!app.process_commands());
    assert!(!app.external_frames.pending.is_empty(), "no waker yet: parked");
    let waker = winit::event_loop::EventLoopProxy::new(Arc::new(Wakes::default()));
    assert!(!app.process_commands_with_waker(Some(waker)));
    assert!(app.external_frames.pending.is_empty());
    assert!(paint_and_time_the_ack(&helper) < ACK_BOUND);
}

/// A page the session binds (`PaintSender::bind_external_surface`) is
/// bound for the import thread at once, with no command drained: a paint
/// it makes as soon as it is shown finds its surface.
#[test]
fn a_page_the_session_binds_is_bound_at_once() {
    let (app, _emacs) = app();
    let sessions = Arc::clone(&app.comms.external_bindings);
    assert_eq!(sessions.bind(page(1), 40), None);
    assert_eq!(app.external_frames.shared.binding(page(1)).map(|binding| binding.surface), Some(40));
}

/// B7: an install the import thread left for a page the render thread has
/// since unbound, or for a helper since replaced, is never installed.
#[test]
fn an_install_for_a_binding_since_changed_is_dropped() {
    let Some((device, queue)) = romacs_renderer_wgpu::gpu_policy::test_gpu::renderer_device("Romacs Browser Frames Test") else {
        println!("skipped: no GPU");
        return;
    };
    let (mut app, _emacs) = app();
    app.external_frames.generation = 1;
    app.external_frames.shared.set_gpu(Some(crate::external_frames::Gpu { device: device.clone(), queue, generation: 1 }));
    let texture = || romacs_renderer_wgpu::renderer::external_surfaces::texture(&device, (8, 8), wgpu::TextureFormat::Bgra8UnormSrgb);
    let install = |app: &RenderApp, producer: u64| {
        let binding = app.external_frames.shared.binding(page(producer)).expect("bound");
        crate::external_frames::Install { key: page(producer), surface: binding.surface, epoch: binding.epoch, texture: texture(), generation: 1 }
    };
    app.external_frames.shared.bind(page(1), 40);
    let current = install(&app, 1);
    assert_eq!(app.current_installs(vec![current]).len(), 1, "a current binding's install goes in");
    let stale = install(&app, 1);
    app.free_external_surface(40);
    assert!(app.current_installs(vec![stale]).is_empty(), "unbound since its copy");
    app.external_frames.shared.bind(page(1), 40);
    let stale = install(&app, 1);
    let (_helper, theirs) = UnixStream::pair().expect("a socketpair");
    app.handle_external_frames_attach(STREAM, theirs);
    assert!(app.current_installs(vec![stale]).is_empty(), "its helper was replaced since");
}

/// B7: as the render thread exits, the import thread's socket is shut,
/// which ends it: the helper's end reads the end of the stream.
#[test]
fn exiting_ends_the_import_thread() {
    let (mut app, emacs) = app();
    let waker = winit::event_loop::EventLoopProxy::new(Arc::new(Wakes::default()));
    let helper = attach(&app, &emacs);
    assert!(!app.process_commands_with_waker(Some(waker)));
    app.shutdown_external_frames();
    helper.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
    // At most the display's hello, sent if the thread ran before the shut,
    // then the end of the stream: a read that timed out would fail here.
    let mut rest = Vec::new();
    std::io::Read::read_to_end(&mut &helper, &mut rest).expect("the display hung up");
    let mut decoder = Decoder::default();
    decoder.push(&rest);
    while let Some(record) = decoder.pop().expect("records") {
        assert!(Hello::read(&record).is_ok(), "only a hello: {record:?}");
    }
    assert!(app.external_frames.reading.is_empty() && app.external_frames.shared.kept_keys().is_empty());
}

/// Two top-level windows, frames A and B, neither dirty, each last showing
/// the surface paired with it.
#[cfg(target_os = "linux")]
fn two_frames(app: &mut RenderApp, (a, shown_a): (u64, u32), (b, shown_b): (u64, u32)) {
    use crate::render_thread::frame_windows::{FrameKey, GuiFrameWindowManager};
    let mut windows = GuiFrameWindowManager::new();
    windows.prepare_primary(a, 800, 600, "a".into());
    let first = windows.windows.remove(&FrameKey::Adopted(a)).expect("frame A");
    windows.prepare_primary(b, 800, 600, "b".into());
    let second = windows.windows.remove(&FrameKey::Pending).or_else(|| windows.windows.remove(&FrameKey::Adopted(b))).expect("frame B");
    for (key, mut window, shown) in [(a, first, shown_a), (b, second, shown_b)] {
        window.render.compositor.dirty = false;
        window.render.compositor.note_shown_surfaces(std::collections::HashSet::from([shown]));
        windows.windows.insert(FrameKey::Adopted(key), window);
    }
    app.frame_windows = windows;
}

/// Whether frame KEY was marked to draw again; the mark is cleared.
#[cfg(target_os = "linux")]
fn take_dirty(app: &mut RenderApp, key: u64) -> bool {
    let window = app.frame_windows.windows.get_mut(&crate::render_thread::frame_windows::FrameKey::Adopted(key)).expect("the frame");
    std::mem::take(&mut window.render.compositor.dirty)
}

/// The narrowed redraw, measured: the real helper paints an animated page
/// into surface 40, shown on frame A only; frame B shows surface 41. Each
/// pass of the render thread's surface service is one loop wake. A is asked
/// a frame at the page's rate, B never.
// The real helper paints through DMA-BUFs: Linux.
#[cfg(target_os = "linux")]
#[test]
fn a_page_painting_asks_frames_only_of_the_window_showing_it() {
    const SPAN: Duration = Duration::from_secs(3);
    let Some((device, queue)) = crate::external_frames::helper_tests::importing_device() else { return };
    let (mut app, _emacs) = app();
    let renderer = romacs_renderer_wgpu::WgpuRenderer::offscreen(Arc::new(device.clone()), Arc::new(queue.clone()), 800, 600);
    app.renderer = Some(renderer);
    app.external_frames.generation = 1;
    two_frames(&mut app, (1, 40), (2, 41));
    app.external_frames.shared.bind(page(1), 40);
    let shared = Arc::clone(&app.external_frames.shared);
    let (mut asked_a, mut asked_b) = (0u32, 0u32);
    let gpu = crate::external_frames::Gpu { device, queue, generation: 1 };
    let watched = crate::external_frames::helper_tests::watch_an_animated_page(gpu, &shared, SPAN, || {
        app.service_external_frames();
        app.redraw_written_surfaces();
        asked_a += u32::from(take_dirty(&mut app, 1));
        asked_b += u32::from(take_dirty(&mut app, 2));
        std::thread::sleep(Duration::from_micros(500));
    });
    let Some((sent, acked, dropped)) = watched else { return };
    let rate = |count: u32| f64::from(count) / SPAN.as_secs_f64();
    println!("two frames, page on A: helper sent {sent} acked {acked} dropped {dropped}; frames asked: A {:.1}/s, B {:.1}/s", rate(asked_a), rate(asked_b));
    assert!(asked_a > 0, "the window showing the page draws it");
    assert_eq!(asked_b, 0, "the other window is never asked a frame");
}

/// A peer the import thread refuses (its hello shares no class) hears the
/// end at once, though the render thread holds a duplicate of its socket;
/// the render thread lets that duplicate go at its next service.
#[test]
fn a_refused_peer_hears_the_end_and_its_socket_is_let_go() {
    let (mut app, emacs) = app();
    let waker = winit::event_loop::EventLoopProxy::new(Arc::new(Wakes::default()));
    app.process_commands_with_waker(Some(waker.clone()));
    let helper = attach(&app, &emacs);
    app.process_commands_with_waker(Some(waker));
    helper.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
    let mut hello = Vec::new();
    Hello { epoch: 0, pid: 1, classes: vec![romacs_record::ClassRange::new(77, "other", 1..=1)] }.record().encode_into(&mut hello);
    romacs_record::channel::send_all(&helper, &hello, &[]).expect("hello");
    let mut buffer = [0u8; 256];
    while romacs_record::channel::receive(&helper, &mut buffer, &mut Vec::new()).expect("the end, not a timeout") > 0 {}
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.external_frames.reading.is_empty() {
        assert!(Instant::now() < deadline, "the ended thread's socket is still held");
        app.service_external_frames();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(stream_ends(&emacs), [(1, SurfaceStreamEnd::Error)], "Lisp hears the end");
}

/// The streams whose end the evaluator was told, and how.
fn stream_ends(emacs: &EmacsComms) -> Vec<(u64, SurfaceStreamEnd)> {
    std::iter::from_fn(|| emacs.input_rx.try_recv().ok())
        .filter_map(|event| match event {
            InputEvent::SurfaceStreamEnded { stream_id, reason } => Some((stream_id, reason)),
            _ => None,
        })
        .collect()
}

/// A peer that hangs up is heard as closed; a stream detached first is
/// not heard at all: Lisp ended it.
#[test]
fn a_peer_hanging_up_is_heard_and_a_detach_is_not() {
    let (mut app, emacs) = app();
    let waker = winit::event_loop::EventLoopProxy::new(Arc::new(Wakes::default()));
    app.process_commands_with_waker(Some(waker.clone()));
    drop(attach(&app, &emacs));
    app.process_commands_with_waker(Some(waker.clone()));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.external_frames.reading.is_empty() {
        assert!(Instant::now() < deadline, "the ended thread's socket is still held");
        app.service_external_frames();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(stream_ends(&emacs), [(1, SurfaceStreamEnd::Closed)]);
    let _helper = attach(&app, &emacs);
    app.process_commands_with_waker(Some(waker));
    app.handle_external_frames_detach(STREAM);
    std::thread::sleep(Duration::from_millis(50));
    app.service_external_frames();
    assert!(stream_ends(&emacs).is_empty(), "{:?}", app.external_frames.reading.keys().collect::<Vec<_>>());
}

/// A peer hanging up after Lisp detached its stream, before the render
/// thread drains the detach, is not heard: the stream is Lisp's no more.
#[test]
fn a_peer_hanging_up_before_the_detach_drains_is_not_heard() {
    let (mut app, emacs) = app();
    let waker = winit::event_loop::EventLoopProxy::new(Arc::new(Wakes::default()));
    let helper = attach(&app, &emacs);
    app.process_commands_with_waker(Some(waker));
    // The sender's detach: closed now, its command still queued.
    emacs.cmd_tx.try_send(RenderCommand::Asset(AssetCommand::ExternalFramesDetach { stream_id: STREAM.0 })).expect("sent");
    app.external_frames.shared.close_stream(STREAM);
    drop(helper);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.external_frames.reading.is_empty() {
        assert!(Instant::now() < deadline, "the ended thread's socket is still held");
        app.service_external_frames();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(stream_ends(&emacs).is_empty());
}

/// An ended thread's note lets go only its own socket: one attached since
/// on the same stream keeps reading.
#[test]
fn an_ended_thread_lets_go_only_its_own_socket() {
    let mut frames = super::ExternalFrames::new(Arc::default());
    let (socket, _peer) = UnixStream::pair().expect("a socketpair");
    frames.reading.insert(STREAM, (2, socket));
    assert!(frames.forget_ended(&[(STREAM, 1, SurfaceStreamEnd::Closed)]).is_empty(), "an earlier thread's end is not the stream's");
    assert!(frames.reading.contains_key(&STREAM), "a later attach's socket stays");
    assert_eq!(frames.forget_ended(&[(STREAM, 2, SurfaceStreamEnd::Closed)]), [(STREAM, SurfaceStreamEnd::Closed)]);
    assert!(frames.reading.is_empty());
}

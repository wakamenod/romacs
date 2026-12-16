//! Native windows mirror live top-level Lisp frames. The first window
//! exists before Lisp starts. Further ones share its GPU and command loop,
//! but never wait for each other's window creation or presentation.
use crate::fonts::residency;
use super::{Frame, PaintSender, Paints, Shown, Vm, Wait, diagnostic_line, diagnostics,
            next_presentation, paint, presentation::Presentation, prompt};
use romacs_display_runtime::paint_host::INITIAL_FRAME;
use romacs_layout_input::FrameSnapshot;
use std::{cell::RefCell, collections::BTreeMap, rc::Rc, time::Duration};

#[derive(Default)]
struct Window {
    opening: Option<crossbeam_channel::Receiver<Result<(), String>>>,
    /// Last scene while another frame is selected.
    shown: Option<Shown>,
    pending: Option<u64>,
    accepted: Option<romacs_vm::DisplayAcceptance>,
    iconified: bool,
    title: Option<String>,
}

#[derive(Default)]
pub(super) struct Roots {
    /// Empty until Lisp first makes another frame.
    windows: BTreeMap<u64, Window>,
    /// Dropping an unanswered realization asks the bridge to destroy its
    /// window. Keep its receiver until answered if we explicitly hid it,
    /// so a delayed answer cannot tear down a later incarnation.
    closing: Vec<crossbeam_channel::Receiver<Result<(), String>>>,
    initialized: bool,
}

impl Roots {
    pub fn update_title(&mut self, id: u64, title: &str) -> bool {
        let Some(window) = self.windows.get_mut(&id) else { return false };
        if window.title.as_deref() == Some(title) { return false; }
        window.title = Some(title.to_owned());
        true
    }

    pub fn snapshot(&self, id: u64) -> Option<&FrameSnapshot> {
        self.windows.get(&id)?.shown.as_ref().map(|s| &*s.frame.snapshot)
    }

    pub fn active(&self) -> bool { self.initialized }

    pub fn visible(&self, id: u64) -> bool {
        if self.initialized { self.windows.contains_key(&id) } else { id == INITIAL_FRAME }
    }

    pub fn shown<'a>(&'a self, id: u64, previous: &'a Shown) -> &'a Shown {
        self.windows.get(&id).and_then(|w| w.shown.as_ref()).unwrap_or(previous)
    }

    fn bootstrap(&mut self) {
        if !self.initialized {
            self.windows.insert(INITIAL_FRAME, Window::default());
            self.initialized = true;
        }
    }

    /// A prompt can be the first redisplay after make-frame.
    pub fn ensure(&mut self, id: u64, width: u32, height: u32, sender: &PaintSender) -> Result<(), String> {
        if !self.initialized && id == INITIAL_FRAME { return Ok(()); }
        self.bootstrap();
        if let std::collections::btree_map::Entry::Vacant(slot) = self.windows.entry(id) {
            let ready = sender.realize(id, width, height, "Romacs".into())?;
            slot.insert(Window { opening: Some(ready), ..Window::default() });
        }
        Ok(())
    }

    pub fn hide_all(&mut self, sender: &PaintSender, images: &residency::Shared) -> Result<(), String> {
        self.reconcile(&[], sender, images)
    }

    /// The server already waited for this window's native surface.
    pub fn opened(&mut self, id: u64) {
        self.initialized = true;
        self.windows.insert(id, Window::default());
    }

    pub fn independent(&self) -> bool { self.windows.len() > 1 }

    pub fn reconcile(&mut self, roots: &[romacs_vm::NativeRoot], sender: &PaintSender, images: &residency::Shared) -> Result<(), String> {
        self.bootstrap();
        let visible: std::collections::BTreeSet<_> = roots.iter().filter(|r| r.visible).map(|r| r.id).collect();
        for gone in self.windows.keys().filter(|id| !visible.contains(id)).copied().collect::<Vec<_>>() {
            sender.hide(gone)?;
            images.borrow_mut().forget(gone);
            if let Some(ready) = self.windows.remove(&gone).and_then(|w| w.opening) {
                self.closing.push(ready);
            }
        }
        for root in roots.iter().filter(|r| r.visible) {
            self.ensure(root.id, root.width, root.height, sender)?;
            if let Some(window) = self.windows.get_mut(&root.id) && window.iconified != root.iconified {
                sender.set_minimized(root.id, root.iconified)?;
                window.iconified = root.iconified;
            }
        }
        Ok(())
    }

    /// The selected scene supersedes the last inactive view of this root.
    pub fn clear_peer(&mut self, id: u64) {
        if let Some(window) = self.windows.get_mut(&id) {
            window.shown = None;
            window.accepted = None;
        }
    }

    pub fn peer_scene(&self, id: u64) -> romacs_vm::PeerScene {
        let scene = self.windows.get(&id).and_then(|w|
            Some((Rc::clone(&w.shown.as_ref()?.frame.snapshot), w.accepted.clone()?)));
        match scene {
            Some((snapshot, accepted)) => romacs_vm::PeerScene::Shown(snapshot, accepted),
            None => romacs_vm::PeerScene::Missing,
        }
    }

    pub fn prompt_peer(&mut self, snapshot: Rc<FrameSnapshot>, presentation: u64, ends: Vec<romacs_vm::WindowEnd>,
                       tab_bar: Vec<(f32, f32)>, accepted: romacs_vm::DisplayAcceptance) {
        if let Some(window) = self.windows.get_mut(&snapshot.id) {
            window.accepted = Some(accepted);
            let frame = Frame { snapshot, selected: None, animations: Vec::new() };
            window.pending = Some(presentation);
            window.shown = Some(Shown { frame, ends, presentation, tab_bar });
        }
    }

    /// Retire each presentation against its own native window. A hidden
    /// window may receive no callbacks for the rest of the session.
    pub fn retire(&mut self, sender: &PaintSender) -> Result<(), String> {
        self.closing.retain(|ready| matches!(ready.try_recv(), Err(crossbeam_channel::TryRecvError::Empty)));
        for (&id, window) in &mut self.windows {
            if let Some(ready) = &window.opening {
                match ready.try_recv() {
                    Ok(result) => {
                        window.opening = None;
                        if let Err(error) = result {
                            // The render thread also queues a window-failed event.
                            eprintln!("romacs: {error}");
                            window.pending = None;
                            continue;
                        }
                    }
                    Err(crossbeam_channel::TryRecvError::Empty) => continue,
                    Err(error) => return Err(error.to_string()),
                }
            }
            if let Some(p) = window.pending
                && let Ok(rendered) = sender.wait_for_render(id, p, Duration::ZERO) {
                window.pending = None;
                if diagnostics() {
                    diagnostic_line(&serde_json::json!({"diagnostic":"paint","frame":id,
                        "presentation":rendered.presentation,"unresolved_face_text_total":rendered.unresolved_face_text_total}));
                }
            }
        }
        Ok(())
    }
}

type Host = Rc<RefCell<prompt::Shared>>;

/// Retiring the selected presentation releases idle auto-save, even
/// when a timer has already requested the next one.
pub(super) fn retire_selected(paints: Paints<'_>, live: &mut Presentation, previous: &Shown) -> bool {
    let mut retired = false;
    if let Some((in_flight, submitted)) = live.in_flight() {
        let root = paints.host.borrow().painted_id();
        if let Ok(diagnostic) = paints.sender.wait_for_render(root, in_flight, Duration::ZERO) {
            live.completed(in_flight);
            if diagnostics() { crate::diagnostic_line(&serde_json::json!({"diagnostic":"paint","frame":root,"presentation":diagnostic.presentation,
                "buffer_versions":previous.frame.snapshot.windows.iter().map(|w|w.snapshot.buffer_version).collect::<Vec<_>>(),
                "unresolved_face_text_total":diagnostic.unresolved_face_text_total})); }
            if crate::tracing() {
                crate::diagnostic_line(&serde_json::json!({"diagnostic":"latency-render","presentation":in_flight,
                    "units":"ns","submit_to_render_observed_ns":submitted.elapsed().as_nanos(),
                    "render_semantics":"renderer-successful-submit-not-compositor-present"}));
            }
            retired = true;
        } else if let Some((undrawn, waited)) = live.stall_warning(crate::presentation::render_stall()) {
            // A window the compositor does not draw (another workspace,
            // minimized) gets no frame callbacks; its paint renders when
            // it shows. Editing goes on, its paints coalesced meanwhile.
            eprintln!("romacs: render stalled: presentation {undrawn} undrawn for {:.1}s \
                       (window hidden?); editing continues and repaints when it shows", waited.as_secs_f64());
        }
    }
    retired
}

/// Run change hooks once, as a parkable turn. They may change the set of
/// frames, so reconcile it before taking the first snapshot of this batch.
pub(super) fn prepare(vm: &mut Vm, waits: &mut romacs_vm_gui::turn_waits::TurnWaits,
                      paints: Paints<'_>, live: &mut Presentation,
                      size: (&mut u32, &mut u32)) -> Result<(), String> {
    vm.redisplay_begin();
    vm.defer_parse()?;
    let id = waits.next_id();
    if let Some(wait) = vm.run_redisplay_turn(id)? { waits.park_lisp(id, wait); }
    synchronize(vm, paints, live, size)
}

/// A selection change transfers an outstanding paint to its own window.
/// The incoming frame may submit immediately even if the old one is hidden.
pub(super) fn synchronize(vm: &mut Vm, paints: Paints<'_>, live: &mut Presentation,
                          (view_width, view_height): (&mut u32, &mut u32)) -> Result<(), String> {
    let Paints { host, sender, images, .. } = paints;
    if !host.borrow().window_shown() || (!host.borrow().roots.active() && vm.initial_root_only()) { return Ok(()); }
    let frames = vm.native_roots();
    let selected = vm.selected_root_id();
    let mut shared = host.borrow_mut();
    let old = shared.painted_id();
    let count = shared.roots.windows.len();
    shared.roots.reconcile(&frames, sender, images)?;
    if old != selected || count != shared.roots.windows.len() { live.changed(); }
    if old != selected || !shared.roots.visible(old) {
        if !shared.roots.visible(old) { shared.painted = None; }
        if let Some((id, _)) = live.in_flight() {
            if let Some(window) = shared.roots.windows.get_mut(&old) { window.pending = Some(id); }
            live.completed(id);
        }
        shared.title = crate::title::Title::default();
    }
    if let Some(frame) = frames.iter().find(|f| f.id == selected) {
        (*view_width, *view_height) = (frame.width, frame.height);
    }
    shared.roots.retire(sender)
}

/// Take a snapshot reference out of the host before consulting Lisp.
fn stale(vm: &mut Vm, host: &RefCell<prompt::Shared>, id: u64) -> bool {
    let scene = host.borrow().roots.peer_scene(id);
    vm.peer_stale(scene).unwrap_or(true)
}

pub(super) fn peers_changed(vm: &mut Vm, host: &RefCell<prompt::Shared>) -> bool {
    if !host.borrow().roots.active() { return false; }
    let selected = vm.selected_root_id();
    vm.native_roots().iter().any(|r| r.visible && r.id != selected && stale(vm, host, r.id))
}

/// Lisp formatting a caption can delete the selected frame. In that case
/// restart from the new selection before using any cached dimensions.
pub(super) fn selected(vm: &mut Vm, paints: Paints<'_>, id: u64, g1: bool, width: u32, height: u32) -> Result<Option<Frame>, String> {
    let current = |vm: &Vm| vm.selected_root_matches(id, width, height);
    if !current(vm) { return Ok(None); }
    let next = super::frame(vm, g1, width, height);
    if !current(vm) { return Ok(None); }
    let next = next?;
    crate::title::consider(vm, paints.sender, paints.host);
    Ok(current(vm).then_some(next))
}

/// Freeze nonselected frames before the selected one, so the active frame's
/// metrics and input wishes are the ones the next command sees.
pub(super) fn peers(vm: &mut Vm, host: &Host, engine: &RefCell<romacs_layout::LayoutEngine>,
                    paints: Paints<'_>) -> Result<(), String> {
    if !host.borrow().roots.active() { return Ok(()); }
    let selected = vm.selected_root_id();
    for root in vm.native_roots().into_iter().filter(|r| r.visible) {
        let id = root.id;
        if id == selected {
            host.borrow_mut().roots.clear_peer(id);
            continue;
        }
        let lost = paints.images.borrow().must_repaint(paints.sender, id);
        if !lost && !stale(vm, host, id) { continue; }
        if vm.root_size(id).is_none() { continue; }
        // Titles, tab captions and mode lines can delete their own frame.
        crate::title::peer(vm, paints.sender, host, id);
        if vm.root_size(id).is_none() { continue; }
        let result = vm.frame_snapshot_of(id, root.width, root.height);
        if vm.root_size(id).is_none() { continue; }
        let snapshot = result?;
        let frame = Frame { snapshot: Rc::new(snapshot), selected: None, animations: vm.text_animations()? };
        let same = host.borrow().roots.windows.get(&id).and_then(|w| w.shown.as_ref()).is_some_and(|s| s.frame == frame);
        let accepted = vm.display_acceptance()?;
        if let Some(w) = host.borrow_mut().roots.windows.get_mut(&id) { w.accepted = Some(accepted); }
        if same && !lost { continue; }
        let p = next_presentation(host)?;
        let shown = paint(&mut engine.borrow_mut(), vm, paints, p, frame, Wait::Peer, &mut None)?;
        if let Some(w) = host.borrow_mut().roots.windows.get_mut(&id) {
            w.pending = Some(p);
            w.shown = Some(shown);
        }
    }
    Ok(())
}

/// Ignore events already queued when Lisp deleted their frame.
pub(super) fn close(vm: &mut Vm, root: u64) -> Result<bool, String> {
    if !vm.native_roots().iter().any(|r| r.id == root) { return Ok(true); }
    match vm.close_root(root) {
        Ok(deleted) => Ok(deleted),
        Err(error) => { crate::echo::show(vm, &error)?; Ok(true) }
    }
}

pub(super) fn window_event(vm: &mut Vm, host: &Host, engine: &RefCell<romacs_layout::LayoutEngine>,
                           event: &crate::InputEvent, root: u64, (view_width, view_height): (&mut u32, &mut u32)) -> Result<bool, String> {
    use crate::InputEvent;
    if matches!(event, InputEvent::WindowFailed { .. }) {
        if let Err(error) = vm.window_failed(root) { crate::echo::show(vm, &error)?; }
        return Ok(true);
    }
    if !matches!(event, InputEvent::WindowResize { .. } | InputEvent::WindowFocus { .. }) { return Ok(false); }
    let selected = vm.selected_root_id() == root;
    if !selected && !vm.native_roots().iter().any(|r| r.id == root) { return Ok(true); }
    match *event {
        InputEvent::WindowFocus { focused, .. } => {
            if let Err(error) = vm.focus_root(root, focused) { crate::echo::show(vm, &error)?; }
        }
        InputEvent::WindowResize { width, height, scale_factor, .. } if width > 0 && height > 0 => {
            vm.set_root_scale(root, prompt::device_scale(scale_factor));
            if selected {
                if vm.root_size(root) != Some((width, height)) {
                    (*view_width, *view_height) = (width, height);
                    if let Some(server) = host.borrow_mut().server.as_mut() { server.size = (width, height); }
                    let (lh, cw) = crate::measure::frame_cell(vm, engine)?;
                    vm.set_frame_geometry(width, height, lh, cw)?;
                }
            } else {
                vm.resize_root(root, width, height)?;
            }
        }
        _ => {}
    }
    Ok(true)
}

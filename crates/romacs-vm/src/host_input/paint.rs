//! A read shows the selected prompt and any stale top-level peer windows.
use super::{hand_typing, with_waiting};
use crate::{Result, Vm};

/// The last accepted scene for an unselected native frame.
pub enum PeerScene {
    /// The host has no visible display.
    Hidden,
    /// The frame needs its first scene or a resource was invalidated.
    Missing,
    /// Compare the last snapshot and its invalidation stamps with live state.
    Shown(std::rc::Rc<romacs_layout_input::FrameSnapshot>, crate::DisplayAcceptance),
}

/// One redisplay request: the frozen frame, the selected window's id, and
/// how long freezing the frame took (for latency traces).
pub struct HostFrame<'a> {
    pub frame: romacs_layout_input::FrameSnapshot,
    /// Native windows during a read. None for the visible bootstrap window alone.
    pub roots: Option<Vec<crate::NativeRoot>>,
    pub selected: u64,
    /// The minibuffer window's id: its snapshot is the frame's last
    /// window, or a child frame's when one hosts it.
    pub minibuffer: u64,
    pub snapshot: std::time::Duration,
    /// The pending command step's window in this frame (`Vm::typing_picture`),
    /// for the host to say what it painted of it.
    pub typing: Option<crate::TypingPicture>,
    /// The frame is the first to show a native key's effect
    /// (`Vm::typing_awaits_frame`): the host submits it as such.
    pub input: bool,
    /// The host's receipt for the scene it submitted, left None when it
    /// submitted none: either settles the pending step (typing.rs).
    pub submission: &'a mut Option<romacs_display_protocol::submission::SubmissionReceipt>,
    /// The text animations drawn over this frame (`Vm::text_animations`).
    pub text_animations: Vec<(u64, romacs_display_protocol::text_animation::TextAnimation)>,
}

/// The frame frozen at START (`threaded::redisplay`), handed to the host to
/// paint, and the layout it reports applied.
pub(super) fn paint(vm: &mut Vm, started: std::time::Instant, frame: Result<romacs_layout_input::FrameSnapshot>) -> Result<()> {
    let frame = frame?;
    let snapshot = crate::host::monotonic().saturating_duration_since(started);
    let selected = vm.selected_window_value()?;
    let selected = vm.window(selected)?.id;
    let minibuffer = vm.window(vm.mini_window())?.id;
    let text_animations = vm.text_animations()?;
    let typing = vm.typing_picture(&frame);
    let input = vm.typing_awaits_frame();
    let mut submission = None;
    let roots = (!vm.initial_root_only()).then(|| vm.native_roots());
    let painted = HostFrame { frame, roots, selected, minibuffer, snapshot, text_animations, typing, input, submission: &mut submission };
    let ends = with_waiting(vm, |wait| wait.host.redisplay(painted))?;
    match &submission { Some(receipt) => vm.typing_submitted(receipt), None => vm.typing_unchanged() }
    hand_typing(vm);
    vm.display_apply_layout(&ends)?;
    vm.redisplay_done(crate::host::monotonic().saturating_duration_since(started));
    Ok(())
}

impl Vm {
    /// Freeze new or stale peers before the selected frame, leaving the
    /// selected frame's metrics and input wishes in effect for the read.
    pub(crate) fn show_peers(&mut self) -> Result<()> {
        if self.initial_root_only() { return Ok(()); }
        for root in self.native_roots() {
            let id = root.id;
            if !root.visible || id == self.selected_root_id() { continue; }
            let scene = with_waiting(self, |w| w.host.peer_scene(id));
            if !self.peer_stale(scene).unwrap_or(true) || self.root_size(id).is_none() { continue; }
            // REENTRY(frame_title_for, clean): only native ids and dimensions are live
            let title = self.frame_title_for(id).ok().flatten();
            let Some((width, height)) = self.root_size(id) else { continue };
            // REENTRY(frame_snapshot_of, clean): the title and geometry are native data
            let frame = self.frame_snapshot_of(id, width, height);
            if self.root_size(id).is_none() { continue; }
            let accepted = self.display_acceptance()?;
            let ends = with_waiting(self, |w| w.host.redisplay_peer(frame?, title, accepted))?;
            self.display_apply_layout(&ends)?;
        }
        Ok(())
    }
}

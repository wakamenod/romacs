//! Frame ingestion and cursor target extraction.

use super::RenderApp;
use super::frame_windows::{
    GuiFrameRenderState, newly_active_presentation,
};
use crate::render_thread::cursor::CursorTarget;

struct CursorSyncOutcome {
    target: CursorTarget,
}

impl RenderApp {
    pub(super) fn ingest_paint(&mut self, scene: crate::thread_comm::PaintScene) {
        let crate::thread_comm::PaintScene { root: mut frame, children, text_animations, input } = scene;
        // Startup paints name the initial frame before the adoption command arrives.
        let root = frame.frame_placement.frame().get();
        let id = if root == crate::paint_host::INITIAL_FRAME && self.frame_windows.primary_frame_id().is_none() {
            0
        } else { root };
        let Some(window) = self.frame_windows.get_mut(id) else { return };
        if window.lifecycle.native().is_some_and(|native| !native.composites_alpha()) {
            frame.background_alpha = 1.0;
        }
        let current = window.render.compositor.current_frame.as_ref();
        if crate::paint_host::validate_frame(&frame).is_err()
            || crate::paint_host::validate_children(&frame, &children).is_err()
            || current.is_some_and(|current| {
                current.presentation_id.get() >= frame.presentation_id.get()
            })
        {
            return;
        }
        // Seam P already owns its font projection: no matrix materialization
        // or Lisp is needed for this full paint.
        super::frame_stats::note_scene_commit(
            romacs_display_protocol::frame_time::observe_platform_now(),
        );
        // The frame names the animations drawn over it: the last frame's
        // are gone with it.
        window.render.compositor.text_animations.replace(text_animations);
        // A key's effect stays in every newer scene of this window until drawn.
        let carried = matches!(window.scene, super::state::SceneDraw::Arrived { input: true });
        window.scene = super::state::SceneDraw::Arrived { input: input || carried };
        let shown: Vec<u64> = children.iter().map(|c| c.frame_placement.frame().get()).collect();
        for gone in std::mem::take(&mut window.scene_children) {
            if !shown.contains(&gone) {
                window.remove_child_frame(gone);
            }
        }
        window.scene_children = shown;
        self.ingest_root(id, frame);
        for child in children {
            self.update_child(id, child);
        }
    }

    fn ingest_root(&mut self, id: u64, frame: romacs_display_protocol::frame_glyphs::FrameGlyphBuffer) {
        let frame_id = frame.frame_placement.frame();
        let face_transition = self.render_policy.face_transition();
        if let Some(root) = self
            .frame_windows
            .get_mut(id)
            .map(|ws| &mut ws.render)
        {
            let transitions = &mut root.compositor.face_transitions;
            match face_transition {
                Some(duration) => {
                    let now = romacs_display_protocol::frame_time::observe_platform_now().into_instant();
                    transitions.observe(&frame, now, duration);
                }
                None => transitions.settle(),
            }
            let presentation = Self::ingest_top_level_render_frame(root, frame);
            if let Some(activated) = presentation {
                self.comms.send_input(
                    crate::thread_comm::InputEvent::PresentationActivated {
                        presentation: activated.get(),
                        emacs_frame_id: frame_id.get(),
                    },
                );
            }
        }
    }

    /// Install or update FRAME in its parent's window: its open, resize and drift animations, and the
    /// presentation events its activation or discard owes the producer.
    fn update_child(&mut self, parent: u64, frame: romacs_display_protocol::frame_glyphs::FrameGlyphBuffer) {
        let frame_id = frame.frame_placement.frame();
        if let Some(ws) = self.frame_windows.get_mut(parent) {
            ws.show_child_frame(frame_id.get());
            let old_presentation = ws
                .render
                .compositor
                .child_frames
                .frames
                .get(&frame_id.get())
                .map(|entry| entry.frame.presentation_id);
            let new_presentation = frame.presentation_id;
            if ws.render.update_child_frame(frame)
                && let Some(activated) =
                    newly_active_presentation(old_presentation, new_presentation)
            {
                self.comms.send_input(
                    crate::thread_comm::InputEvent::PresentationActivated {
                        presentation: activated.get(),
                        emacs_frame_id: frame_id.get(),
                    },
                );
            }
        }
    }

    fn ingest_top_level_render_frame(
        render: &mut GuiFrameRenderState,
        frame: romacs_display_protocol::frame_glyphs::FrameGlyphBuffer,
    ) -> Option<romacs_display_protocol::PresentationId> {
        let presentation = render.set_current_frame(Some(frame));
        Self::sync_render_cursor(render);
        render.mark_dirty();
        presentation
    }

    fn sync_render_cursor(render: &mut GuiFrameRenderState) -> Option<CursorSyncOutcome> {
        let mut active_cursor = render.compositor.current_frame.as_ref().and_then(|frame| {
            crate::render_thread::frame_windows::GuiFrameWindowManager::cursor_target_for_frame(
                render.emacs_frame_id,
                frame,
            )
        });

        if active_cursor.is_none() {
            for entry in render.compositor.child_frames.frames.values() {
                if let Some(cursor) = entry.frame.active_cursor() {
                    active_cursor = Some(CursorTarget::new(
                        cursor.window_id.get(),
                        cursor.rect(),
                        entry.frame_id,
                    ));
                    break;
                }
            }
        }

        if let Some(new_target) = active_cursor {
            if render.cursor.set_target(new_target.clone()) {
                render.mark_dirty();
            }
            Some(CursorSyncOutcome { target: new_target })
        } else if Self::cursor_blinked_off(render) {
            // The cursor's paint is off; its target stays the IME's anchor.
            None
        } else {
            render.cursor.clear_target();
            render.clear_ime_preedit();
            None
        }
    }

    /// RENDER's frame has its active cursor blinked off, not gone: IME
    /// state stands (`FrameGlyphBuffer::cursor_blinked_off`).
    pub(super) fn cursor_blinked_off(render: &GuiFrameRenderState) -> bool {
        render.compositor.current_frame.as_ref().is_some_and(|frame| frame.cursor_blinked_off)
    }

    /// Reconcile each window's cursor and IME anchor with its scene. While
    /// a buffer composes itself and knows where (`surface_ime`), the
    /// primary window's input method stands at that anchor instead.
    pub(super) fn refresh_frame_state(&mut self) {
        self.frame_windows.tick_top_level_child_frames();
        let anchored = self.surface_ime.anchored();
        let primary = self.frame_windows.primary_window().map(|window| window.render.emacs_frame_id);
        for window in self.frame_windows.windows.values_mut() {
            let sync = Self::sync_render_cursor(&mut window.render);
            if anchored.is_some() && Some(window.render.emacs_frame_id) == primary {
                continue;
            }
            if let Some(sync) = sync {
                Self::update_frame_window_ime_cursor_area_if_needed(window, &sync.target);
            } else if !Self::cursor_blinked_off(&window.render) {
                window.reset_ime_cursor_area();
                window.render.clear_ime_preedit();
            }
        }
        if let Some(wish) = anchored {
            self.place_surface_ime(wish);
        }
    }
}

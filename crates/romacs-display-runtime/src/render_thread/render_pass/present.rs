//! Handing one drawn frame to the platform, and publishing what it says about
//! the screen.
//!
//! Owns: the entry point the frame coordinator calls, the pre-present pacing
//! notification, the `queue().present` itself, and the child-frame
//! lifecycle tracing around the present.
//!
//! Must not: draw. Everything here runs after the draw order has either
//! produced a [`RenderedFrameSurface`] or given up with a typed failure.

use super::{RenderApp, RenderedFrameSurface};
use crate::render_thread::frame_sched::SubmissionResult;
use crate::render_thread::{frame_cost, frame_stats};

impl RenderApp {
    /// Render and present one top-level frame window, preserving the precise
    /// outcome for the frame coordinator.
    pub(in crate::render_thread) fn render_frame_window_hinted(
        &mut self,
        emacs_frame_id: u64,
        plan: &crate::render_thread::frame_sched::FramePlan,
    ) -> SubmissionResult {
        if self.lifecycle_flags.is_shutting_down() {
            return SubmissionResult::Skipped;
        }
        self.prepare_frame_state_for_render();
        self.refresh_frame_opacity();
        let class = plan.work.class();
        let presentation = self
            .frame_windows
            .get(emacs_frame_id)
            .and_then(|w| w.render.compositor.current_frame.as_ref())
            .map(|f| f.presentation_id)
            .unwrap_or_else(|| romacs_display_protocol::PresentationId::new(0));
        let reasons = if romacs_display_protocol::present_trace::enabled() {
            format!("{:?}", plan.reasons)
        } else {
            String::new()
        };
        let _draw = romacs_display_protocol::present_trace::enabled().then(|| {
            romacs_display_protocol::present_trace::DrawScope::begin(
                emacs_frame_id,
                presentation,
                class,
                reasons,
            )
        });
        let result = romacs_display_protocol::meter::spent(frame_cost::FRAME, || {
            self.render_frame_window_impl(emacs_frame_id)
        });
        frame_cost::say(presentation.get(), class, result);
        result
    }

    /// Tell the evaluator FRAME's PRESENTATION drew, with the window's
    /// atlas sample, and trace when the queue returned from presenting it
    /// (PRESENTED, `paint_host::trace_drawn`). Read the actual per-window
    /// renderer atlas only after successful drawing and presentation.
    /// Missing atlas is missing evidence, never zero. Once per presentation:
    /// a frame the render thread draws again on its own (effects, video)
    /// renders nothing new.
    fn report_rendered(&mut self, frame: u64, presentation: u64, presented: romacs_display_protocol::frame_time::EventTime) {
        #[cfg(target_os = "macos")]
        romacs_browser_proto::trace::note("present");
        if let Some(window) = self.frame_windows.get_mut(frame)
            && window.render.reported_presentation < presentation
            && let Some(atlas) = window.render.compositor.glyph_atlas.as_ref()
        {
            let unresolved_face_text_total = atlas.unresolved_face_text_total();
            window.render.reported_presentation = presentation;
            crate::paint_host::trace_drawn(frame, presentation, presented);
            self.comms.tell(crate::thread_comm::Fact::PresentationRendered { frame, presentation, unresolved_face_text_total });
        }
    }

    fn render_frame_window_impl(&mut self, emacs_frame_id: u64) -> SubmissionResult {
        // Dirty models were drawn above; this is what their textures show
        // while this frame composites them.
        let model_picture = self.model_picture();
        let Some(renderer) = self.renderer.as_mut() else {
            return SubmissionResult::Timeout;
        };
        let Some(window_state) = self.frame_windows.get_mut(emacs_frame_id) else {
            return SubmissionResult::Timeout;
        };
        // The drawn set describes this window's composite only.
        let _ = renderer.take_drawn_surfaces();

        // Every pass of this frame, root and non-root, records into one
        // queue submission, made before the present below.
        renderer.begin_frame_submission();
        let rendered = super::render_frame_window_contents_to_surface(
            renderer,
            window_state,
            &mut self.device_lost,
            &model_picture,
        );
        renderer.finish_frame_submission();
        let RenderedFrameSurface {
            output,
            frame,
            models,
        } = match rendered {
            Ok(rendered) => {
                romacs_display_protocol::present_trace::record(
                    romacs_display_protocol::present_trace::Stage::Submit,
                    emacs_frame_id,
                    rendered.frame.presentation_id,
                );
                rendered
            }
            Err(failure) => {
                let result = failure.submission_result();
                if result == SubmissionResult::Occluded {
                    // Not showing: it leaves every model's showing set.
                    self.note_models_window_gone(emacs_frame_id);
                }
                return result;
            }
        };
        let (child_frame_ids, removed_child_frame_ids) = self
            .frame_windows
            .get_mut(emacs_frame_id)
            .map(|window_state| {
                let child_frame_ids = window_state
                    .render
                    .compositor
                    .child_frames
                    .sorted_for_rendering()
                    .to_vec();
                let removed_child_frame_ids = std::mem::take(
                    &mut window_state
                        .render
                        .compositor
                        .pending_child_frame_removals_to_present,
                );
                (child_frame_ids, removed_child_frame_ids)
            })
            .unwrap_or_default();
        if !child_frame_ids.is_empty() || !removed_child_frame_ids.is_empty() {
            tracing::debug!(
                parent_frame_id = emacs_frame_id,
                child_frame_ids = ?child_frame_ids,
                removed_child_frame_ids = ?removed_child_frame_ids,
                "child_frame_lifecycle: present_begin"
            );
        }
        // Let winit arm platform pacing (the Wayland surface frame
        // callback) for the upcoming present; a no-op elsewhere.
        if let Some(window_state) = self.frame_windows.get(emacs_frame_id)
            && let Some(window) = window_state.window()
        {
            let (width, height) = window_state.content_size();
            let logical_size = crate::render_thread::state::emacs_pixels_from_window_size(
                width,
                height,
                window_state.scale_factor(),
            );
            self.presentation_observer.before_present(
                window.as_ref(),
                emacs_frame_id,
                frame.presentation_id,
                logical_size,
                window_state.scale_factor(),
            );
            window.pre_present_notify();
        }
        romacs_renderer_wgpu::diagnostics::gpu_done_after_submitted_work(
            renderer.queue(),
            emacs_frame_id,
            frame.presentation_id,
        );
        {
            use romacs_display_protocol::present_trace::{Span, Stage};
            let _present = Span::new(
                Stage::PresentCallStart,
                Stage::PresentCallEnd,
                emacs_frame_id,
                Some(frame.presentation_id),
            );
            romacs_display_protocol::meter::spent(frame_cost::PRESENT, || {
                renderer.queue().present(output);
            });
        }
        romacs_display_protocol::present_trace::record(
            romacs_display_protocol::present_trace::Stage::Present,
            emacs_frame_id,
            frame.presentation_id,
        );
        let presented = romacs_display_protocol::frame_time::observe_platform_now();
        self.report_rendered(emacs_frame_id, frame.presentation_id.get(), presented);
        if romacs_display_protocol::present_trace::enabled()
            && let Some(window_state) = self.frame_windows.get_mut(emacs_frame_id)
        {
            window_state.render.trace_last_drawn = Some(frame.presentation_id);
        }
        frame_stats::note_submission(presented);
        self.note_models_presented(emacs_frame_id, &models);

        if !child_frame_ids.is_empty() || !removed_child_frame_ids.is_empty() {
            tracing::debug!(
                parent_frame_id = emacs_frame_id,
                child_frame_ids = ?child_frame_ids,
                removed_child_frame_ids = ?removed_child_frame_ids,
                "child_frame_lifecycle: present_done"
            );
        }
        SubmissionResult::Submitted
    }
}

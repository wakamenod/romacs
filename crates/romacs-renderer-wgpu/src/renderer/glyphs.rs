//! Glyphs methods for WgpuRenderer.

use super::super::glyph_atlas::WgpuGlyphAtlas;
use super::super::vertex::{RectInstance, RectVertex};
use super::cursor_presentation::{InverseVideoCell, PresentedCursorPaint, ResolvedCursorPaint};
use super::frame_pass::{FrameParams, FramePassCtx};
use super::glyph_pass::GlyphPassOptions;
use super::{PassPipelines, WgpuRenderer};
use romacs_display_protocol::frame_glyphs::{CursorStyle, FrameGlyphBuffer};
use romacs_display_protocol::types::{Color, Rect};

/// Default glyph metrics carried by a frame, or None when the frame has no
/// resolved font metrics. Callers must NOT substitute invented defaults: a
/// default-metric change clears the whole glyph atlas, so letting a
/// metric-less frame (e.g. a synthetic overlay frame) overwrite a real
/// default with a guess evicts every cached glyph twice — once for the
/// guess, once when the next real frame restores the truth.
fn frame_default_glyph_metrics(frame_glyphs: &FrameGlyphBuffer) -> Option<(f32, f32)> {
    if !(frame_glyphs.font_pixel_size.is_finite() && frame_glyphs.font_pixel_size > 0.0) {
        return None;
    }
    let font_size = frame_glyphs.font_pixel_size;
    let line_height = if frame_glyphs.char_height.is_finite() && frame_glyphs.char_height > 0.0 {
        frame_glyphs.char_height
    } else {
        font_size * 1.2
    };

    Some((font_size, line_height.max(font_size)))
}

/// Keep opacity separate from color until coverage is composed in encoded RGB.
pub(super) fn coverage_foreground_color(fg: Color, opacity: f32) -> [f32; 4] {
    [fg.r, fg.g, fg.b, opacity.clamp(0.0, 1.0)]
}

pub(super) fn coverage_background_color(bg: Color) -> [f32; 4] {
    [bg.r, bg.g, bg.b, bg.a]
}

/// The colour a root frame's picture clears to: its background, at its
/// opacity, premultiplied.
fn root_clear_color(frame_glyphs: &FrameGlyphBuffer) -> wgpu::Color {
    let mut bg = frame_glyphs.background;
    bg.a *= frame_glyphs.background_alpha;
    wgpu::Color { r: (bg.r * bg.a) as f64, g: (bg.g * bg.a) as f64, b: (bg.b * bg.a) as f64, a: bg.a as f64 }
}

fn assert_frame_mapping(
    mapping: romacs_display_protocol::PresentMapping,
    frame_glyphs: &FrameGlyphBuffer,
) {
    debug_assert_eq!(mapping.presentation(), frame_glyphs.presentation_id);
    debug_assert_eq!(mapping.content_logical_size().width(), frame_glyphs.width);
    debug_assert_eq!(mapping.content_logical_size().height(), frame_glyphs.height);
}

impl WgpuRenderer {
    pub(super) fn active_cursor_inverse_video(
        &self,
        frame_glyphs: &FrameGlyphBuffer,
        cursor_visible: bool,
    ) -> Option<InverseVideoCell> {
        if !cursor_visible {
            return None;
        }
        let cursor = frame_glyphs.active_cursor()?;
        if !matches!(cursor.style, CursorStyle::FilledBox)
            || super::cursor_look::cursor_light(&self.cursor_look, cursor.style, true, self.cursor_focused).hollow_box
        {
            return None;
        }
        let paint =
            PresentedCursorPaint::resolve(ResolvedCursorPaint::new(cursor.color, cursor.cursor_fg));
        Some(InverseVideoCell { cursor: *cursor, paint })
    }

    /// Draw one window's cursor at RECT, where its frame puts it, in its
    /// look: the box under the text it covers, a bar, hbar or outline over
    /// it, and a lit cursor's glow.
    pub(super) fn emit_cursor_visual(
        &mut self,
        rect: (f32, f32, f32, f32),
        style: CursorStyle,
        color: &Color,
        cursor_fg: Color,
        cursor_visible: bool,
        active: bool,
        cursor_bg_vertices: &mut Vec<RectInstance>,
        cursor_glow_vertices: &mut Vec<crate::vertex::RoundedRectVertex>,
        cursor_vertices: &mut Vec<RectInstance>,
    ) {
        let paint = PresentedCursorPaint::resolve(ResolvedCursorPaint::new(*color, cursor_fg));
        // The look: an unfocused frame's box shows as its outline, a cursor
        // not lit as a ghost, a lit bar with light around it.
        let light = super::cursor_look::cursor_light(&self.cursor_look, style, active, self.cursor_focused);
        let style = if light.hollow_box { CursorStyle::Hollow } else { style };
        let effective_color = &Color { a: paint.body_background.a * light.body, ..paint.body_background };
        let (cx, cy, cw, ch) = rect;

        if light.glow > 0.0 && cursor_visible {
            let (x, y, w, h) = match style {
                CursorStyle::Bar(bar_w) => (cx, cy, bar_w.min(cw), ch),
                CursorStyle::Hbar(hbar_h) => (cx, cy + ch - hbar_h, cw, hbar_h),
                _ => (cx, cy, cw, ch),
            };
            let glow = Color { a: light.glow, ..paint.body_background };
            // Style 12 pads its quad by the reach plus one: the footprint
            // `cursor_light_outset' promises.
            self.add_rounded_rect_styled(cursor_glow_vertices, (x, y, w, h), w.min(h) / 2.0, &glow,
                                         12, super::cursor_look::glow_reach(&self.cursor_look));
        }

        if !(style.is_hollow() || cursor_visible) {
            return;
        }
        match style {
            CursorStyle::FilledBox => self.add_rect(cursor_bg_vertices, cx, cy, cw, ch, effective_color),
            CursorStyle::Bar(bar_w) => self.add_rect(cursor_vertices, cx, cy, bar_w.min(cw), ch, effective_color),
            CursorStyle::Hbar(hbar_h) => {
                self.add_rect(cursor_vertices, cx, cy + ch - hbar_h, cw, hbar_h, effective_color);
            }
            CursorStyle::Hollow => {
                self.add_rect(cursor_vertices, cx, cy, cw, 1.0, effective_color);
                self.add_rect(cursor_vertices, cx, cy + ch - 1.0, cw, 1.0, effective_color);
                self.add_rect(cursor_vertices, cx, cy, 1.0, ch, effective_color);
                self.add_rect(cursor_vertices, cx + cw - 1.0, cy, 1.0, ch, effective_color);
            }
        }
    }

    /// Fill PAINT's domain, moved by (OFFSET_X, OFFSET_Y), with COLOR under
    /// PAINT's clip.
    pub(super) fn add_paint_rect(
        &self,
        vertices: &mut Vec<RectInstance>,
        color: &Color,
        paint: super::clip::FacePaint,
        offset_x: f32,
        offset_y: f32,
    ) {
        let domain = paint.domain();
        let start = vertices.len();
        self.add_rect(
            vertices,
            domain.x + offset_x,
            domain.y + offset_y,
            domain.width,
            domain.height,
            color,
        );
        let clip = paint.clip().map(|clip| Rect {
            x: clip.x + offset_x,
            y: clip.y + offset_y,
            ..clip
        });
        super::clip::clip_new_rects(vertices, start, clip.as_ref());
    }

    /// Render the root frame's glyphs onto VIEW whole, placed by MAPPING.
    pub fn render_frame_glyphs(
        &mut self,
        view: &wgpu::TextureView,
        frame_glyphs: &FrameGlyphBuffer,
        glyph_atlas: &mut WgpuGlyphAtlas,
        mapping: romacs_display_protocol::PresentMapping,
        cursor_visible: bool,
    ) {
        self.render_frame_glyphs_impl(view, frame_glyphs, glyph_atlas, mapping, cursor_visible, None);
    }

    /// Render the root frame's glyphs onto VIEW whole, placed by MAPPING,
    /// from its rows: those ROWS kept from earlier frames, and the rest
    /// tessellated and kept there (`RowCache`).
    pub fn render_frame_rows(
        &mut self,
        view: &wgpu::TextureView,
        frame_glyphs: &FrameGlyphBuffer,
        glyph_atlas: &mut WgpuGlyphAtlas,
        rows: &mut super::RowCache,
        mapping: romacs_display_protocol::PresentMapping,
        cursor_visible: bool,
    ) {
        self.render_frame_glyphs_impl(view, frame_glyphs, glyph_atlas, mapping, cursor_visible, Some(rows));
    }

    /// Render the root frame's glyphs onto VIEW, cleared to the frame's
    /// background; from ROWS' rows when given.
    pub(super) fn render_frame_glyphs_impl(
        &mut self,
        view: &wgpu::TextureView,
        frame_glyphs: &FrameGlyphBuffer,
        glyph_atlas: &mut WgpuGlyphAtlas,
        mapping: romacs_display_protocol::PresentMapping,
        cursor_visible: bool,
        rows: Option<&mut super::RowCache>,
    ) {
        assert_frame_mapping(mapping, frame_glyphs);
        let surface = mapping.surface();
        let options = GlyphPassOptions { load: wgpu::LoadOp::Clear(root_clear_color(frame_glyphs)), scissor: None };
        if self.may_reset_arenas() {
            self.arenas.begin_frame();
        }
        let epoch = self.begin_root_glyphs(frame_glyphs, glyph_atlas);
        let draw = self.prepare_frame_uniforms(mapping);
        let params = FrameParams {
            frame_glyphs,
            faces: &frame_glyphs.faces,
            cursor_visible,
            cursor_inverse_video: self.active_cursor_inverse_video(frame_glyphs, cursor_visible),
            device_scale: surface.device_scale(),
            glyph_cull_bounds: None,
            offset: (0.0, 0.0),
        };
        let whole;
        let layers = if let Some(rows) = rows {
            let (layers, uploads) = self.row_layers(&params, glyph_atlas, rows, epoch);
            (layers, Some(uploads))
        } else {
            whole = self.collect_glyph_layers(&params, glyph_atlas);
            (&whole, None)
        };
        let root_gpu_timing = self.root_gpu_timer.begin(&self.device);
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Frame Glyphs Encoder") });
        let pass = super::glyph_pass::begin_glyph_pass(&mut encoder, view, &options, &draw, root_gpu_timing.as_ref().map(|timing| timing.writes()));
        let mut ctx = FramePassCtx { pass, params: &params, pipes: PassPipelines::new(&self.pipelines) };
        let mut stats = self.draw_glyph_layers(&mut ctx, layers, glyph_atlas);
        // The panes over everything the windows drew (VM2-PANE-CHROME).
        self.pane_quads += self.draw_panes(&mut ctx.pass, frame_glyphs, &draw);
        drop(ctx);
        stats.buffers_created = self.arenas.buffers_created_since_snapshot() as usize + self.draw_parameters.take_created();
        self.glyph_stats = stats.clone();
        stats.log_if_enabled();
        self.submit_root_glyphs(encoder, root_gpu_timing, frame_glyphs);
    }

    /// Ready the glyph atlas for the root frame: its default metrics and a
    /// new generation; the frame submission's pin epoch it is of.
    fn begin_root_glyphs(&mut self, frame_glyphs: &FrameGlyphBuffer, glyph_atlas: &mut WgpuGlyphAtlas) -> u64 {
        tracing::trace!(
            "render_frame_glyphs: frame={}x{}, {} glyphs, {} faces",
            frame_glyphs.width,
            frame_glyphs.height,
            frame_glyphs.len(),
            frame_glyphs.faces.len(),
        );
        if let Some((default_font_size, default_line_height)) = frame_default_glyph_metrics(frame_glyphs) {
            glyph_atlas.set_metrics(default_font_size, default_line_height);
        }
        // Advance glyph atlas generation for LRU tracking
        let epoch = self.submissions.pin_epoch();
        glyph_atlas.advance_generation(epoch);
        epoch
    }

    /// Submit the root glyph pass's ENCODER, resolving and reporting its
    /// GPU timing for the frame when the pass was timed.
    fn submit_root_glyphs(
        &mut self,
        mut encoder: wgpu::CommandEncoder,
        timing: Option<crate::root_gpu_timing::Pending>,
        frame_glyphs: &FrameGlyphBuffer,
    ) {
        let Some(timing) = timing else {
            self.submit_commands([encoder.finish()]);
            return;
        };
        timing.resolve(&mut encoder);
        // A timestamp readback maps only after its resolve really submitted.
        self.submissions.submit_now(&self.queue, [encoder.finish()]);
        self.root_gpu_timer.submitted(
            timing,
            &self.queue,
            frame_glyphs.frame_placement.frame().get(),
            frame_glyphs.presentation_id,
        );
    }

    pub(super) fn prepare_frame_uniforms(
        &mut self,
        mapping: romacs_display_protocol::PresentMapping,
    ) -> super::draw::DrawParameters {
        // The swapchain is the destination and the immutable glyph presentation
        // is the source. Their sizes deliberately advance on different clocks.
        // Projection therefore follows the resolved mapping's live-surface
        // extent; using source bounds here non-uniformly stretches stale text.
        let logical_size = mapping.surface_logical_size();
        self.parameters([logical_size.width(), logical_size.height()])
    }

    /// Draw the rect vertices into the render pass through PIPELINE, a rect one.
    pub(super) fn draw_rect_vertex_layer(
        &mut self,
        render_pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        rect_vertices: &[RectVertex],
    ) {
        let Some(upload) = self
            .arenas
            .rect
            .upload(&self.device, &self.queue, rect_vertices)
        else {
            return;
        };
        render_pass.set_pipeline(pipeline);
        render_pass.set_vertex_buffer(0, upload.buffer_slice());
        render_pass.draw(0..rect_vertices.len() as u32, 0..1);
    }

    /// Draw RECTS into the render pass as instanced quads through PIPELINE.
    pub(super) fn draw_quad_layer(&mut self, render_pass: &mut wgpu::RenderPass<'_>, pipeline: &wgpu::RenderPipeline, rects: &[RectInstance]) {
        if let Some(rects) = super::glyph_pass::upload(&self.device, &self.queue, &mut self.arenas.quad, rects) {
            rects.draw_quads(render_pass, pipeline);
        }
    }
}

#[cfg(test)]
#[path = "glyphs/tests/glyphs_test.rs"]
mod tests;

//! Cursor and window border phases of `render_frame_glyphs`
//! (z-order steps 2-3 collection and step 8 draws).

use romacs_display_protocol::frame_glyphs::FrameGlyph;

use super::super::vertex::RectInstance;
use super::WgpuRenderer;
use super::frame_pass::{ChromeLayerVertices, FrameParams, FramePassCtx};

impl WgpuRenderer {
    /// The cursor layers of PARAMS' frame, over BORDERS, its window borders.
    /// A filled box cursor's body draws before the text, so the character
    /// under it draws over it inverse; bar, hbar and hollow cursors draw
    /// after the text, with the borders.
    pub(super) fn chrome_layers(&mut self, params: &FrameParams<'_>, borders: Vec<RectInstance>) -> ChromeLayerVertices {
        let mut layers = ChromeLayerVertices { cursor_bg: Vec::new(), cursor_glow: Vec::new(), cursors: borders };
        // One entry per window (selected window's entry is `active`), each
        // drawn at the exact rect layout gave it.
        for cursor in &params.frame_glyphs.window_cursors {
            self.emit_window_cursor(cursor, params.cursor_visible, params.offset, &mut layers);
        }
        layers
    }

    /// Add GLYPH, when a window border, to OUT, cut to its clip's rows.
    pub(super) fn push_border(&self, out: &mut Vec<RectInstance>, glyph: &FrameGlyph, (dx, dy): (f32, f32)) {
        let FrameGlyph::Border { x, y, width, height, color, clip_rect, .. } = glyph else { return };
        let (mut top, mut height) = (*y, *height);
        if let Some(clip) = clip_rect {
            let bottom = (top + height).min(clip.y + clip.height);
            top = top.max(clip.y);
            height = bottom - top;
        }
        if height > 0.0 {
            self.add_rect(out, *x + dx, top + dy, *width, height, color);
        }
    }

    /// CURSOR's visuals, moved by OFFSET, into LAYERS.
    fn emit_window_cursor(
        &mut self,
        cursor: &romacs_display_protocol::frame_glyphs::WindowCursor,
        cursor_visible: bool,
        (dx, dy): (f32, f32),
        layers: &mut ChromeLayerVertices,
    ) {
        let (x, y, width, height) = cursor.rect();
        self.emit_cursor_visual(
            (x + dx, y + dy, width, height),
            cursor.style,
            &cursor.color,
            cursor.cursor_fg,
            cursor_visible,
            cursor.active,
            &mut layers.cursor_bg,
            &mut layers.cursor_glow,
            &mut layers.cursors,
        );
    }

    /// Draw the filled-box cursors' bodies after window and char
    /// backgrounds but before text, so the inverse-video character shows
    /// over them.
    pub(super) fn draw_pre_text_cursor_layers(&mut self, ctx: &mut FramePassCtx<'_, '_>, cursor_bg_vertices: &[RectInstance]) {
        self.draw_quad_layer(&mut ctx.pass, ctx.pipes.quad(), cursor_bg_vertices);
    }

    /// The light around lit cursors, drawn with the cursors, after text.
    pub(super) fn draw_cursor_glow(
        &mut self,
        render_pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        glow: &[crate::vertex::RoundedRectVertex],
    ) {
        let Some(upload) = self.arenas.rounded.upload(&self.device, &self.queue, glow) else { return };
        render_pass.set_pipeline(pipeline);
        render_pass.set_vertex_buffer(0, upload.buffer_slice());
        render_pass.draw(0..glow.len() as u32, 0..1);
    }

    /// Draw front cursors and window borders (after text).
    pub(super) fn draw_cursor_layer(&mut self, ctx: &mut FramePassCtx<'_, '_>, chrome: &ChromeLayerVertices) {
        self.draw_cursor_glow(&mut ctx.pass, ctx.pipes.rounded_rect(), &chrome.cursor_glow);
        self.draw_quad_layer(&mut ctx.pass, ctx.pipes.quad(), &chrome.cursors);
    }
}

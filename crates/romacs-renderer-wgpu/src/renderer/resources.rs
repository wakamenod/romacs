//! Grouped GPU resources owned by `WgpuRenderer`: render pipelines,
//! texture/media caches, and per-frame vertex arenas.

use super::super::image_cache::ImageCache;
use super::super::shader_surface_cache::ShaderSurfaceCache;
use super::deferred_resource::DeferredResource;
use super::dynamic_buffer::FrameVertexArena;
use crate::vertex::{CoverageGlyphInstance, GlyphVertex, RectInstance, RectVertex, RoundedRectVertex};
use std::sync::Arc;

/// All render pipelines. A child frame's rounded corners need none of their
/// own: every draw shader cuts its fragments to the clip in its uniforms.
pub(crate) struct Pipelines {
    pub(crate) rect: DeferredResource<wgpu::RenderPipeline>,
    /// Solid rectangles as instanced quads: the glyph pass's.
    pub(crate) quad: DeferredResource<wgpu::RenderPipeline>,
    pub(crate) background_quad: DeferredResource<wgpu::RenderPipeline>,
    pub(crate) background_rounded_rect: DeferredResource<wgpu::RenderPipeline>,
    pub(crate) transparent_glyph: DeferredResource<wgpu::RenderPipeline>,
    pub(crate) rounded_rect: DeferredResource<wgpu::RenderPipeline>,
    pub(crate) rounded_fill: DeferredResource<wgpu::RenderPipeline>,
    pub(crate) glyph: DeferredResource<wgpu::RenderPipeline>,
    pub(crate) grayscale_glyph: DeferredResource<wgpu::RenderPipeline>,
    pub(crate) subpixel_glyph: DeferredResource<wgpu::RenderPipeline>,
    pub(crate) image: DeferredResource<wgpu::RenderPipeline>,
    pub(super) native_copy: DeferredResource<wgpu::RenderPipeline>,
    pub(crate) composition: DeferredResource<wgpu::RenderPipeline>,
    pub(crate) opaque_image: DeferredResource<wgpu::RenderPipeline>,
}

/// The pipelines one glyph pass draws with, held apart from the renderer
/// so the pass can draw while the renderer uploads. Each is built on its
/// first use.
#[derive(Clone)]
pub(crate) struct PassPipelines {
    all: Arc<Pipelines>,
}

impl PassPipelines {
    pub(crate) fn new(all: &Arc<Pipelines>) -> Self {
        Self { all: Arc::clone(all) }
    }

    pub(crate) fn rect(&self) -> &wgpu::RenderPipeline { &self.all.rect }
    pub(crate) fn quad(&self) -> &wgpu::RenderPipeline { &self.all.quad }
    pub(crate) fn background_quad(&self) -> &wgpu::RenderPipeline { &self.all.background_quad }
    pub(crate) fn rounded_rect(&self) -> &wgpu::RenderPipeline { &self.all.rounded_rect }
    pub(crate) fn background_rounded_rect(&self) -> &wgpu::RenderPipeline { &self.all.background_rounded_rect }
    pub(crate) fn rounded_fill(&self) -> &wgpu::RenderPipeline { &self.all.rounded_fill }
    pub(crate) fn grayscale_glyph(&self) -> &wgpu::RenderPipeline { &self.all.grayscale_glyph }
    pub(crate) fn transparent_glyph(&self) -> &wgpu::RenderPipeline { &self.all.transparent_glyph }
    pub(crate) fn subpixel_glyph(&self) -> &wgpu::RenderPipeline { &self.all.subpixel_glyph }
    pub(crate) fn image(&self) -> &wgpu::RenderPipeline { &self.all.image }
    pub(crate) fn composition(&self) -> &wgpu::RenderPipeline { &self.all.composition }
}

/// Texture/media caches.
pub(crate) struct RenderCaches {
    pub(crate) image: ImageCache,
    pub(crate) surface: ShaderSurfaceCache,
    pub(super) mark_masks: std::collections::VecDeque<super::svg_mask::MarkMask>,
}

/// Per-frame reusable vertex upload arenas.
///
/// Inside an open frame submission (`frame_submission`) the arenas reset once,
/// when the frame opens, and every pass bump-allocates after the previous one:
/// the frame's uploads all land before its single submission, so a mid-frame
/// reset would overwrite vertices an earlier pass still reads. Outside a frame
/// each pass submits before returning and the queue is in order, so a pass
/// may reset them at its start.
pub(crate) struct VertexArenas {
    pub(crate) glyph: FrameVertexArena<GlyphVertex>,
    pub(crate) coverage: FrameVertexArena<CoverageGlyphInstance>,
    /// Textured quads drawn through the image pipelines (inline/floating
    /// images, videos, WebViews, blits, transition quads).
    pub(crate) image: FrameVertexArena<GlyphVertex>,
    /// Solid-color vertex quads (overlays, rules, panes, effects).
    pub(crate) rect: FrameVertexArena<RectVertex>,
    /// Solid-color instanced quads (backgrounds, cursors, decorations).
    pub(crate) quad: FrameVertexArena<RectInstance>,
    /// SDF rounded-rect quads (box fills/borders, scroll thumbs, masks).
    pub(crate) rounded: FrameVertexArena<RoundedRectVertex>,
    /// `buffers_created` total at the previous per-frame snapshot.
    created_snapshot: u64,
}

impl VertexArenas {
    pub(crate) fn new() -> Self {
        Self {
            glyph: FrameVertexArena::new("Glyph Vertex Arena"),
            coverage: FrameVertexArena::new("Coverage Glyph Vertex Arena"),
            image: FrameVertexArena::new("Image Vertex Arena"),
            rect: FrameVertexArena::new("Rect Vertex Arena"),
            quad: FrameVertexArena::new("Rect Instance Arena"),
            rounded: FrameVertexArena::new("Rounded Rect Vertex Arena"),
            created_snapshot: 0,
        }
    }

    pub(crate) fn begin_frame(&mut self) {
        self.glyph.begin_frame();
        self.coverage.begin_frame();
        self.image.begin_frame();
        self.rect.begin_frame();
        self.quad.begin_frame();
        self.rounded.begin_frame();
    }

    fn buffers_created_total(&self) -> u64 {
        self.glyph.buffers_created()
            + self.coverage.buffers_created()
            + self.image.buffers_created()
            + self.rect.buffers_created()
            + self.quad.buffers_created()
            + self.rounded.buffers_created()
    }

    /// GPU buffer allocations since the previous snapshot (i.e. this frame).
    /// Zero in steady state once the arenas reach their high-water capacity.
    pub(crate) fn buffers_created_since_snapshot(&mut self) -> u64 {
        let total = self.buffers_created_total();
        let delta = total - self.created_snapshot;
        self.created_snapshot = total;
        delta
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod deferred_tests {
    #[test]
    fn unused_pipelines_wait_until_first_use_and_all_compile_when_requested() {
        let renderer = crate::gpu_policy::test_gpu::renderer(80, 40).expect("hardware/offscreen renderer");
        let pipelines = [
            ("rect", &renderer.pipelines.rect),
            ("quad", &renderer.pipelines.quad),
            ("background_quad", &renderer.pipelines.background_quad),
            (
                "background_rounded_rect",
                &renderer.pipelines.background_rounded_rect,
            ),
            ("transparent_glyph", &renderer.pipelines.transparent_glyph),
            ("rounded_rect", &renderer.pipelines.rounded_rect),
            ("rounded_fill", &renderer.pipelines.rounded_fill),
            ("glyph", &renderer.pipelines.glyph),
            ("grayscale_glyph", &renderer.pipelines.grayscale_glyph),
            ("subpixel_glyph", &renderer.pipelines.subpixel_glyph),
            ("image", &renderer.pipelines.image),
            ("native_copy", &renderer.pipelines.native_copy),
            ("composition", &renderer.pipelines.composition),
            ("opaque_image", &renderer.pipelines.opaque_image),
        ];
        for (name, pipeline) in &pipelines {
            assert!(!pipeline.is_ready(), "{name} compiled before first use");
        }
        let errors = renderer
            .device
            .push_error_scope(wgpu::ErrorFilter::Validation);
        for (name, pipeline) in pipelines {
            let _ = std::ops::Deref::deref(pipeline);
            assert!(pipeline.is_ready(), "{name} did not finish compilation");
        }
        assert!(pollster::block_on(errors.pop()).is_none());
    }
}

//! wgpu GPU-accelerated scene renderer.

use std::sync::Arc;
mod deferred_resource;
use romacs_display_protocol::frame_glyphs::FringeBitmapData;
use romacs_display_protocol::types::Color;

use super::image_cache::ImageCache;
use super::vertex::{RectInstance, RoundedRectVertex, SolidRect};

/// The media budget unless `ROMACS_MEDIA_BUDGET_MB` sets one: 256 MiB.
const DEFAULT_MEDIA_LIMIT: usize = 256 * 1024 * 1024;

mod box_tessellation;
mod child_frames;
pub use child_frames::{ChildPreparationError, PreparedChildFrame};
mod glyph_pass;
mod text_geometry;
mod cursor_look;
pub use cursor_look::cursor_light_outset;
mod cursor_presentation;
mod draw;
mod documents;
mod dynamic_buffer;
pub mod external_surfaces;
mod frame_submission;
mod paint;
mod panes;
mod target;
pub use target::{NativeContentPlacement, RenderTarget};
mod frame_pass;
mod glyphs;
mod gpu_budget;
pub(crate) use gpu_budget::GpuBudget;
pub use gpu_budget::{BudgetExceeded, GpuBudgetOwner, UnpooledTexture};
mod layer_backgrounds;
mod layer_chrome;
mod busy_logo;
pub use busy_logo::BusyPlateCache;
mod layer_media;
mod layer_text;
mod media;
mod models;
mod clip;
mod overhang;
mod pipelines;
mod resources;
mod rows;
pub use rows::RowCache;
mod scene_placements;
mod scissor;
mod snapshot_pool;
pub(crate) use snapshot_pool::{SnapshotPool, SnapshotResources};
pub use snapshot_pool::{SnapshotLease, SnapshotSize, texture_bytes};
mod motion;
mod rule;
mod stats;
mod svg_mask;
mod tree_connector;
mod ui_overlays;
pub(crate) use resources::*;
pub use stats::*;

/// GPU-accelerated renderer using wgpu.
pub struct WgpuRenderer {
    pub(crate) device: Arc<wgpu::Device>,
    pub(crate) queue: Arc<wgpu::Queue>,
    pub(super) surface_format: wgpu::TextureFormat,
    /// Render pipelines
    pub(super) pipelines: Arc<Pipelines>,
    draw_parameters: draw::DrawParameterCache,
    submissions: frame_submission::FrameSubmissions,
    /// Texture/media caches
    pub(super) caches: RenderCaches,
    /// Uploaded native models and their GPU budget (model/store.rs).
    pub(super) models: models::ModelCache,
    /// Document surfaces and their page pictures (document/mod.rs).
    pub(super) documents: documents::DocumentCache,
    /// Scene placements drawn into surfaces (scene_placements.rs).
    pub(super) scene_placements: scene_placements::ScenePlacements,
    /// Bounded asynchronous timestamp queries for frame-content passes.
    pub(super) root_gpu_timer: crate::root_gpu_timing::RootGpuTimer,
    /// Pane chrome quads the root passes drew since the last take.
    pub(super) pane_quads: usize,
    /// Per-frame reusable vertex upload arenas
    pub(super) arenas: VertexArenas,
    pub(super) width: u32,
    pub(super) height: u32,
    /// Display scale factor (physical pixels / logical pixels)
    pub(super) scale_factor: f32,
    /// The bytes images and charged shader surfaces may hold before an
    /// over-budget surface charge evicts (`register_surface_bytes`).
    pub(super) media_limit: usize,
    /// The single owner of every pooled full-frame texture, and the one
    /// ceiling every full-frame texture the render thread owns is measured
    /// against (snapshot_pool.rs, gpu_budget.rs).
    pub(super) snapshots: SnapshotPool,

    /// How cursors are drawn (`romacs-cursor-look-*').
    pub cursor_look: romacs_display_protocol::CursorLookConfig,
    /// Whether the frame has the focus, which lights its cursor; the
    /// compositor sets it before each frame.
    pub cursor_focused: bool,
    pub glyph_stats: GlyphRenderStats,
    /// Absolute time this frame's animation samples target (the frame tick's
    /// target presentation time). Set by the runtime before each render so
    /// time-driven effects sample one consistent instant instead of reading
    /// the wall clock mid-draw.
    /// The one time sample every effect in this frame dates itself to.
    ///
    /// Set once per frame from the scheduler's tick, so two effects drawn in
    /// the same frame cannot disagree about what time it is.
    pub(super) frame_sample: romacs_display_protocol::frame_time::FrameSample,
}

impl WgpuRenderer {
    /// An offscreen renderer WIDTH by HEIGHT on DEVICE and QUEUE: no surface,
    /// scale 1. Tests take theirs from `gpu_policy::test_gpu::renderer`.
    pub fn offscreen(device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>, width: u32, height: u32) -> Self {
        Self::create_renderer_internal(
            device,
            queue,
            None,
            width,
            height,
            1.0,
        )
    }

    /// Create a new WgpuRenderer using an existing device and queue.
    ///
    /// This is useful when you need to share the wgpu device with other components,
    /// such as when surfaces are created with a specific device.
    ///
    /// The `surface_format` parameter specifies the texture format for render pipelines.
    /// This must match the format of the surface being rendered to.
    pub fn with_device(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        width: u32,
        height: u32,
        surface_format: wgpu::TextureFormat,
        scale_factor: f32,
    ) -> Self {
        Self::create_renderer_internal(
            device,
            queue,
            Some(surface_format),
            width,
            height,
            scale_factor,
        )
    }

    /// Internal helper that creates the renderer with the given device/queue.
    ///
    /// This handles pipeline and buffer creation, and is used by both `offscreen`
    /// and `with_device`.
    ///
    /// The `surface_format` parameter specifies the texture format for render pipelines.
    /// If None, defaults to Bgra8UnormSrgb.
    fn create_renderer_internal(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        surface_format: Option<wgpu::TextureFormat>,
        width: u32,
        height: u32,
        scale_factor: f32,
    ) -> Self {
        // Create bind group layout
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Uniform Bind Group Layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let target_format = surface_format.unwrap_or(wgpu::TextureFormat::Bgra8UnormSrgb);
        let image_cache = ImageCache::new(&device);
        let shader_surface_cache = crate::shader_surface_cache::ShaderSurfaceCache::new(&device);
        let kit = pipelines::PipelineKit::new(&device, target_format, &bind_group_layout, image_cache.bind_group_layout());

        // Adapter read: the render epoch, minted once at construction.
        let render_start_time = romacs_display_protocol::frame_time::observe_platform_now();
        let root_gpu_timer = crate::root_gpu_timing::RootGpuTimer::new(&device);
        Self {
            device,
            queue,
            surface_format: target_format,
            pipelines: Arc::new(kit.pipelines()),
            draw_parameters: draw::DrawParameterCache::new(bind_group_layout),
            submissions: Default::default(),
            caches: RenderCaches { image: image_cache, surface: shader_surface_cache, mark_masks: Default::default() },
            root_gpu_timer,
            pane_quads: 0,
            arenas: VertexArenas::new(),
            models: models::ModelCache::new(),
            documents: documents::DocumentCache::default(),
            scene_placements: Default::default(),
            media_limit: DEFAULT_MEDIA_LIMIT,
            snapshots: SnapshotPool::new(GpuBudget::new()),
            width,
            height,
            scale_factor,
            cursor_look: romacs_display_protocol::CursorLookConfig::default(),
            cursor_focused: true,
            glyph_stats: GlyphRenderStats::new(),
            frame_sample: romacs_display_protocol::frame_time::FrameSample::new(
                render_start_time,
                std::time::Duration::from_millis(16),
            ),
        }
    }

    /// Resize the render target.
    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.width = width;
        self.height = height;
    }

    /// Update the display scale factor (for multi-monitor DPI changes)
    pub fn set_scale_factor(&mut self, scale_factor: f32) {
        // Threshold above float noise but well below any real DPI step
        // (1.0 → 1.25 → 2.0 …); avoids needless texture recreation.
        let changed = (scale_factor - self.scale_factor).abs() > 0.001;
        self.scale_factor = scale_factor;
        if !changed {
            return;
        }
        // A monitor/DPI change: existing shader surfaces froze their physical
        // size at create, so resample them to the new scale to stay crisp,
        // then re-charge each surface whose byte cost changed
        // (image cache owns the composite layout/sampler these surfaces use).
        let rescaled = self.caches.surface.rescale(
            &self.device,
            self.caches.image.bind_group_layout(),
            self.caches.image.sampler(),
            self.surface_format,
            scale_factor,
        );
        for (id, width_px, height_px) in rescaled {
            let recreatable = self.caches.surface.charges.is_recreatable(id);
            self.register_surface_bytes(id, width_px, height_px, recreatable);
        }
    }

    /// Set the absolute time this frame's animation samples target
    /// (the frame tick's target presentation time).
    /// The time sample this frame's effects must date themselves to.
    #[must_use]
    pub fn frame_sample(&self) -> romacs_display_protocol::frame_time::FrameSample {
        self.frame_sample
    }

    pub fn set_frame_sample(&mut self, sample: romacs_display_protocol::frame_time::FrameSample) {
        self.frame_sample = sample;
    }

    /// Add a rectangle to VERTICES: six list vertices or one instance.
    fn add_rect<R: SolidRect>(&self, vertices: &mut Vec<R>, x: f32, y: f32, width: f32, height: f32, color: &Color) {
        R::push_solid(vertices, [x, y, x + width, y + height], [color.r, color.g, color.b, color.a]);
    }

    /// Render a monochrome fringe bitmap into a window's fringe column.
    ///
    /// Bits become quads (no texture/atlas): each set
    /// bit becomes a `scale`-sized foreground quad, with horizontal runs merged.
    /// `scale` is one logical pixel (`1.0`); the logical→physical projection in
    /// the rect pipeline then scales it by the device pixel ratio, so arrows are
    /// full-size on hidpi without any per-bit `* scale_factor`.
    ///
    /// Bits are MSB-aligned `u16` (column `b` of row `r` is set when
    /// `(bits[r] >> (15 - b)) & 1 == 1`). `column_x`/`row_y` are the fringe
    /// column's top-left in logical (offset-applied) frame coordinates; the
    /// bitmap is centered horizontally and aligned vertically per `align`
    /// (0 = center, 1 = top, 2 = bottom).
    #[allow(clippy::too_many_arguments)]
    fn render_fringe_bitmap(
        &self,
        vertices: &mut Vec<RectInstance>,
        column_x: f32,
        row_y: f32,
        column_width: f32,
        row_height: f32,
        fg: &Color,
        bitmap: &FringeBitmapData,
    ) {
        if bitmap.width == 0 || bitmap.height == 0 || bitmap.bits.is_empty() {
            return;
        }
        let scale = 1.0_f32;
        let bmp_w = bitmap.width as f32 * scale;
        let period = bitmap.period as usize;
        // A periodic bitmap (e.g. `empty-line`, period 3) tiles its `period`-row
        // motif down the FULL row height — GNU `draw_fringe_bitmap_1` keys the
        // start row off the row's frame y (`p.dh = p.y % period`) so the dashed
        // pattern stays on a single global grid across every empty row, then
        // draws `height - dh` rows clipped to the row.  A non-periodic bitmap is
        // a fixed-height glyph aligned within the row.
        let bmp_h = if period > 0 {
            row_height
        } else {
            bitmap.height as f32 * scale
        };

        // Horizontal: center the bitmap in the fringe column (GNU left-justifies
        // standard bitmaps, but centering reads well for magit's narrow arrows
        // and never clips when width <= column_width).
        let x_off = ((column_width - bmp_w) * 0.5).max(0.0);
        // Vertical alignment within the row. Periodic bitmaps always tile from
        // the row top (GNU stores them ALIGN_BITMAP_TOP); the phase below keeps
        // them aligned to the global grid.
        let y_off = if period > 0 {
            0.0
        } else {
            match bitmap.align {
                1 => 0.0,                                   // TOP
                2 => (row_height - bmp_h).max(0.0),         // BOTTOM
                _ => ((row_height - bmp_h) * 0.5).max(0.0), // CENTER
            }
        };
        let origin_x = column_x + x_off;
        let origin_y = row_y + y_off;

        // GNU's per-row phase: `dh = y % period`. We key off the row's logical
        // frame y so consecutive empty rows continue the same dotted grid.
        let phase = if period > 0 {
            (row_y.max(0.0).round() as i64).rem_euclid(period as i64) as usize
        } else {
            0
        };

        let width_bits = bitmap.width.min(16) as u32;
        let bitmap_rows = bitmap.bits.len();
        // Number of device rows to draw: clipped to the row height, and never
        // past the stored bitmap (a non-periodic bitmap draws its own height).
        let device_rows = if period > 0 {
            bmp_h.max(0.0).round() as usize
        } else {
            bitmap_rows
        };
        for dr in 0..device_rows {
            let py = origin_y + dr as f32 * scale;
            if py >= row_y + row_height {
                break;
            }
            // Which stored bitmap row to sample. Periodic bitmaps wrap modulo
            // `period`, phase-shifted so the grid is continuous across rows; a
            // non-periodic bitmap maps device row -> bitmap row 1:1.
            let bitmap_row = if period > 0 {
                (phase + dr) % period
            } else {
                dr
            };
            let Some(&row_bits) = bitmap.bits.get(bitmap_row) else {
                continue;
            };
            let mut b = 0u32;
            while b < width_bits {
                let set = (row_bits >> (15 - b)) & 1 != 0;
                if !set {
                    b += 1;
                    continue;
                }
                let run_start = b;
                b += 1;
                while b < width_bits && (row_bits >> (15 - b)) & 1 != 0 {
                    b += 1;
                }
                let run_len = (b - run_start) as f32;
                self.add_rect(
                    vertices,
                    origin_x + run_start as f32 * scale,
                    py,
                    run_len * scale,
                    scale,
                    fg,
                );
            }
        }
    }

    /// Emit a solid rounded rectangle as one oversized quad.
    fn add_rounded_rect(
        &self,
        vertices: &mut Vec<RoundedRectVertex>,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        border_width: f32,
        corner_radius: f32,
        color: &Color,
    ) {
        self.push_rounded_rect(vertices, (x, y, width, height), border_width, corner_radius, color, (0, 1.0));
    }

    /// Emit a rounded box drawn in style STYLE_ID at SPEED (the shader's
    /// shadow sigma or glow reach; `rounded_rect.wgsl`).
    pub(super) fn add_rounded_rect_styled(
        &self,
        vertices: &mut Vec<RoundedRectVertex>,
        rect: (f32, f32, f32, f32),
        corner_radius: f32,
        color: &Color,
        style_id: u32,
        speed: f32,
    ) {
        self.push_rounded_rect(vertices, rect, 0.0, corner_radius, color, (style_id, speed));
    }

    /// The quad of one rounded box, padded for the falloff its style draws
    /// past the box.
    fn push_rounded_rect(
        &self,
        vertices: &mut Vec<RoundedRectVertex>,
        (x, y, width, height): (f32, f32, f32, f32),
        border_width: f32,
        corner_radius: f32,
        color: &Color,
        (style_id, speed): (u32, f32),
    ) {
        let padding = match style_id {
            11 => speed * 3.0 + 1.0, // shadow: three sigma
            12 => speed + 1.0,       // glow: its reach
            _ => 1.0,
        };
        let (x0, y0) = (x - padding, y - padding);
        let (x1, y1) = (x + width + padding, y + height + padding);
        let v = |px: f32, py: f32| RoundedRectVertex {
            position: [px, py],
            color: [color.r, color.g, color.b, color.a],
            rect_min: [x, y],
            rect_max: [x + width, y + height],
            params: [border_width, corner_radius],
            style_params: [style_id as f32, speed, 0.0, 0.0],
            color2: [0.0; 4],
        };

        // Two triangles forming the quad
        vertices.push(v(x0, y0));
        vertices.push(v(x1, y0));
        vertices.push(v(x0, y1));
        vertices.push(v(x1, y0));
        vertices.push(v(x1, y1));
        vertices.push(v(x0, y1));
    }

    /// Get the wgpu device.
    pub fn device(&self) -> &Arc<wgpu::Device> {
        &self.device
    }

    /// Get the wgpu queue.
    pub fn queue(&self) -> &Arc<wgpu::Queue> {
        &self.queue
    }

    /// Get the current width.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Get the current height.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Get the current display scale factor.
    /// The pane chrome quads drawn since the last call (VM2-PANE-CHROME).
    pub fn take_pane_quads(&mut self) -> usize {
        std::mem::take(&mut self.pane_quads)
    }

    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    /// Get the surface format
    pub fn surface_format(&self) -> wgpu::TextureFormat {
        self.surface_format
    }

    fn parameters(&self, size: [f32; 2]) -> draw::DrawParameters {
        self.parameters_with_alpha(size, 1.0)
    }

    /// Draw parameters carrying a global content-alpha multiplier.
    ///
    /// A translucent child frame scales every color it draws -- background,
    /// border, shadow and glyphs alike -- by one value, and carrying that in
    /// the shared uniform snapshot is what keeps the multiply out of every
    /// vertex builder.
    fn parameters_with_alpha(&self, size: [f32; 2], alpha: f32) -> draw::DrawParameters {
        self.draw_parameters.get(&self.device, crate::vertex::Uniforms::new(size, alpha))
    }

    /// Lease a full-frame texture from the snapshot pool.
    ///
    /// This is the only way to allocate one. A raw `create_texture` helper
    /// beside it would be a hole in the accounting, which is what
    /// `create_offscreen_texture` used to be.
    pub fn acquire_snapshot(
        &mut self,
        size: SnapshotSize,
    ) -> Result<SnapshotLease, BudgetExceeded> {
        let device = &self.device;
        let layout = self.caches.image.bind_group_layout();
        let sampler = self.caches.image.sampler();
        let format = self.surface_format;
        self.snapshots.acquire(size, format, || {
            SnapshotResources::create(device, layout, sampler, size, format)
        })
    }

    /// What every full-frame GPU texture the render thread owns costs, and
    /// the ceiling it is measured against.
    pub fn gpu_budget(&self) -> &GpuBudget {
        self.snapshots.budget()
    }

    /// Report what every resident glyph-atlas page of one frame window costs.
    ///
    /// The atlas reports bytes because it is a page count, not one
    /// allocation — see [`UnpooledTexture::GlyphAtlas`].
    pub fn record_glyph_atlas_bytes(&mut self, owner: GpuBudgetOwner, bytes: u64) {
        self.snapshots
            .budget_mut()
            .record_glyph_atlas_bytes(owner, bytes);
    }

    /// Retire every census entry for a frame window that no longer exists.
    pub fn forget_gpu_budget_frame_window(&mut self, frame_window: u64) {
        self.snapshots
            .budget_mut()
            .forget_frame_window(frame_window);
    }

    /// Create a bind group for a texture view (usable with image_pipeline)
    pub fn create_texture_bind_group(&self, view: &wgpu::TextureView) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Offscreen Bind Group"),
            layout: self.caches.image.bind_group_layout(),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(self.caches.image.sampler()),
                },
            ],
        })
    }

    // ── Scroll Effect Implementations ─────────────────────────────────────
}

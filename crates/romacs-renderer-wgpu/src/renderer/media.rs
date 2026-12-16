//! Media methods for WgpuRenderer.

use super::WgpuRenderer;
use romacs_display_protocol::{ImageId, ImageLoadToken};

impl WgpuRenderer {
    pub fn upload_semantic_image(
        &mut self,
        load: ImageLoadToken,
        decoded: &crate::image_cache::SemanticImageDecoded,
    ) {
        self.caches
            .image
            .upload_semantic_image(&self.device, &self.queue, load, decoded)
    }

    /// Check if image is ready for rendering
    pub fn is_image_ready(&self, image: ImageId) -> bool {
        self.caches.image.is_ready(image)
    }

    /// Begin presentation-safe retirement of an image texture.
    pub fn retire_image(&mut self, image: ImageId) {
        self.caches.image.retire(image)
    }

    /// Replace the complete set of image identities retained by render
    /// presentations, releasing any retirement whose last reference vanished.
    pub fn synchronize_retained_images(
        &mut self,
        retained: romacs_display_protocol::RetainedImageSet,
    ) {
        self.caches.image.synchronize_retained_images(retained);
    }

    /// Evict least-recently-used image textures no presentation retains
    /// while the image cache is over its memory limit, returning them.
    pub fn evict_images(&mut self) -> Vec<ImageId> {
        self.caches.image.evict_over_budget()
    }

    // =========== Shader surfaces (docs/display-engine/SHADER_SURFACES.md) ===========

    /// Create a shader surface from user WGSL. The composite bind group uses
    /// the image cache's layout/sampler so the inline-media phase can draw it
    /// with the shared image pipeline. Texture is allocated at physical
    /// resolution (logical size x current scale factor).
    #[allow(clippy::too_many_arguments)]
    pub fn create_shader_surface(
        &mut self,
        id: u32,
        language: crate::shader_surface::SurfaceShaderLanguage,
        user_source: &str,
        uniforms: &[crate::shader_surface::SurfaceUniformInit],
        width: u32,
        height: u32,
        animate: bool,
        fps: Option<u32>,
        channel0: Option<u32>,
        recreatable: bool,
    ) -> Result<(), String> {
        let layout = self.caches.image.bind_group_layout();
        let sampler = self.caches.image.sampler();
        let (width_px, height_px) = self.caches.surface.create_shader(
            &self.device,
            layout,
            sampler,
            self.surface_format,
            id,
            language,
            user_source,
            uniforms,
            width,
            height,
            self.scale_factor,
            animate,
            fps,
            channel0,
        )?;
        self.register_surface_bytes(id, width_px, height_px, recreatable);
        Ok(())
    }

    /// Register a created surface's physical bytes and run the eviction
    /// driver: over budget, free least-recently-used *recreatable* surfaces
    /// (declarative specs re-resolve on the next redisplay walk). One victim
    /// per iteration so the shrinking shortfall requeries the candidate
    /// prefix; never the surface just created.
    pub(super) fn register_surface_bytes(
        &mut self,
        id: u32,
        width_px: u32,
        height_px: u32,
        recreatable: bool,
    ) {
        let bytes = width_px as usize * height_px as usize * 4;
        self.caches.surface.charges.charge(id, bytes, recreatable);
        let images = self.caches.image.texture_bytes();
        while let Some(victim) = self.caches.surface.charges.victim(images, self.media_limit, id) {
            self.caches.surface.free(victim);
            tracing::info!("evicting shader surface {victim} (over media budget)");
        }
        let used = images + self.caches.surface.charges.total();
        if used > self.media_limit {
            tracing::debug!(
                "media budget over limit ({used} / {} bytes) with no \
                 recreatable shader surface to evict",
                self.media_limit
            );
        }
    }

    /// Set the media budget limit (bytes).
    pub fn set_media_budget_limit(&mut self, max_bytes: usize) {
        self.media_limit = max_bytes;
    }

    /// Update one named uniform on a shader surface.
    pub fn set_surface_uniform(&mut self, id: u32, name: &str, value: [f32; 4]) {
        self.caches.surface.set_uniform(id, name, value);
    }

    /// Resize shader surface `id` to a logical size, keeping its compiled
    /// pipeline. Whether it had one to resize.
    pub fn resize_shader_surface(&mut self, id: u32, width: u32, height: u32) -> bool {
        let layout = self.caches.image.bind_group_layout();
        let sampler = self.caches.image.sampler();
        let resized = self.caches.surface.resize(
            &self.device,
            layout,
            sampler,
            self.surface_format,
            id,
            width,
            height,
        );
        if let Some((width_px, height_px)) = resized {
            let recreatable = self.caches.surface.charges.is_recreatable(id);
            self.register_surface_bytes(id, width_px, height_px, recreatable);
        }
        resized.is_some()
    }

    /// Whether surface `id` exists (it may have been freed by an eviction
    /// or lost with the device).
    #[must_use]
    pub fn has_surface(&self, id: u32) -> bool {
        self.caches.surface.get(id).is_some()
    }

    /// Whether any shader surface exists, so a pointer path can skip searching
    /// a frame's glyphs for one when the answer could only be "none".
    #[must_use]
    pub fn has_shader_surfaces(&self) -> bool {
        !self.caches.surface.is_empty()
    }

    /// Surface ID's default fit and texture size in device pixels, which
    /// placement reads (`romacs_display_protocol::surface_fit`): the hit test
    /// asks the very values the draw used. None for a surface not held.
    #[must_use]
    pub fn surface_geometry(&self, id: u32) -> Option<(romacs_display_protocol::SurfaceFit, (u32, u32))> {
        self.caches.surface.get(id).map(crate::shader_surface_cache::CachedShaderSurface::geometry)
    }

    /// Route the pointer's hover position over a surface glyph into its
    /// `iMouse.xy`. `u`/`v` are that position normalized inside the composited
    /// quad (top-left origin); click state (`zw`) is untouched.
    ///
    /// Which surface is under the pointer, and where inside it, is resolved by
    /// the compositor from the projection that placed the panes — the renderer
    /// receives the answer rather than recomputing it from a pointer position
    /// whose coordinate space it cannot check.
    pub fn surface_mouse_hover(&mut self, id: u32, u: f32, v: f32) {
        self.caches.surface.set_mouse_uv(id, u, v);
    }

    /// Route a button press over a surface glyph into its `iMouse.zw`
    /// (Shadertoy click state). `u`/`v` are the press position normalized
    /// inside the composited quad (top-left origin), mapped like hover's
    /// `surface_mouse_hover`; zw stay positive until `surface_mouse_release`.
    pub fn surface_mouse_press(&mut self, id: u32, u: f32, v: f32) {
        self.caches.surface.set_mouse_press_uv(id, u, v);
    }

    /// End the click on whichever surface is pressed (negates its
    /// `iMouse.zw`). Safe to call on every button release.
    pub fn surface_mouse_release(&mut self) {
        self.caches.surface.set_mouse_release();
    }

    /// Surface ID's `iMouse`, as its shader reads it.
    #[must_use]
    pub fn surface_mouse(&self, id: u32) -> Option<[f32; 4]> {
        self.caches.surface.mouse(id)
    }

    /// The surfaces composited since the last call, or `None` when no
    /// glyph composite ran (a retained frame), so the caller can tell "the
    /// frame lacks it" from "the frame was not recomposited".
    pub fn take_drawn_surfaces(&mut self) -> Option<std::collections::HashSet<u32>> {
        self.caches.surface.take_drawn()
    }

    /// A frame starts: collect the surfaces its glyph passes reach, for
    /// [`Self::take_referenced_surfaces`].
    pub fn collect_referenced_surfaces(&mut self) {
        self.caches.surface.collect_referenced();
    }

    /// The surfaces whose glyphs a composite reached since
    /// [`Self::collect_referenced_surfaces`], drawn or not (a superset of
    /// the drawn ones): what a retained raster depends on, including models
    /// not yet drawable. Ends the collection.
    pub fn take_referenced_surfaces(&mut self) -> std::collections::HashSet<u32> {
        self.caches.surface.take_referenced()
    }

    /// Surface `id`'s content revision, stamped whenever its texture is
    /// installed or written outside the glyph pass; `None` when it has
    /// none (never written, or freed).
    #[must_use]
    pub fn surface_revision(&self, id: u32) -> Option<u64> {
        self.caches.surface.revision(id)
    }

    /// The surfaces installed, written or freed since the last call: the
    /// windows showing them need a frame.
    pub fn take_written_surfaces(&mut self) -> std::collections::HashSet<u32> {
        self.caches.surface.take_written()
    }

    /// Free a shader surface's GPU objects.
    pub fn free_surface(&mut self, id: u32) {
        self.caches.surface.free(id);
    }

    /// Render pending shader-surface passes (call each frame before the main
    /// pass samples the surface textures).
    pub fn process_shader_surfaces(&mut self) {
        let sample = self.frame_sample;
        self.caches
            .surface
            .render_pending(&self.device, &self.queue, sample);
    }

    /// Whether any animated shader surface was composited recently — drives
    /// `DemandReason::ShaderSurface` pacing.
    pub fn has_active_shader_surfaces(&self) -> bool {
        self.caches.surface.has_active_surfaces()
    }

    /// The cadence the `DemandReason::ShaderSurface` demand should run at,
    /// given the window's display refresh as the ceiling: the max of the
    /// active surfaces' `:fps` caps (uncapped active surfaces force full
    /// rate), clamped to `[1, display_rate]`.
    pub fn shader_surface_demand_rate(&self, display_rate: u32) -> u32 {
        let ceiling = display_rate.max(1);
        match self.caches.surface.active_animation_max_fps() {
            Some(cap) => cap.clamp(1, ceiling),
            None => ceiling,
        }
    }
}

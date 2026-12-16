//! Drawing parameters are immutable resources, never renderer-global GPU state.

mod parameters;
pub(super) use parameters::{DrawParameterCache, DrawParameters};

use super::{WgpuRenderer, target::RenderTarget};

/// Scoped drawing destination. Dropping it requires no global-state restoration.
pub struct DrawContext<'r, 't> {
    pub(super) renderer: &'r mut WgpuRenderer,
    pub(super) target: RenderTarget<'t>,
    pub(super) parameters: DrawParameters,
}

impl WgpuRenderer {
    /// Copy an already-validated composition into the native content viewport;
    /// whole-frame opacity is applied once, after composition and postprocessing.
    pub fn place_native_content(
        &mut self,
        placement: super::NativeContentPlacement<'_>,
        mut background: romacs_display_protocol::Color,
        opacity: f32,
    ) {
        background.a *= opacity;
        let mut draw = self.begin_draw(placement.target);
        let size = draw.target.surface.logical_size();
        draw.parameters = draw.renderer.parameters_with_alpha([size.width(), size.height()], opacity);
        draw.renderer.paint_blit(
            draw.target,
            &draw.parameters,
            placement.source.bind_group(),
            background,
        );
    }

    pub fn begin_draw<'r, 't>(&'r mut self, target: RenderTarget<'t>) -> DrawContext<'r, 't> {
        assert_eq!(
            target.view.texture().format(),
            self.surface_format,
            "draw target must match the renderer's pipeline format"
        );
        let size = target.surface.logical_size();
        let parameters = self.parameters([size.width(), size.height()]);
        DrawContext {
            renderer: self,
            target,
            parameters,
        }
    }
}

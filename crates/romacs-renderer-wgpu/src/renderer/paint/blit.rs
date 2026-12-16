//! Native-content copying is a target-local draw, not an implicit fullscreen operation.
use super::super::{RenderTarget, WgpuRenderer, draw::DrawParameters};
use crate::vertex::GlyphVertex;

impl WgpuRenderer {
    /// Copy SRC_BIND_GROUP's native content onto TARGET over BACKGROUND.
    pub(in crate::renderer) fn paint_blit(
        &mut self,
        target: RenderTarget<'_>,
        draw: &DrawParameters,
        src_bind_group: &wgpu::BindGroup,
        background: romacs_display_protocol::Color,
    ) {
        let dst_view = target.view;
        let size = target.surface.logical_size();
        let (w, h) = (size.width(), size.height());
        let clear = self.native_clear(background);
        let pipeline = &self.pipelines.native_copy;
        let vertices = [
            GlyphVertex {
                position: [0.0, 0.0],
                tex_coords: [0.0, 0.0],
                color: [1.0, 1.0, 1.0, 1.0],
            },
            GlyphVertex {
                position: [w, 0.0],
                tex_coords: [1.0, 0.0],
                color: [1.0, 1.0, 1.0, 1.0],
            },
            GlyphVertex {
                position: [w, h],
                tex_coords: [1.0, 1.0],
                color: [1.0, 1.0, 1.0, 1.0],
            },
            GlyphVertex {
                position: [0.0, 0.0],
                tex_coords: [0.0, 0.0],
                color: [1.0, 1.0, 1.0, 1.0],
            },
            GlyphVertex {
                position: [w, h],
                tex_coords: [1.0, 1.0],
                color: [1.0, 1.0, 1.0, 1.0],
            },
            GlyphVertex {
                position: [0.0, h],
                tex_coords: [0.0, 1.0],
                color: [1.0, 1.0, 1.0, 1.0],
            },
        ];

        let upload = self
            .arenas
            .image
            .upload(&self.device, &self.queue, &vertices);

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Blit Encoder"),
            });

        {
            let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Blit Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: dst_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            if let Some(ref upload) = upload {
                render_pass.set_pipeline(pipeline);
                render_pass.set_bind_group(0, draw.binding(), &[]);
                render_pass.set_bind_group(1, src_bind_group, &[]);
                render_pass.set_vertex_buffer(0, upload.buffer_slice());
                render_pass.draw(0..6, 0..1);
            }
        }

        self.submit_commands(std::iter::once(encoder.finish()));
    }

    /// BG as the clear colour of a native sRGB target, which stores
    /// encoded-premultiplied RGB. Clears are supplied in linear space before
    /// attachment encoding, so perform the same encode -> multiply -> decode
    /// as fs_native.
    fn native_clear(&self, bg: romacs_display_protocol::Color) -> wgpu::Color {
        let straight = if self.surface_format.is_srgb() {
            bg.linear_to_srgb()
        } else {
            bg
        };
        let premultiplied = romacs_display_protocol::Color::new(
            straight.r * bg.a,
            straight.g * bg.a,
            straight.b * bg.a,
            bg.a,
        );
        let clear = if self.surface_format.is_srgb() {
            premultiplied.srgb_to_linear()
        } else {
            premultiplied
        };
        wgpu::Color {
            r: clear.r as f64,
            g: clear.g as f64,
            b: clear.b as f64,
            a: clear.a as f64,
        }
    }
}

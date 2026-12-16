//! Every render pipeline the renderer draws with, each built on its first
//! use. The pipelines differ in a few things only (shader entry points,
//! vertex layout, blend), and a [`Spec`] names just those.

use super::deferred_resource::DeferredResource;
use super::resources::Pipelines;
use crate::vertex::{CoverageGlyphInstance, GlyphVertex, RectInstance, RectVertex, RoundedRectVertex};
use std::sync::Arc;

type Pipeline = DeferredResource<wgpu::RenderPipeline>;

/// A draw shader's source: `shaders/common.wgsl`, the uniforms and rounded
/// clip every one of them shares, then FILE.
macro_rules! draw_shader {
    ($file:literal) => {
        concat!(include_str!("../shaders/common.wgsl"), include_str!(concat!("../shaders/", $file)))
    };
}

pub(super) const RECT_SHADER: &str = draw_shader!("rect.wgsl");
pub(super) const ROUNDED_RECT_SHADER: &str = draw_shader!("rounded_rect.wgsl");
pub(super) const GLYPH_SHADER: &str = draw_shader!("glyph.wgsl");
pub(super) const COVERAGE_SHADER: &str = draw_shader!("glyph_coverage.wgsl");
pub(super) const IMAGE_SHADER: &str = draw_shader!("image.wgsl");

#[derive(Clone, Copy)]
enum GlyphCoverageMask {
    Grayscale,
    Subpixel,
}

impl GlyphCoverageMask {
    fn fragment_entry_point(self) -> &'static str {
        match self {
            Self::Grayscale => "fs_grayscale",
            Self::Subpixel => "fs_subpixel",
        }
    }
}

/// What one pipeline is built from, beyond the device and target format.
struct Spec<'a> {
    label: &'static str,
    layout: &'a wgpu::PipelineLayout,
    shader: &'a wgpu::ShaderModule,
    vertex: (&'static str, wgpu::VertexBufferLayout<'static>),
    fragment: &'static str,
    blend: Option<wgpu::BlendState>,
    /// A triangle list of vertices, or a strip per instanced quad.
    topology: wgpu::PrimitiveTopology,
}

impl<'a> Spec<'a> {
    /// A pipeline drawing through SHADER's `vs_main` and FRAGMENT.
    fn new(
        (label, layout, shader): (&'static str, &'a wgpu::PipelineLayout, &'a wgpu::ShaderModule),
        vertex: wgpu::VertexBufferLayout<'static>,
        (fragment, blend): (&'static str, Option<wgpu::BlendState>),
    ) -> Self {
        Self { label, layout, shader, vertex: ("vs_main", vertex), fragment, blend, topology: wgpu::PrimitiveTopology::TriangleList }
    }
}

/// The shader modules the pipelines are built from.
struct Shaders {
    rect: wgpu::ShaderModule,
    rounded: wgpu::ShaderModule,
    glyph: wgpu::ShaderModule,
    coverage: wgpu::ShaderModule,
    image: wgpu::ShaderModule,
}

impl Shaders {
    fn new(device: &wgpu::Device) -> Self {
        let module = |label, source: &'static str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            })
        };
        Self {
            rect: module("Rect Shader", RECT_SHADER),
            rounded: module("Rounded Rect Shader", ROUNDED_RECT_SHADER),
            glyph: module("Glyph Shader", GLYPH_SHADER),
            coverage: module("Coverage Glyph Shader", COVERAGE_SHADER),
            image: module("Image Shader", IMAGE_SHADER),
        }
    }
}

/// The device, target format, layouts and shaders every pipeline shares.
pub(super) struct PipelineKit {
    device: Arc<wgpu::Device>,
    format: wgpu::TextureFormat,
    /// Group 0 only: the draw parameters.
    plain: wgpu::PipelineLayout,
    /// Group 0 and a glyph atlas page.
    glyph: wgpu::PipelineLayout,
    /// Group 0 and an image texture.
    image: wgpu::PipelineLayout,
    shaders: Shaders,
}

impl PipelineKit {
    /// The kit drawing into FORMAT on DEVICE, its draws' parameters bound
    /// by UNIFORMS and their images by IMAGES.
    pub(super) fn new(
        device: &Arc<wgpu::Device>,
        format: wgpu::TextureFormat,
        uniforms: &wgpu::BindGroupLayout,
        images: &wgpu::BindGroupLayout,
    ) -> Self {
        let layout = |label, groups: &[Option<&wgpu::BindGroupLayout>]| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: groups,
                immediate_size: 0,
            })
        };
        let atlas = glyph_bind_group_layout(device);
        Self {
            device: Arc::clone(device),
            format,
            plain: layout("Rect Pipeline Layout", &[Some(uniforms)]),
            glyph: layout("Glyph Pipeline Layout", &[Some(uniforms), Some(&atlas)]),
            image: layout("Image Pipeline Layout", &[Some(uniforms), Some(images)]),
            shaders: Shaders::new(device),
        }
    }

    /// Every pipeline, none built yet.
    pub(super) fn pipelines(&self) -> Pipelines {
        let (alpha, premultiplied) =
            (wgpu::BlendState::ALPHA_BLENDING, wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        let srgb_native = if self.format.is_srgb() { "fs_native" } else { "fs_copy" };
        Pipelines {
            rect: self.rect("rect", alpha),
            quad: self.quad("quad", alpha),
            background_quad: self.quad("background_quad", background_blend(false)),
            background_rounded_rect: self.rounded("background_rounded_rect", background_blend(true)),
            transparent_glyph: self.coverage(GlyphCoverageMask::Grayscale, true),
            rounded_rect: self.rounded("rounded_rect", alpha),
            // SDF fills emit premultiplied RGB; border blending is straight.
            rounded_fill: self.rounded("rounded_fill", premultiplied),
            glyph: self.glyph(),
            grayscale_glyph: self.coverage(GlyphCoverageMask::Grayscale, false),
            subpixel_glyph: self.coverage(GlyphCoverageMask::Subpixel, false),
            image: self.image(Some(alpha), "fs_main"),
            native_copy: self.image(None, srgb_native),
            composition: self.image(Some(premultiplied), "fs_copy"),
            // XRGB/BGRX DMA-BUF textures carry alpha 0: the vertex alpha stands in.
            opaque_image: self.image(Some(alpha), "fs_main_opaque"),
        }
    }

    /// SPEC's pipeline, built on its first use.
    fn build(&self, spec: Spec<'_>) -> Pipeline {
        let (device, format) = (Arc::clone(&self.device), self.format);
        let (layout, shader) = (spec.layout.clone(), spec.shader.clone());
        let Spec { label, vertex: (vertex_entry, buffer), fragment, blend, topology, .. } = spec;
        DeferredResource::new(move || {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vertex_entry),
                    buffers: &[Some(buffer)],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState { topology, ..wgpu::PrimitiveState::default() },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                cache: None,
                multiview_mask: None,
            })
        })
    }


    fn rect(&self, label: &'static str, blend: wgpu::BlendState) -> Pipeline {
        self.build(Spec::new((label, &self.plain, &self.shaders.rect), RectVertex::desc(), ("fs_main", Some(blend))))
    }

    /// Solid rectangles drawn as instanced quads.
    fn quad(&self, label: &'static str, blend: wgpu::BlendState) -> Pipeline {
        let spec = Spec::new((label, &self.plain, &self.shaders.rect), RectInstance::desc(), ("fs_main", Some(blend)));
        self.build(Spec { vertex: ("vs_instance", RectInstance::desc()), topology: wgpu::PrimitiveTopology::TriangleStrip, ..spec })
    }

    fn rounded(&self, label: &'static str, blend: wgpu::BlendState) -> Pipeline {
        let shader = &self.shaders.rounded;
        self.build(Spec::new((label, &self.plain, shader), RoundedRectVertex::desc(), ("fs_main", Some(blend))))
    }

    fn glyph(&self) -> Pipeline {
        let shader = &self.shaders.glyph;
        let blend = Some(wgpu::BlendState::ALPHA_BLENDING);
        self.build(Spec::new(("Glyph Pipeline", &self.glyph, shader), GlyphVertex::desc(), ("fs_main", blend)))
    }

    /// Coverage glyphs in MASK's composite, or blended over what is there when TRANSPARENT.
    fn coverage(&self, mask: GlyphCoverageMask, transparent: bool) -> Pipeline {
        let fragment = if transparent { "fs_transparent" } else { mask.fragment_entry_point() };
        let blend = transparent.then_some(wgpu::BlendState::ALPHA_BLENDING);
        let shader = &self.shaders.coverage;
        let label = "Coverage Glyph Pipeline";
        let spec = Spec::new((label, &self.glyph, shader), CoverageGlyphInstance::desc(), (fragment, blend));
        self.build(Spec { topology: wgpu::PrimitiveTopology::TriangleStrip, ..spec })
    }

    /// Textured quads in the glyph vertex format: images and copies of pictures.
    fn image(&self, blend: Option<wgpu::BlendState>, fragment: &'static str) -> Pipeline {
        let shader = &self.shaders.image;
        self.build(Spec::new(("Image Pipeline", &self.image, shader), GlyphVertex::desc(), (fragment, blend)))
    }
}

/// Background fills replace alpha rather than accumulating it over the clear
/// and over one another. Constant alpha supplies the frame opacity; source
/// alpha still carries geometry coverage (including rounded corners).
fn background_blend(premultiplied: bool) -> wgpu::BlendState {
    let src_factor = if premultiplied { wgpu::BlendFactor::One } else { wgpu::BlendFactor::SrcAlpha };
    wgpu::BlendState {
        color: wgpu::BlendComponent { src_factor, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Constant,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        },
    }
}

/// A glyph atlas page: its texture and filtering sampler, read by fragments.
fn glyph_bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Glyph Bind Group Layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}

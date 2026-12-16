//! WGPU renderer primitives shared by display backends.

// Renderer entry points and GPU-pipeline builders take many positional
// parameters (geometry, colors, atlas/pipeline handles); folding them into
// structs is a separate refactor, so this bulk category is allowed crate-wide.
#![allow(clippy::too_many_arguments)]
#![forbid(unsafe_code)]

pub mod gpu_policy;
pub mod cost;
pub mod diagnostics;
pub mod font_materializer;
pub mod glyph_atlas;
pub mod image_cache;
pub use romacs_imaging::{image_probe, image_sequence, svg, xbm, xpm};
pub mod model;
pub mod document;
pub mod renderer;
mod root_gpu_timing;
pub mod scene_graph;
pub mod shader_surface;
pub mod shader_surface_cache;
#[cfg(test)]
#[path = "tests/texture_discipline_test.rs"]
mod texture_discipline_test;
pub use svg::SvgResourceContext;
pub mod vertex;


pub use gpu_policy::{choose_adapter, new_instance, request_renderer_device};
pub use image_cache::{ImageCache, ImageMetadata};
pub use image_probe::{ImageProbeSource, admit, probe_image_layout};
pub use renderer::{
    BudgetExceeded, GpuBudgetOwner, RowCache, SnapshotLease, SnapshotSize,
    UnpooledTexture, WgpuRenderer, texture_bytes,
};
pub use shader_surface::{
    ShaderValidationError, SurfaceContract, SurfaceUniformInit, compose_surface_wgsl,
    validate_surface_wgsl,
};
pub use vertex::{Uniforms};
pub use glyph_atlas::{WgpuGlyphAtlas, allocator, pages, types};
pub use shader_surface_cache::ShaderSurfaceCache;

/// Whether the WGPU backend has a concrete rendering path for a graphical
/// face feature.
///
/// Keep this match exhaustive: extending the shared capability domain should
/// fail this crate's build until the renderer makes an explicit decision.
pub const fn supports_graphical_face_attribute(
    attribute: romacs_display_protocol::GraphicalFaceAttribute,
) -> bool {
    use romacs_display_protocol::{GraphicalFaceAttribute, UnderlineStyle};

    match attribute {
        GraphicalFaceAttribute::Foreground
        | GraphicalFaceAttribute::Background
        | GraphicalFaceAttribute::DistantForeground
        | GraphicalFaceAttribute::Stipple
        | GraphicalFaceAttribute::Underline(
            UnderlineStyle::None
            | UnderlineStyle::Line
            | UnderlineStyle::Double
            | UnderlineStyle::Wave
            | UnderlineStyle::Dotted
            | UnderlineStyle::Dashed,
        )
        | GraphicalFaceAttribute::Overline
        | GraphicalFaceAttribute::StrikeThrough
        | GraphicalFaceAttribute::Box
        | GraphicalFaceAttribute::InverseVideo
        | GraphicalFaceAttribute::Extend => true,
    }
}

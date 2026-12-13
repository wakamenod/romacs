//! Shared protocol types between layout, renderer, and runtime crates.

// The wide scene-/glyph-builder and FFI-index constructors in this crate
// (frame_glyphs) mirror fixed wire/data
// layouts; folding their parameters into structs is a separate refactor, so
// `too_many_arguments` is allowed crate-wide rather than at each of the ~15 sites.
#![allow(clippy::too_many_arguments)]

pub mod call_count;
pub mod busy_logo;
pub mod cursor;
pub mod display_rows;
pub(crate) mod effect_command;
pub mod effect_config;
pub mod face;
pub mod font;
pub mod frame_glyphs;
pub mod frame_time;
pub mod fullscreen;
pub mod geometry;
pub mod image;
pub mod image_diagnostic;
pub mod input_progress;
pub mod key_edge;
pub mod surface_pointer;
pub mod surface_ime;
pub mod key_repeat_log;
pub(crate) mod layer;
pub mod meter;
pub mod model;
pub mod modifier_policy;
pub mod input_source;
pub mod monitor;
pub mod document;
pub mod motion_spec;
pub mod present_mapping;
pub mod present_trace;
pub mod presentation_point;
pub(crate) mod presented_frame;
pub mod submission;
pub mod surface_fit;
pub mod surface_stream;
pub mod text_animation;
pub mod types;
pub(crate) mod visual_config;
pub mod x11_colors;

pub use effect_command::*;
pub use effect_config::*;
pub use face::*;
pub use frame_glyphs::*;
pub use geometry::*;
pub use image::*;
pub use present_mapping::*;
pub use presentation_point::PresentationFramePoint;
pub use fullscreen::FrameFullscreen;
pub use monitor::Monitor;
pub use surface_fit::{SurfaceFilter, SurfaceFit, SurfacePlacement, SurfacePresentation};
pub use surface_stream::SurfaceStreamEnd;

pub use layer::*;
pub use presented_frame::*;
pub use motion_spec::TransitionEasing;
pub use types::*;
pub use visual_config::*;
pub use x11_colors::{x11_color_lookup, x11_color_spec_16bit, x11_color_value, X11_COLOR_NAMES};

/// A modifier bit in the frontend transport.
///
/// Bit positions are wire values shared with `romacs-core`'s `RENDER_*` and
/// the display runtime's `ROMACS_*` masks; `Shift` through `Super` keep
/// their historical positions, `Alt` and `Hyper` appended in that order.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TransportModifierBit {
    Shift,
    Ctrl,
    Meta,
    Super,
    Alt,
    Hyper,
}

impl TransportModifierBit {
    /// The wire mask for this bit.
    pub const fn mask(self) -> u32 {
        match self {
            TransportModifierBit::Shift => 1 << 0,
            TransportModifierBit::Ctrl => 1 << 1,
            TransportModifierBit::Meta => 1 << 2,
            TransportModifierBit::Super => 1 << 3,
            TransportModifierBit::Alt => 1 << 4,
            TransportModifierBit::Hyper => 1 << 5,
        }
    }
}

#[cfg(test)]
mod tests;

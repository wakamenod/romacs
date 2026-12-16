//! The draw order for one frame.
//!
//! Owns: the *sequence*, and only the sequence — acquire the surface, draw
//! the frame onto it, and return a [`RenderedFrameSurface`] for `present` to
//! hand to the platform. Each phase lives in a submodule with its own
//! charter:
//!
//! - `surface` — getting the swapchain texture, and naming how that fails.
//! - `composition_targets` — the offscreen textures a frame composes through.
//! - `scene` — the editor's own picture: glyphs, child frames, content
//!   overlays. Its root pass blits its retained cursorless picture when the
//!   frame's rows are unchanged.
//! - `chrome` — the window-level overlays drawn over it.
//! - `present` — handing the result to the platform and publishing what it
//!   says about the screen.
//!
//! Must not: know how any single phase draws. When a body here grows past
//! "call the phase, check the outcome", it belongs in a phase.
//!
//! One ordering is load-bearing: the frame itself is materialized *after*
//! the surface is acquired. Acquisition has several early returns, so taking
//! the frame first is work thrown away outright on any lost, outdated or
//! occluded surface. [`surface::SurfaceAcquired`], which only
//! `surface::acquire_current_texture` can construct, enforces it: moving the
//! take above acquisition does not compile.

/// Everything drawn *over* the composed editor picture, in window
/// coordinates: the transient overlays (`transient_overlays`).
pub(in crate::render_thread) mod chrome {
    pub(in crate::render_thread) mod transient_overlays;
}
mod composition_targets;
mod present;
mod scene;
pub(in crate::render_thread) mod surface;

use self::chrome::transient_overlays;
use self::surface::FrameRenderFailure;
use super::RenderApp;
use super::frame_windows::{
    FrameLifecycle, GuiFrameNativeWindowState, GuiFrameRenderState, GuiFrameWindowState,
};
use super::state::CHILD_FRAME_STYLE;
use romacs_display_protocol::frame_glyphs::FrameGlyphBuffer;
use romacs_display_protocol::present_trace::Stage;
use romacs_display_protocol::{PresentMapping, SurfaceState};
use romacs_renderer_wgpu::WgpuRenderer;
use romacs_renderer_wgpu::diagnostics::Span;
use romacs_renderer_wgpu::renderer::{NativeContentPlacement, RenderTarget};
use std::sync::Arc;

/// A frame drawn and ready to present.
struct RenderedFrameSurface {
    output: wgpu::SurfaceTexture,
    frame: Arc<FrameGlyphBuffer>,
    /// What the composed picture holds of the native models (design §6.2).
    models: super::models::ModelPicture,
}

/// Where one frame is drawn: the view, the frame, how it maps onto the
/// surface, and where its offscreen picture lands on the native surface.
struct Composition<'a> {
    view: &'a wgpu::TextureView,
    frame: &'a FrameGlyphBuffer,
    mapping: PresentMapping,
    placement: Option<NativeContentPlacement<'a>>,
}

/// The mapping a frame draws through, once its native surface is drawable
/// and editor content is waiting for it.
fn composition_mapping(
    render: &mut GuiFrameRenderState,
    surface_state: SurfaceState,
) -> Result<PresentMapping, FrameRenderFailure> {
    // Native readiness precedes editor-content and scratch-admission checks.
    render.set_surface_state(surface_state);
    if matches!(surface_state, SurfaceState::Suspended) {
        return Err(FrameRenderFailure::WindowNotReady);
    }
    render
        .present_mapping()
        .ok_or(FrameRenderFailure::AwaitingContent)
}

fn render_frame_window_contents_to_surface(
    renderer: &mut WgpuRenderer,
    window_state: &mut GuiFrameWindowState,
    device_lost: &mut crate::render_thread::device_loss::DeviceLossDetector,
    models: &super::models::ModelPicture,
) -> Result<RenderedFrameSurface, FrameRenderFailure> {
    // Reserve interactive child composition before acquiring a swapchain,
    // sampling motion, publishing projections or consuming presentation hints.
    let FrameLifecycle::Active { native, .. } = &window_state.lifecycle else {
        return Err(FrameRenderFailure::WindowNotReady);
    };
    let render = &mut window_state.render;
    let mapping = composition_mapping(render, native.surface_state())?;
    if !render.has_current_frame() {
        return Err(FrameRenderFailure::AwaitingContent);
    }
    let targets = composition_targets::prepare_frame_targets(renderer, render, mapping.surface())?;
    render.child_opacity_src = targets.picture;
    renderer.collect_referenced_surfaces();
    let result = render_reserved(
        renderer,
        native,
        render,
        device_lost,
        mapping,
        targets.native,
        models,
    );
    render.child_opacity_src = None;
    let referenced = renderer.take_referenced_surfaces();
    if result.is_ok() {
        render.compositor.note_shown_surfaces(referenced);
    }
    result
}

/// Acquire the swapchain texture, then take the frame to draw onto it.
fn acquire_frame(
    renderer: &WgpuRenderer,
    native: &GuiFrameNativeWindowState,
    render: &mut GuiFrameRenderState,
    device_lost: &mut crate::render_thread::device_loss::DeviceLossDetector,
    mapping: PresentMapping,
) -> Result<(wgpu::SurfaceTexture, Arc<FrameGlyphBuffer>), FrameRenderFailure> {
    let surface = native
        .surface
        .as_ref()
        .ok_or(FrameRenderFailure::WindowNotReady)?;
    let surface::AcquiredSurface { output, acquired } = {
        let _acquire = Span::new(
            Stage::AcquireStart,
            Stage::AcquireEnd,
            render.emacs_frame_id,
            mapping.presentation(),
        );
        romacs_display_protocol::meter::spent(crate::render_thread::frame_cost::ACQUIRE, || {
            surface::acquire_current_texture(surface, device_lost, render.emacs_frame_id)
        })?
    };
    let frame = render
        .take_current_frame_for_render(&acquired, renderer.frame_sample())
        .ok_or(FrameRenderFailure::AwaitingContent)?;
    romacs_display_protocol::present_trace::record(
        Stage::RenderStart,
        render.emacs_frame_id,
        frame.presentation_id,
    );
    render.begin_presentable_render();
    Ok((output, frame))
}

fn render_reserved(
    renderer: &mut WgpuRenderer,
    native: &GuiFrameNativeWindowState,
    render: &mut GuiFrameRenderState,
    device_lost: &mut crate::render_thread::device_loss::DeviceLossDetector,
    mapping: PresentMapping,
    native_content: Option<romacs_renderer_wgpu::SnapshotLease>,
    models: &super::models::ModelPicture,
) -> Result<RenderedFrameSurface, FrameRenderFailure> {
    let (output, frame) = acquire_frame(renderer, native, render, device_lost, mapping)?;
    let native_view = output
        .texture
        .create_view(&wgpu::TextureViewDescriptor::default());
    let view = native_content
        .as_ref()
        .map_or_else(|| native_view.clone(), |lease| lease.view().clone());
    let placement = native_content
        .as_ref()
        .map(|content| {
            NativeContentPlacement::new(RenderTarget::new(&native_view, mapping.surface()), content)
        })
        .transpose()
        .map_err(|error| {
            tracing::error!(?error, "native content placement rejected");
            FrameRenderFailure::WindowNotReady
        })?;
    let composition = Composition {
        view: &view,
        frame: &frame,
        mapping,
        placement,
    };
    let models = compose_at_window_scale(renderer, native, render, composition, models)?;
    Ok(RenderedFrameSurface {
        output,
        frame,
        models,
    })
}

/// Draw COMPOSITION with the renderer sized and scaled to this window.
///
/// One renderer serves every frame window, so its previous size and scale
/// come back once the frame is drawn, whether or not drawing succeeded.
fn compose_at_window_scale(
    renderer: &mut WgpuRenderer,
    native: &GuiFrameNativeWindowState,
    render: &mut GuiFrameRenderState,
    composition: Composition<'_>,
    models: &super::models::ModelPicture,
) -> Result<super::models::ModelPicture, FrameRenderFailure> {
    let previous = (renderer.scale_factor(), renderer.width(), renderer.height());
    renderer.set_scale_factor(native.scale_factor as f32);
    renderer.resize(native.content_size().0, native.content_size().1);
    composition_targets::report_unpooled_gpu_textures(renderer, render);
    let drawn = draw_frame(renderer, native, render, composition, models);
    if drawn.is_err() {
        // Submit what was drawn into the output before it is dropped.
        renderer.flush_frame_submission();
        render.mark_dirty();
    }
    renderer.set_scale_factor(previous.0);
    renderer.resize(previous.1, previous.2);
    drawn
}

/// Draw the frame straight onto its view — root glyphs, then everything
/// over them — and place the picture on the native surface.
///
/// A full composition replaces the whole picture: it holds exactly the
/// models its glyph passes (root and child frames) composited now, so a
/// fully clipped glyph pictures nothing.
fn draw_frame(
    renderer: &mut WgpuRenderer,
    native: &GuiFrameNativeWindowState,
    render: &mut GuiFrameRenderState,
    composition: Composition<'_>,
    models: &super::models::ModelPicture,
) -> Result<super::models::ModelPicture, FrameRenderFailure> {
    let Composition {
        view,
        frame,
        mapping,
        placement,
    } = composition;
    let size = native.content_size();
    // A live frame always shows its cursor; only `scene`'s retained root
    // picture is drawn without one.
    scene::render_frame_root_glyphs(renderer, render, view, frame, mapping, true);
    let _non_root = Span::new(
        Stage::NonRootStart,
        Stage::NonRootEnd,
        render.emacs_frame_id,
        frame.presentation_id,
    );
    scene::render_frame_content_overlays(
        renderer,
        size,
        render,
        view,
        frame,
        true,
        &CHILD_FRAME_STYLE,
    )?;
    transient_overlays::draw_panels(renderer, render, view, size.0, size.1);
    transient_overlays::draw_busy(renderer, render, view, frame, size);
    let models = super::models::picture_of(renderer.take_drawn_surfaces(), models);
    if let Some(placement) = placement {
        renderer.place_native_content(
            placement,
            frame.background,
            render.applied_frame_alpha,
        );
    }
    Ok(models)
}

#[cfg(test)]
#[path = "tests/render_pass_test.rs"]
mod tests;

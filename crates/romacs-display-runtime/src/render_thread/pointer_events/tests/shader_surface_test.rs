use super::*;
use crate::render_thread::frame_windows::GuiFrameRenderState;
use romacs_display_protocol::frame_glyphs::{FrameGlyph, FrameGlyphBuffer};
use romacs_display_protocol::{
    PresentationId, SurfaceId,
    types::{Color, DisplayFrameId, Rect},
};

const FRAME: u64 = 0x42;
/// A surface away from the pointer.
const POINTED_AT: u32 = 1;
/// The surface sitting at the pointer's coordinates.
const AT_RAW_COORDINATES: u32 = 2;
/// No renderer: every surface stretches over its glyph, as it would draw.
const NO_RENDERER: super::surface_hit::Surfaces<'static> = super::surface_hit::Surfaces { renderer: None, scale: 1.0 };

fn blank_frame(presentation: PresentationId) -> FrameGlyphBuffer {
    let mut frame = FrameGlyphBuffer::with_size(800.0, 600.0);
    crate::render_thread::place_frame(
        &mut frame,
        DisplayFrameId::new(FRAME),
        DisplayFrameId::new(0),
        0.0,
        0.0,
        0,
        0.0,
        Color::BLACK,
        1.0,
    );
    frame.presentation_id = presentation;
    frame
}

fn frame_with_two_surfaces(presentation: PresentationId) -> FrameGlyphBuffer {
    let mut frame = blank_frame(presentation);
    let mut frame_b = romacs_display_protocol::FrameGlyphBuilder::new(&mut frame);
    frame_b.add_surface((SurfaceId::new(POINTED_AT), romacs_display_protocol::SurfacePresentation::default()), (40.0, 20.0, frame_b.slot_row(20.0)), (40.0, 40.0), romacs_display_protocol::FaceId::new(0));
    frame_b.add_surface((SurfaceId::new(AT_RAW_COORDINATES), romacs_display_protocol::SurfacePresentation::default()), (240.0, 20.0, frame_b.slot_row(20.0)), (80.0, 40.0), romacs_display_protocol::FaceId::new(0));
    frame
}

fn render_showing_two_surfaces(presentation: PresentationId) -> GuiFrameRenderState {
    let mut render = GuiFrameRenderState::new_without_device(FRAME);
    render.set_current_frame(Some(frame_with_two_surfaces(presentation)));
    render
}

#[test]
fn a_frame_reaches_the_shader_surface_at_the_pointers_own_coordinates() {
    let render = render_showing_two_surfaces(PresentationId::new(11));

    assert_eq!(
        RenderApp::surface_target_for_frame_window(&render, FRAME, (260.0, 40.0), NO_RENDERER),
        Some((AT_RAW_COORDINATES, 0.25, 0.5)),
        "the pointer is over the surface its own coordinates name"
    );
}

/// RENDER showing two surfaces, the one at the raw coordinates drawn over
/// the other where they overlap and clipped to its right and lower part,
/// as a window over a split clips the page it shows.
fn render_with_a_clipped_surface_over_another() -> GuiFrameRenderState {
    let mut frame = blank_frame(PresentationId::new(12));
    let mut frame_b = romacs_display_protocol::FrameGlyphBuilder::new(&mut frame);
    frame_b.add_surface((SurfaceId::new(POINTED_AT), romacs_display_protocol::SurfacePresentation::default()), (240.0, 20.0, frame_b.slot_row(20.0)), (80.0, 40.0), romacs_display_protocol::FaceId::new(0));
    frame_b.add_surface((SurfaceId::new(AT_RAW_COORDINATES), romacs_display_protocol::SurfacePresentation::default()), (240.0, 20.0, frame_b.slot_row(20.0)), (80.0, 40.0), romacs_display_protocol::FaceId::new(0));
    frame.edit_last_glyph(|glyph| if let FrameGlyph::Surface { clip_rect, .. } = glyph {
        *clip_rect = Some(Rect { x: 260.0, y: 30.0, width: 60.0, height: 30.0 });
    });
    let mut render = GuiFrameRenderState::new_without_device(FRAME);
    render.set_current_frame(Some(frame));
    render
}

/// A point inside a clipped surface's clip hits it, measured from the
/// glyph's own top-left though its top and left are clipped away.
#[test]
fn a_point_inside_a_surfaces_clip_hits_it_from_the_glyphs_top_left() {
    let render = render_with_a_clipped_surface_over_another();
    assert_eq!(
        RenderApp::surface_target_for_frame_window(&render, FRAME, (270.0, 35.0), NO_RENDERER),
        Some((AT_RAW_COORDINATES, 0.375, 0.375)),
    );
}

/// A point on a surface glyph's clipped-away part, with nothing beneath,
/// hits no surface.
#[test]
fn a_point_outside_a_surfaces_clip_misses_it() {
    let mut frame = blank_frame(PresentationId::new(13));
    let mut frame_b = romacs_display_protocol::FrameGlyphBuilder::new(&mut frame);
    frame_b.add_surface((SurfaceId::new(AT_RAW_COORDINATES), romacs_display_protocol::SurfacePresentation::default()), (240.0, 20.0, frame_b.slot_row(20.0)), (80.0, 40.0), romacs_display_protocol::FaceId::new(0));
    frame.edit_last_glyph(|glyph| if let FrameGlyph::Surface { clip_rect, .. } = glyph {
        *clip_rect = Some(Rect { x: 260.0, y: 30.0, width: 60.0, height: 30.0 });
    });
    let mut render = GuiFrameRenderState::new_without_device(FRAME);
    render.set_current_frame(Some(frame));
    assert_eq!(RenderApp::surface_target_for_frame_window(&render, FRAME, (250.0, 25.0), NO_RENDERER), None);
}

/// A point on a surface glyph's clipped-away part misses it and reaches
/// the surface beneath.
#[test]
fn a_point_outside_a_surfaces_clip_reaches_the_surface_beneath() {
    let render = render_with_a_clipped_surface_over_another();
    assert_eq!(
        RenderApp::surface_target_for_frame_window(&render, FRAME, (250.0, 25.0), NO_RENDERER),
        Some((POINTED_AT, 0.125, 0.125)),
    );
}

/// A floating pill over a surface takes a press on it, as the VM hits it;
/// its transparent corner cutouts and the room past it reach the surface.
#[test]
fn a_floating_pill_shields_the_surface_but_not_through_its_corners() {
    let mut frame = frame_with_two_surfaces(PresentationId::new(12));
    frame.rounded_fills.push(romacs_display_protocol::RoundedFill {
        bounds: Rect::new(248.0, 28.0, 40.0, 20.0), radius: 6.0, color: Color::BLACK, border: None, opaque: true,
    });
    let mut render = GuiFrameRenderState::new_without_device(FRAME);
    render.set_current_frame(Some(frame));
    let hit = |x, y| RenderApp::surface_target_for_frame_window(&render, FRAME, (x, y), NO_RENDERER).map(|(surface, ..)| surface);
    assert_eq!(hit(260.0, 40.0), None, "on the pill");
    assert_eq!(hit(248.5, 28.5), Some(AT_RAW_COORDINATES), "its corner's cutout");
    assert_eq!(hit(300.0, 40.0), Some(AT_RAW_COORDINATES), "past the pill");
}

/// A letterboxed surface (`:fit contain`) hits only where it draws: a bar
/// reaches nothing, and the picture names its own texture point.
#[test]
fn a_contained_surface_hits_only_its_picture() {
    use romacs_display_protocol::{SurfaceFit, SurfacePresentation};
    let mut frame = blank_frame(PresentationId::new(13));
    let contain = SurfacePresentation { fit: SurfaceFit::Contain, aspect: Some(1.0), ..SurfacePresentation::default() };
    let mut frame_b = romacs_display_protocol::FrameGlyphBuilder::new(&mut frame);
    frame_b.add_surface((SurfaceId::new(AT_RAW_COORDINATES), contain), (240.0, 20.0, frame_b.slot_row(20.0)), (80.0, 40.0), romacs_display_protocol::FaceId::new(0));
    let mut render = GuiFrameRenderState::new_without_device(FRAME);
    render.set_current_frame(Some(frame));
    let hit = |x, y| RenderApp::surface_target_for_frame_window(&render, FRAME, (x, y), NO_RENDERER);
    assert_eq!(hit(250.0, 30.0), None, "the bar left of the picture");
    assert_eq!(hit(310.0, 30.0), None, "the bar right of it");
    assert_eq!(hit(270.0, 30.0), Some((AT_RAW_COORDINATES, 0.25, 0.25)));
}

/// A surface the renderer holds no texture for draws nothing, so the
/// pointer over its glyph is over no surface; one with a texture is hit as
/// the renderer places it. (Its device is the DMA-BUF importer's, Linux's
/// alone.)
#[cfg(target_os = "linux")]
#[test]
fn a_surface_with_no_texture_is_no_hit() {
    let Some((device, queue)) = crate::external_frames::helper_tests::importing_device() else {
        println!("skipped: no GPU");
        return;
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: 40, height: 40, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let mut renderer = romacs_renderer_wgpu::WgpuRenderer::offscreen(std::sync::Arc::new(device), std::sync::Arc::new(queue), 800, 600);
    renderer.install_external_surface(POINTED_AT, texture).expect("installed");
    let surfaces = super::surface_hit::Surfaces { renderer: Some(&renderer), scale: 1.0 };
    let render = render_showing_two_surfaces(PresentationId::new(11));
    assert_eq!(RenderApp::surface_target_for_frame_window(&render, FRAME, (260.0, 40.0), surfaces), None, "no texture, no hit");
    assert_eq!(RenderApp::surface_target_for_frame_window(&render, FRAME, (60.0, 40.0), surfaces), Some((POINTED_AT, 0.5, 0.5)));
}

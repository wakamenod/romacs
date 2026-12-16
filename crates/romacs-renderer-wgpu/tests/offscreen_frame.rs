//! Offscreen frame render harness.
//!
//! Renders a real `FrameGlyphBuffer` through `WgpuRenderer::render_frame_glyphs`
//! into an offscreen texture and reads pixels back, with no window-system
//! surface.
//!
//! Skips (passes) cleanly where no GPU adapter is available.

use romacs_display_protocol::face::BoxVerticalEdges;
#[path = "offscreen_frame/cursor_test.rs"]
mod cursor_test;
#[path = "offscreen_frame/gl33_test.rs"]
mod gl33_test;
#[path = "offscreen_frame/ink_test.rs"]
mod ink_test;
#[path = "offscreen_frame/opacity_test.rs"]
mod opacity_test;
#[path = "offscreen_frame/row_cache_test.rs"]
mod row_cache_test;
#[path = "offscreen_frame/row_moves_test.rs"]
mod row_moves_test;
#[path = "offscreen_frame/row_scenes_test.rs"]
mod row_scenes_test;
#[path = "offscreen_frame/steady_state_test.rs"]
mod steady_state_test;
use romacs_display_protocol::frame_glyphs::{
    CursorStyle, DisplaySlotId, FrameGlyph, FrameGlyphBuffer, GlyphRowRole, WindowCursor,
};
use romacs_display_protocol::types::{
    Color, DisplayWindowId, FaceId,
};
use romacs_display_protocol::{
    BoxType, DeviceScale, Face, FaceAttributes, GeometrySize, ImageId, ImageLoadAttempt,
    ImageLoadToken, ImageRealization, ImageRotation, ImageSizeSpec, ImageSourceRect, LogicalPixels,
    PresentMapping, PresentationExtent, PresentationId, SurfaceState,
};
use romacs_renderer_wgpu::types::SubpixelRequest;
use romacs_renderer_wgpu::{WgpuGlyphAtlas, WgpuRenderer};

const W: u32 = 96;
const H: u32 = 64;

fn test_image_load(image: u32) -> ImageLoadToken {
    ImageLoadToken::new(
        ImageId::new(image),
        ImageLoadAttempt::new(1).expect("non-zero test image load attempt"),
    )
}

/// Make an RGBA raster resident as image `image`, the way a finished
/// off-thread decode arrives.
fn upload_test_image(renderer: &mut WgpuRenderer, image: u32, (width, height): (u32, u32), rgba: Vec<u8>) {
    let geometry = ImageRealization::default().resolve_geometry(
        ImageSizeSpec::default(),
        romacs_display_protocol::ImageNativeExtent::new(width, height),
        ImageRotation::None,
    );
    let metadata = romacs_imaging::decode::Decode::metadata_from_rgba(
        geometry,
        &rgba,
        romacs_display_protocol::ImageMaskKind::None,
        Default::default(),
    );
    let decoded = romacs_renderer_wgpu::image_cache::SemanticImageDecoded { metadata, geometry, data: rgba };
    renderer.upload_semantic_image(test_image_load(image), &decoded);
    assert!(renderer.is_image_ready(ImageId::new(image)), "test image must be resident");
}

struct Harness {
    renderer: WgpuRenderer,
    atlas: WgpuGlyphAtlas,
    target: wgpu::Texture,
    view: wgpu::TextureView,
}

fn try_harness() -> Option<Harness> {
    Some(harness_on(romacs_renderer_wgpu::gpu_policy::test_gpu::renderer(W, H).ok()?))
}

fn harness_on(renderer: WgpuRenderer) -> Harness {
    let mut atlas = WgpuGlyphAtlas::new(renderer.device());
    let initial_frame = FrameGlyphBuffer::default();
    atlas.set_current_frame_fonts(initial_frame.font_bindings());
    let target = renderer.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen-frame-target"),
        size: wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        // Match the renderer's surfaceless pipeline target format so the
        // render pipelines are compatible with this pass. Bytes read back are
        // therefore BGRA, sRGB-encoded (see px()).
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    Harness {
        renderer,
        atlas,
        target,
        view,
    }
}

fn mapping_for(frame: &FrameGlyphBuffer, width: u32, height: u32) -> PresentMapping {
    mapping_for_scale(frame, width, height, 1.0)
}

fn mapping_for_scale(
    frame: &FrameGlyphBuffer,
    width: u32,
    height: u32,
    scale: f32,
) -> PresentMapping {
    let SurfaceState::Drawable(surface) =
        SurfaceState::from_device_size(width, height, DeviceScale::new(scale).unwrap()).unwrap()
    else {
        unreachable!("offscreen targets are drawable")
    };
    PresentMapping::top_left_clip(
        surface,
        PresentationExtent::new(
            frame.presentation_id,
            GeometrySize::<LogicalPixels>::from_px(frame.width, frame.height).unwrap(),
        ),
    )
}

fn boxed_stretch_frame(scale: f32, face_id: FaceId) -> FrameGlyphBuffer {
    let mut frame = FrameGlyphBuffer::with_size(W as f32 / scale, H as f32 / scale);
    frame.background = Color::BLACK;
    frame.set_face_with_font(
        face_id,
        Color::WHITE,
        Some(Color::BLACK),
        "monospace",
        400,
        false,
        14.0,
        0,
        None,
        0,
        None,
        0,
        None,
    );
    let face = frame.faces.get_mut(&face_id).unwrap();
    face.attributes |= FaceAttributes::BOX;
    face.box_type = BoxType::Line;
    face.box_color = Some(Color::GREEN);
    face.box_line_width = 1.into();
    let mut frame_b = romacs_display_protocol::FrameGlyphBuilder::new(&mut frame);
    frame_b.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    frame_b.add_stretch((10.0, 8.0, frame_b.slot_row(8.0)), (20.0, 10.0), Color::BLACK, face_id, romacs_display_protocol::frame_glyphs::StretchLook::default());
    frame
}

fn top_box_edge_green_rows(buf: &[u8]) -> usize {
    let physical_x = 30;
    let physical_top = 16;
    (physical_top..physical_top + 4)
        .filter(|&y| {
            let pixel = px(buf, physical_x, y);
            pixel[1] > 180 && pixel[1] > pixel[0] + 80 && pixel[1] > pixel[2] + 80
        })
        .count()
}

#[test]
fn gnu_box_line_width_is_one_device_pixel_at_two_x_scale() {
    let Some(mut h) = try_harness() else {
        eprintln!("SKIP: no GPU adapter");
        return;
    };
    let scale = 2.0;
    let frame = boxed_stretch_frame(scale, FaceId::new(22));

    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for_scale(&frame, W, H, scale),
        false,
    );
    let buf = read_back(&h);

    assert_eq!(
        top_box_edge_green_rows(&buf),
        1,
        "GNU :box line-width 1 must paint exactly one device-pixel row"
    );
}

#[test]
fn child_frame_box_line_width_is_one_device_pixel_at_two_x_scale() {
    let Some(mut h) = try_harness() else {
        eprintln!("SKIP: no GPU adapter");
        return;
    };
    let scale = 2.0;
    h.renderer.set_scale_factor(scale);
    h.renderer.resize(W, H);
    let frame = boxed_stretch_frame(scale, FaceId::new(23));

    h.renderer.render_frame_content(
        &h.view,
        &frame,
        &mut h.atlas,
        W,
        H,
        0.0,
        0.0,
        false,
        0.0,
        None,
        1.0,
    );
    let buf = read_back(&h);

    assert_eq!(
        top_box_edge_green_rows(&buf),
        1,
        "child-frame rendering must preserve GNU device-pixel box widths"
    );
}

fn frame_with_cursor(cursor_color: Color) -> FrameGlyphBuffer {
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::rgb(0.10, 0.12, 0.16);
    // A bar cursor near the left edge: a clean top-layer cursor (no inverse
    // video), so its pixels are localized and its color is the only variable.
    frame.window_cursors.push(WindowCursor {
        window_id: DisplayWindowId::new(1),
        x: 8.0,
        y: 8.0,
        width: 4.0,
        height: 24.0,
        style: CursorStyle::Bar(4.0),
        color: cursor_color,
        cursor_fg: Color::BLACK,
        active: true,
        char_cell: None,
    });
    frame
}

fn read_back(h: &Harness) -> Vec<u8> {
    // bytes_per_row must be 256-aligned.
    let unpadded = W * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded = unpadded.div_ceil(align) * align;
    let buf = h.renderer.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: (padded * H) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = h
        .renderer
        .device()
        .create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &h.target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(H),
            },
        },
        wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
    );
    h.renderer.queue().submit(std::iter::once(enc.finish()));
    let slice = buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    h.renderer
        .device()
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(std::time::Duration::from_secs(3)),
        })
        .expect("poll");
    let data = slice
        .get_mapped_range()
        .expect("offscreen frame readback buffer should remain mapped");
    // Un-pad into tight W*H*4.
    let mut out = vec![0u8; (unpadded * H) as usize];
    for row in 0..H {
        let src = (row * padded) as usize;
        let dst = (row * unpadded) as usize;
        out[dst..dst + unpadded as usize].copy_from_slice(&data[src..src + unpadded as usize]);
    }
    out
}

/// One pixel as (r, g, b, a). The target is BGRA, so swizzle on read.
fn px(buf: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * W + x) * 4) as usize;
    [buf[i + 2], buf[i + 1], buf[i], buf[i + 3]]
}

#[test]
fn offscreen_frame_renders_background_and_cursor() {
    let Some(mut h) = try_harness() else {
        eprintln!("SKIP: no GPU adapter");
        return;
    };
    renders_background_and_cursor(&mut h);
}

fn renders_background_and_cursor(h: &mut Harness) {
    let frame = frame_with_cursor(Color::rgb(1.0, 0.0, 0.0));
    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        true,
    );
    let buf = read_back(h);
    // A corner pixel is background (dark blue-ish), definitely not the red cursor.
    let corner = px(&buf, W - 2, H - 2);
    assert!(
        corner[2] > corner[0],
        "corner should be background (blue>red), got {corner:?}"
    );
    // The red bar cursor occupies its slot (x≈8..12, y≈8..31): red-dominant
    // pixels clearly distinct from the background.
    let mut found_red = false;
    for y in 8..31 {
        for x in 8..12 {
            let p = px(&buf, x, y);
            if p[0] > 180 && p[0] > p[1] + 60 && p[0] > p[2] + 60 {
                found_red = true;
            }
        }
    }
    assert!(found_red, "expected the red bar cursor to be drawn");
}

#[test]
fn primary_frame_inline_image_samples_only_its_source_slice() {
    let Some(mut h) = try_harness() else {
        eprintln!("SKIP: no GPU adapter");
        return;
    };
    inline_image_samples_only_its_source_slice(&mut h);
}

fn inline_image_samples_only_its_source_slice(h: &mut Harness) {
    const IMAGE_ID: u32 = 701;
    const IMAGE_WIDTH: u32 = 8;
    const IMAGE_HEIGHT: u32 = 8;
    let mut rgba = Vec::with_capacity((IMAGE_WIDTH * IMAGE_HEIGHT * 4) as usize);
    for y in 0..IMAGE_HEIGHT {
        let pixel = if y < IMAGE_HEIGHT / 2 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 255]
        };
        for _ in 0..IMAGE_WIDTH {
            rgba.extend_from_slice(&pixel);
        }
    }
    upload_test_image(&mut h.renderer, IMAGE_ID, (IMAGE_WIDTH, IMAGE_HEIGHT), rgba);

    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::BLACK;
    let image_face_id = FaceId::new(41);
    let mut image_face = Face::new(image_face_id);
    image_face.background = Color::GREEN;
    image_face.box_type = BoxType::Line;
    image_face.box_color = Some(Color::RED);
    image_face.box_line_width = 1.into();
    frame.faces.insert(image_face_id, image_face);
    frame.rows.push(FrameGlyph::Image {
        window_id: DisplayWindowId::new(1),
        row_role: GlyphRowRole::Text,
        clip_rect: None,
        slot_id: None,
        image_id: ImageId::new(IMAGE_ID),
        source_rect: ImageSourceRect::new(0.0, 0.5, 1.0, 0.5).expect("bottom-half slice"),
        slot_rect: romacs_display_protocol::Rect::new(16.0, 16.0, 32.0, 16.0),
        box_rect: romacs_display_protocol::Rect::new(16.0, 8.0, 32.0, 32.0),
        x: 20.0,
        y: 20.0,
        width: 24.0,
        height: 8.0,
        face_id: image_face_id,
        box_vertical_edges: BoxVerticalEdges::Both,
    });

    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
    );
    let rendered = read_back(h);
    let sampled = px(&rendered, 24, 24);
    assert!(
        sampled[2] > 180 && sampled[2] > sampled[0] + 80,
        "the bottom-half slice must sample blue pixels, got {sampled:?}"
    );
    let horizontal_margin = px(&rendered, 17, 20);
    assert!(
        horizontal_margin[1] > 180 && horizontal_margin[0] < 80,
        "the boxed image face must fill its horizontal margin, got {horizontal_margin:?}"
    );
    let row_above_image = px(&rendered, 24, 12);
    assert!(
        row_above_image[1] > 180 && row_above_image[0] < 80,
        "the boxed image face must fill the complete row-height box slot, got {row_above_image:?}"
    );
}

/// REGRESSION (telega reply icon on dark themes): an image glyph whose face
/// has NO box must still paint that face's background across its GNU box
/// extent.  The image texture covers only its margin-inset content rect;
/// without this fill a masked/transparent image (telega's reply.svg arrow)
/// shows the window background through its slot instead of the face
/// background GNU paints behind the glyph.
#[test]
fn unboxed_image_face_background_fills_the_glyph_box_extent() {
    let Some(mut h) = try_harness() else {
        eprintln!("SKIP: no GPU adapter");
        return;
    };

    const IMAGE_ID: u32 = 702;
    const IMAGE_WIDTH: u32 = 8;
    const IMAGE_HEIGHT: u32 = 8;
    // Opaque red content.
    let rgba = [255, 0, 0, 255].repeat((IMAGE_WIDTH * IMAGE_HEIGHT) as usize);
    upload_test_image(&mut h.renderer, IMAGE_ID, (IMAGE_WIDTH, IMAGE_HEIGHT), rgba);

    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::BLACK;
    let image_face_id = FaceId::new(42);
    let mut image_face = Face::new(image_face_id);
    // A solid background and NO box: the face-background fill has no box
    // pass to lean on, which is exactly the telega reply-icon case.
    image_face.background = Color::GREEN;
    frame.faces.insert(image_face_id, image_face);
    frame.rows.push(FrameGlyph::Image {
        window_id: DisplayWindowId::new(1),
        row_role: GlyphRowRole::Text,
        clip_rect: None,
        slot_id: None,
        image_id: ImageId::new(IMAGE_ID),
        source_rect: ImageSourceRect::FULL,
        slot_rect: romacs_display_protocol::Rect::new(16.0, 16.0, 32.0, 16.0),
        box_rect: romacs_display_protocol::Rect::new(16.0, 8.0, 32.0, 32.0),
        x: 20.0,
        y: 20.0,
        width: 24.0,
        height: 8.0,
        face_id: image_face_id,
        box_vertical_edges: BoxVerticalEdges::Both,
    });

    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
    );
    let rendered = read_back(&h);
    let content = px(&rendered, 24, 24);
    assert!(
        content[0] > 180 && content[1] < 80,
        "the image content rect must sample the red texture, got {content:?}"
    );
    let horizontal_margin = px(&rendered, 17, 20);
    assert!(
        horizontal_margin[1] > 180 && horizontal_margin[0] < 80,
        "the unboxed image face must fill its horizontal margin with its background, got {horizontal_margin:?}"
    );
    let row_above_image = px(&rendered, 24, 12);
    assert!(
        row_above_image[1] > 180 && row_above_image[0] < 80,
        "the unboxed image face must fill the complete row-height box slot, got {row_above_image:?}"
    );
    let corner = px(&rendered, 2, 2);
    assert!(
        corner[0] < 80 && corner[1] < 80 && corner[2] < 80,
        "the face-background fill must stay clipped to the box extent, got {corner:?}"
    );
}

#[test]
fn stale_presentation_is_clipped_at_native_scale_after_surface_growth() {
    let Some(mut h) = try_harness() else {
        eprintln!("SKIP: no GPU adapter");
        return;
    };
    let mut frame = FrameGlyphBuffer::with_size((W / 2) as f32, H as f32);
    frame.presentation_id = PresentationId::new(501);
    frame.background = Color::BLACK;
    frame.set_face_with_font(
        FaceId::new(1),
        Color::WHITE,
        Some(Color::RED),
        "monospace",
        400,
        false,
        14.0,
        0,
        None,
        0,
        None,
        0,
        None,
    );
    let mut frame_b = romacs_display_protocol::FrameGlyphBuilder::new(&mut frame);
    frame_b.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    frame_b.add_stretch(
        (0.0, 0.0, frame_b.slot_row(0.0)),
        ((W / 2) as f32, H as f32),
        Color::RED,
        FaceId::new(1),
        romacs_display_protocol::frame_glyphs::StretchLook::default(),
    );

    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
    );
    let buf = read_back(&h);

    let old_content = px(&buf, W / 4, H / 2);
    assert!(
        old_content[0] > 180 && old_content[1] < 80 && old_content[2] < 80,
        "the stale presentation must remain at its original size: {old_content:?}"
    );
    let newly_exposed_surface = px(&buf, W * 3 / 4, H / 2);
    assert!(
        newly_exposed_surface[0] < 40
            && newly_exposed_surface[1] < 40
            && newly_exposed_surface[2] < 40,
        "new surface area must expose background, not stretched stale pixels: {newly_exposed_surface:?}"
    );
}

#[test]
fn ime_preedit_cjk_background_covers_the_shaped_run() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::rgb(0.10, 0.12, 0.16);
    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
    );
    let base = read_back(&h);

    let preedit = "你好";
    let shaped = h
        .atlas
        .get_or_create_composed_atlas(
            h.renderer.device(),
            h.renderer.queue(),
            preedit,
            FaceId::new(0),
            0.0_f32.to_bits(),
            None,
            SubpixelRequest::Disabled,
        )
        .expect("the GUI test environment must provide a CJK fallback font");
    let shaped_width = shaped.advance_width;
    let fixed_cell_width = preedit.chars().count() as f32 * h.atlas.default_char_width();
    assert!(
        shaped_width > fixed_cell_width + 2.0,
        "the regression needs a wide CJK run: shaped={shaped_width}, fixed={fixed_cell_width}"
    );

    let cursor_x = 8.0;
    let cursor_y = 8.0;
    h.renderer.render_ime_preedit(
        &h.view,
        preedit,
        cursor_x,
        cursor_y,
        24.0,
        &mut h.atlas,
        W,
        H,
    );
    let rendered = read_back(&h);

    // Sample inside the final shaped advance.  The preedit background must
    // cover the complete run; using `chars().count() * default_char_width`
    // leaves this pixel untouched and also places adjacent CJK glyphs on top
    // of one another.
    let tail_x = (cursor_x + 2.0 + shaped_width - 1.0).floor() as u32;
    let sample_y = (cursor_y + 2.0) as u32;
    assert_ne!(
        px(&rendered, tail_x, sample_y),
        px(&base, tail_x, sample_y),
        "the preedit visual must cover its shaped run through x={tail_x}"
    );
}

#[test]
fn negative_box_line_width_paints_an_inset_border() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::BLACK;
    let face_id = FaceId::new(20);
    frame.set_face_with_font(
        face_id,
        Color::WHITE,
        Some(Color::BLACK),
        "monospace",
        700,
        false,
        14.0,
        0,
        None,
        0,
        None,
        0,
        None,
    );
    let face = frame.faces.get_mut(&face_id).unwrap();
    face.attributes |= FaceAttributes::BOX;
    face.box_type = BoxType::Line;
    face.box_color = Some(Color::GREEN);
    face.box_line_width = (-2).into();
    let mut frame_b = romacs_display_protocol::FrameGlyphBuilder::new(&mut frame);
    frame_b.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::TabBar, None);
    frame_b.add_stretch((20.0, 20.0, frame_b.slot_row(20.0)), (40.0, 20.0), Color::BLACK, face_id, romacs_display_protocol::frame_glyphs::StretchLook::default());

    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
    );
    let buf = read_back(&h);
    let top = px(&buf, 40, 20);
    let interior = px(&buf, 40, 25);
    assert!(
        top[1] > 180 && top[1] > top[0] + 80 && top[1] > top[2] + 80,
        "negative line-width must still paint its top box edge, got {top:?}"
    );
    assert!(
        interior[0] < 30 && interior[1] < 30 && interior[2] < 30,
        "inset border must not fill the box interior, got {interior:?}"
    );
}

fn boxed_one_cell_frame() -> FrameGlyphBuffer {
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::BLACK;
    let face_id = FaceId::new(21);
    frame.set_face_with_font(
        face_id,
        Color::WHITE,
        Some(Color::rgb(0.2, 0.2, 0.2)),
        "monospace",
        400,
        false,
        14.0,
        0,
        None,
        0,
        None,
        0,
        None,
    );
    let face = frame.faces.get_mut(&face_id).unwrap();
    face.attributes |= FaceAttributes::BOX;
    face.box_type = BoxType::Line;
    face.box_color = Some(Color::BLACK);
    face.box_line_width = (-4).into();
    let mut frame_b = romacs_display_protocol::FrameGlyphBuilder::new(&mut frame);
    frame_b.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    frame_b.add_char('p', (20.0, 20.0, frame_b.slot_row(20.0)), (8.0, 18.0, 14.0), face_id, romacs_display_protocol::BoxVerticalEdges::Both);
    frame
}

fn boxed_p_is_visible(buf: &[u8]) -> bool {
    (20..28).any(|x| {
        (20..38).any(|y| {
            let pixel = px(buf, x, y);
            pixel[0] > 120 && pixel[1] > 120 && pixel[2] > 120
        })
    })
}

#[test]
fn negative_box_border_does_not_cover_a_one_cell_glyph() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let frame = boxed_one_cell_frame();
    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
    );
    let buf = read_back(&h);
    assert!(
        boxed_p_is_visible(&buf),
        "GNU draws character glyphs over their box; the boxed `p` must remain visible"
    );
}

#[test]
fn child_frame_negative_box_border_does_not_cover_a_one_cell_glyph() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let frame = boxed_one_cell_frame();
    h.renderer.render_frame_content(
        &h.view,
        &frame,
        &mut h.atlas,
        W,
        H,
        0.0,
        0.0,
        false,
        0.0,
        None,
        1.0,
    );
    let buf = read_back(&h);
    assert!(
        boxed_p_is_visible(&buf),
        "child-frame glyphs must be drawn over their boxes like GNU Emacs"
    );
}

fn open_ended_box_frame() -> FrameGlyphBuffer {
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::BLACK;
    let face_id = FaceId::new(22);
    frame.set_face_with_font(
        face_id,
        Color::WHITE,
        Some(Color::BLUE),
        "monospace",
        400,
        false,
        14.0,
        0,
        None,
        0,
        None,
        0,
        None,
    );
    let face = frame.faces.get_mut(&face_id).unwrap();
    face.attributes |= FaceAttributes::BOX;
    face.box_type = BoxType::Line;
    face.box_color = Some(Color::RED);
    face.box_line_width = 2.into();
    let mut frame_b = romacs_display_protocol::FrameGlyphBuilder::new(&mut frame);
    frame_b.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    frame_b.add_stretch((20.0, 20.0, frame_b.slot_row(20.0)), (8.0, 20.0), Color::BLUE, face_id, romacs_display_protocol::frame_glyphs::StretchLook::default());
    frame_b.add_stretch((28.0, 20.0, frame_b.slot_row(20.0)), (40.0, 20.0), Color::BLUE, face_id, romacs_display_protocol::frame_glyphs::StretchLook::default());
    frame.edit_last_glyph(|glyph| if let FrameGlyph::Stretch { box_vertical_edges, .. } = glyph {
        *box_vertical_edges = BoxVerticalEdges::Neither;
    });
    frame
}

fn assert_open_ended_box(buf: &[u8]) {
    let left = px(buf, 20, 30);
    let top = px(buf, 60, 20);
    let right = px(buf, 67, 30);
    assert!(
        left[0] > 180 && left[0] > left[2] + 80,
        "the owned left side must remain red, got {left:?}"
    );
    assert!(
        top[0] > 180 && top[0] > top[2] + 80,
        "the box's top rail must extend across the filler, got {top:?}"
    );
    assert!(
        right[2] > 180 && right[2] > right[0] + 80,
        "the non-owning filler end must stay open over its blue fill, got {right:?}"
    );
}

#[test]
fn primary_frame_sharp_extend_box_has_no_terminal_vertical_edge() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let frame = open_ended_box_frame();
    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
    );
    assert_open_ended_box(&read_back(&h));
}

#[test]
fn child_frame_sharp_extend_box_has_no_terminal_vertical_edge() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let frame = open_ended_box_frame();
    h.renderer.render_frame_content(
        &h.view,
        &frame,
        &mut h.atlas,
        W,
        H,
        0.0,
        0.0,
        false,
        0.0,
        None,
        1.0,
    );
    assert_open_ended_box(&read_back(&h));
}

#[test]
fn cursor_visible_false_suppresses_cursor() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let frame = frame_with_cursor(Color::rgb(1.0, 0.0, 0.0));
    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
    );
    let buf = read_back(&h);
    let mut red = 0;
    for y in 0..H {
        for x in 0..W {
            let p = px(&buf, x, y);
            if p[0] > 180 && p[0] > p[1] + 60 && p[0] > p[2] + 60 {
                red += 1;
            }
        }
    }
    eprintln!("cursor_visible=false red pixels: {}", red);
    assert_eq!(red, 0, "cursor_visible=false must draw no cursor");
}
fn make_tex(r: &WgpuRenderer, label: &str) -> (wgpu::Texture, wgpu::TextureView) {
    make_tex_sized(r, label, W, H)
}

fn make_tex_sized(
    r: &WgpuRenderer,
    label: &str,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let t = r.device().create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let v = t.create_view(&wgpu::TextureViewDescriptor::default());
    (t, v)
}
fn read_tex(r: &WgpuRenderer, t: &wgpu::Texture) -> Vec<u8> {
    let unpadded = W * 4;
    let padded =
        unpadded.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buf = r.device().create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (padded * H) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = r.device().create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: t,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(H),
            },
        },
        wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
    );
    r.queue().submit(std::iter::once(enc.finish()));
    let slice = buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    r.device()
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(std::time::Duration::from_secs(3)),
        })
        .expect("poll");
    let data = slice
        .get_mapped_range()
        .expect("offscreen frame readback buffer should remain mapped");
    let mut out = vec![0u8; (unpadded * H) as usize];
    for row in 0..H {
        let s = (row * padded) as usize;
        let d = (row * unpadded) as usize;
        out[d..d + unpadded as usize].copy_from_slice(&data[s..s + unpadded as usize]);
    }
    out
}
fn pxb(buf: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * W + x) * 4) as usize;
    [buf[i + 2], buf[i + 1], buf[i], buf[i + 3]]
}

// A filled-box cursor over a glyph. The glyph renders as an emergency
// fallback here.
fn filled_box_frame() -> FrameGlyphBuffer {
    use romacs_display_protocol::types::FaceId;
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::rgb(0.10, 0.12, 0.16);
    frame.set_face_with_font(
        FaceId::default(),
        Color::rgb(0.9, 0.9, 0.9),
        None,
        "monospace",
        400,
        false,
        14.0,
        0,
        None,
        0,
        None,
        0,
        None,
    );
    let mut frame_b = romacs_display_protocol::FrameGlyphBuilder::new(&mut frame);
    frame_b.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    frame_b.add_char('A', (20.0, 16.0, frame_b.slot_row(16.0)), (10.0, 18.0, 14.0), FaceId::default(), romacs_display_protocol::BoxVerticalEdges::Both);
    frame.window_cursors.push(WindowCursor {
        window_id: DisplayWindowId::new(1),
        x: 20.0,
        y: 16.0,
        width: 10.0,
        height: 18.0,
        style: CursorStyle::FilledBox,
        color: Color::rgb(1.0, 0.5, 0.0),
        cursor_fg: Color::rgb(0.05, 0.05, 0.05),
        active: true,
        char_cell: Some(romacs_display_protocol::CharCell { x: 20.0, width: 10.0, byte: None }),
    });
    frame
}

//! Pixel regressions for GNU background-only and completed-picture opacity.

#[path = "../support/child_result.rs"]
mod child_result;

use super::*;

use romacs_renderer_wgpu::SnapshotSize;

#[test]
fn native_content_keeps_completed_content_opacity() {
    use romacs_renderer_wgpu::renderer::{NativeContentPlacement, RenderTarget};
    let seed = romacs_renderer_wgpu::gpu_policy::test_gpu::renderer(W, H).expect("GPU required for native content regression");
    for format in [
        wgpu::TextureFormat::Bgra8UnormSrgb,
        wgpu::TextureFormat::Bgra8Unorm,
    ] {
        let renderer = WgpuRenderer::with_device(
            seed.device().clone(),
            seed.queue().clone(),
            W,
            H,
            format,
            1.0,
        );
        let target = renderer.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("native-inset-target"),
            size: wgpu::Extent3d {
                width: W,
                height: H,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let atlas = WgpuGlyphAtlas::new(renderer.device());
        let mut h = Harness {
            renderer,
            target,
            view,
            atlas,
        };
        let surface = mapping_for(&FrameGlyphBuffer::with_size(W as f32, H as f32), W, H)
            .surface();
        let cw = surface.device_width().get();
        let ch = surface.device_height().get();
        let source = h
            .renderer
            .acquire_snapshot(SnapshotSize::new(cw, ch).unwrap())
            .unwrap();
        let mut frame = FrameGlyphBuffer::with_size(cw as f32, ch as f32);
        for background in [Color::GREEN, Color::rgb(0.15, 0.45, 0.75)] {
            frame.background = background;
            h.renderer.render_frame_glyphs(
                source.view(),
                &frame,
                &mut h.atlas,
                mapping_for(&frame, cw, ch),
                false,
            );
            for alpha in [1.0, 0.5, 0.25] {
                let placement =
                    NativeContentPlacement::new(RenderTarget::new(&h.view, surface), &source)
                        .unwrap();
                h.renderer
                    .place_native_content(placement, frame.background, alpha);
                let pixels = read_back(&h);
                let center = px(&pixels, 48, 32);
                let straight = if format.is_srgb() {
                    background.linear_to_srgb()
                } else {
                    background
                };
                for (got, component) in center.iter().zip([straight.r, straight.g, straight.b, 1.0])
                {
                    assert!(
                        got.abs_diff((255.0 * alpha * component).round() as u8) <= 1,
                        "native premultiplied storage {format:?}/{alpha}: {center:?}"
                    );
                }
                assert!(
                    center[..3]
                        .iter()
                        .all(|c| *c <= center[3].saturating_add(1)),
                    "RGB must not exceed alpha"
                );
            }
        }
    }
}

fn picture() -> FrameGlyphBuffer {
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::BLACK;
    frame.background_alpha = 0.5;
    frame.set_face_with_font(
        FaceId::new(0),
        Color::WHITE,
        Some(Color::BLACK),
        "monospace",
        700,
        false,
        18.0,
        0,
        None,
        0,
        None,
        0,
        None,
    );
    let mut frame_b = romacs_display_protocol::FrameGlyphBuilder::new(&mut frame);
    frame_b.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    frame_b.add_char('M', (20.0, 16.0, frame_b.slot_row(16.0)), (16.0, 24.0, 20.0), FaceId::new(0), romacs_display_protocol::BoxVerticalEdges::Both);
    frame
}

fn render(h: &mut Harness, frame: &FrameGlyphBuffer, view: &wgpu::TextureView) {
    h.renderer.render_frame_glyphs(
        view,
        frame,
        &mut h.atlas,
        mapping_for(frame, W, H),
        false,
    );
}

fn opaque_text(buf: &[u8]) -> usize {
    (16..40)
        .flat_map(|y| (20..36).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let p = px(buf, x, y);
            p[0] > 245 && p[1] > 245 && p[2] > 245 && p[3] == 255
        })
        .count()
}

#[test]
fn child_background_alpha_and_frame_opacity_apply_once() {
    let Some(mut h) = try_harness() else {
        eprintln!("SKIP: no GPU adapter");
        return;
    };
    h.renderer.resize(W, H);
    let mut parent = FrameGlyphBuffer::with_size(W as f32, H as f32);
    parent.background_alpha = 0.0;
    let child = picture();
    for radius in [0.0, 8.0] {
        for alpha in [1.0, 0.5] {
            h.renderer.render_frame_glyphs(
                &h.view,
                &parent,
                &mut h.atlas,
                mapping_for(&parent, W, H),
                false,
            );
            h.renderer
                .render_child_frame(
                    &h.view,
                    &child,
                    0.0,
                    0.0,
                    romacs_display_protocol::RootSurfaceRect::new(0.0, 0.0, W as f32, H as f32)
                        .unwrap(),
                    &mut h.atlas,
                    W,
                    H,
                    false,
                    radius,
                    false,
                    0,
                    0.0,
                    0.0,
                    alpha,
                )
                .expect("child picture admitted");
            let pixels = read_back(&h);
            let expected = (128.0_f32 * alpha).round() as u8;
            assert!(
                px(&pixels, 80, 50)[3].abs_diff(expected) <= 1,
                "child background opacity: radius {radius}, alpha {alpha}"
            );
            if alpha == 1.0 {
                assert!(opaque_text(&pixels) > 0);
            }
        }
    }
}

fn draw_popup(h: &mut Harness, child: &FrameGlyphBuffer, radius: f32, alpha: f32) {
    h.renderer
        .render_child_frame(
            &h.view,
            child,
            0.0,
            0.0,
            romacs_display_protocol::RootSurfaceRect::new(0.0, 0.0, W as f32, H as f32).unwrap(),
            &mut h.atlas,
            W,
            H,
            false,
            radius,
            false,
            0,
            0.0,
            0.0,
            alpha,
        )
        .expect("child picture admitted");
}

#[test]
fn colored_uncovered_child_fill_matches_square_and_rounded() {
    let mut h = try_harness().expect("GPU adapter required for opacity regression");
    let mut parent = FrameGlyphBuffer::with_size(W as f32, H as f32);
    parent.background_alpha = 0.0;
    let mut child = parent.clone();
    child.background = Color::GREEN;
    child.background_alpha = 0.5;
    for alpha in [1.0, 0.5] {
        let mut centers = Vec::new();
        for radius in [0.0, 8.0] {
            let view = h.view.clone();
            render(&mut h, &parent, &view);
            draw_popup(&mut h, &child, radius, alpha);
            let pixels = read_back(&h);
            let center = px(&pixels, 48, 32);
            let expected_green = if alpha == 1.0 { 187 } else { 137 };
            assert!(
                center[1].abs_diff(expected_green) <= 1,
                "{radius}/{alpha}: {center:?}"
            );
            assert!(center[3].abs_diff((128.0_f32 * alpha).round() as u8) <= 1);
            if radius > 0.0 {
                assert_eq!(px(&pixels, 0, 0), [0; 4], "rounded corner clips fill");
                let edge = px(&pixels, 4, 0);
                assert!(edge[3] < center[3], "rounded edge retains coverage");
                assert!(edge[1] > 0, "colored antialiased edge is not lost");
            }
            centers.push(center);
        }
        assert_eq!(centers[0], centers[1]);
    }
}

/// Run the test named `exact` in a child test process under a 1 MiB GPU
/// budget. Returns true inside that child, where the caller runs its body.
/// In the parent it requires the child to have run exactly one test and
/// passed: libtest exits successfully when `--exact` matches nothing.
fn in_gpu_budget_child(exact: &str) -> bool {
    if std::env::var("ROMACS_GPU_BUDGET_MB").as_deref() == Ok("1") {
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", exact, "--color", "never"])
        .env_remove("RUST_TEST_NOCAPTURE")
        .env("ROMACS_GPU_BUDGET_MB", "1")
        .output()
        .unwrap();
    child_result::assert_child_success(&out, exact);
    false
}

/// Run in the bounded GPU lane with ROMACS_GPU_BUDGET_MB=1. Real held
/// leases deny the required picture; no opaque substitute is rendered.
#[test]
fn mandatory_child_picture_refusal_is_typed_and_recovers_after_lease_release() {
    // Isolate the budget knob in a child test process: never mutate the
    // environment of other concurrently running GPU tests.
    if !in_gpu_budget_child(
        "opacity_test::mandatory_child_picture_refusal_is_typed_and_recovers_after_lease_release",
    ) {
        return;
    }
    let mut h = try_harness().expect("real GPU adapter required");
    assert_eq!(h.renderer.gpu_budget().limit_bytes().get(), 1_048_576);
    let mut parent = FrameGlyphBuffer::with_size(W as f32, H as f32);
    parent.background = Color::BLUE;
    let mut child = FrameGlyphBuffer::with_size(W as f32, H as f32);
    child.background = Color::GREEN;
    child.background_alpha = 0.5;
    let draw = |h: &mut Harness, child: &FrameGlyphBuffer| {
        h.renderer.render_child_frame(
            &h.view,
            child,
            0.0,
            0.0,
            romacs_display_protocol::RootSurfaceRect::new(0.0, 0.0, W as f32, H as f32).unwrap(),
            &mut h.atlas,
            W,
            H,
            false,
            0.0,
            false,
            0,
            0.0,
            0.0,
            1.0,
        )
    };
    let view = h.view.clone();
    render(&mut h, &parent, &view);
    draw(&mut h, &child).unwrap();
    let normal = read_back(&h);
    let held = h
        .renderer
        .acquire_snapshot(SnapshotSize::new(512, 506).unwrap())
        .unwrap();
    let view = h.view.clone();
    render(&mut h, &parent, &view);
    let before = read_back(&h);
    assert!(
        draw(&mut h, &child).is_err(),
        "mandatory refusal must reach caller"
    );
    assert_eq!(read_back(&h), before);
    child.background_alpha = 1.0;
    draw(&mut h, &child).unwrap(); // positive opaque control needs no picture
    assert_eq!(px(&read_back(&h), 48, 32), [0, 255, 0, 255]);
    drop(held);
    child.background_alpha = 0.5;
    let view = h.view.clone();
    render(&mut h, &parent, &view);
    draw(&mut h, &child).unwrap();
    assert_eq!(read_back(&h), normal);
}

#[test]
fn prepared_child_rejects_a_wrong_size_scratch() {
    use romacs_renderer_wgpu::renderer::{ChildPreparationError, PreparedChildFrame};
    let mut h = try_harness().expect("GPU required for child preparation regression");
    let child = FrameGlyphBuffer::with_size(W as f32, H as f32);
    let size = SnapshotSize::new(W, H).unwrap();
    let picture = h.renderer.acquire_snapshot(size).unwrap();
    let small = h
        .renderer
        .acquire_snapshot(SnapshotSize::new(8, 8).unwrap())
        .unwrap();
    assert_eq!(
        PreparedChildFrame::new(&child, 0.5, size, Some(&small)).err(),
        Some(ChildPreparationError::WrongSize)
    );
    assert!(PreparedChildFrame::new(&child, 0.5, size, Some(&picture)).is_ok());
}

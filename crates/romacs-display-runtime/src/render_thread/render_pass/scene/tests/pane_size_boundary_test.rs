//! Native-size retirement in production order.
use super::super::super::composition_targets::prepare_frame_targets;
use super::*;
use romacs_renderer_wgpu::renderer::{NativeContentPlacement, RenderTarget};

pub(super) fn pane_frame() -> FrameGlyphBuffer {
    let mut root = picture(42, 0, W as f32);
    root.height = H as f32;
    crate::render_thread::place_frame(
        &mut root,
        DisplayFrameId::new(42),
        DisplayFrameId::new(0),
        0.0,
        0.0,
        0,
        0.0,
        Color::BLACK,
        1.0,
    );
    root
}
#[test]
fn wrong_size_required_native_owner_retires_before_child_under_same_pressure() {
    if !in_gpu_budget_child(
        "render_thread::render_pass::scene::tests::pane_size_boundary::wrong_size_required_native_owner_retires_before_child_under_same_pressure",
    ) {
        return;
    }
    let mut renderer = romacs_renderer_wgpu::gpu_policy::test_gpu::renderer(W, H).expect("real GPU required");
    let mut render = GuiFrameRenderState::new(42, renderer.device(), 1.0);
    let mut root = pane_frame();
    root.background_alpha = 0.5;
    render.set_current_frame(Some(root.clone()));
    let old_surface = mapping(&root, 128, H).surface();
    let old = prepare_frame_targets(&mut renderer, &mut render, old_surface)
        .unwrap()
        .native
        .unwrap();
    draw_root(&mut renderer, &mut render, old.view(), &root);
    let old_id = old.id();
    assert_eq!(old.size(), SnapshotSize::new(128, H).unwrap());
    drop(old);
    let child = picture(43, 42, 64.0);
    render.compositor.child_frames.update_frame(child);
    let mut controls = crate::thread_comm::FrameOpacityState::default();
    controls.accept(43, [0.5; 2], 0.0);
    render.apply_frame_opacity(&controls);
    // Held ownership is pressure 989184 plus the renderer's charged stencil
    // 6144: 995328 held + 32768 old + 24576 child exceeds 1048576;
    // 995328 held + two 24576 replacement owners fits, continuously.
    let pressure = renderer
        .acquire_snapshot(SnapshotSize::new(512, 483).unwrap())
        .unwrap();
    let current = render.compositor.current_frame.clone();
    assert!(
        matches!(
            prepare_frame_targets(&mut renderer, &mut render, old_surface),
            Err(super::super::super::surface::FrameRenderFailure::WindowNotReady)
        ),
        "correctly sized required root must not be surrendered to child"
    );
    assert_eq!(render.native_content_src.as_ref().unwrap().id(), old_id);
    let surface = mapping(&root, W, H).surface();
    let targets = prepare_frame_targets(&mut renderer, &mut render, surface)
        .expect("wrong-size native owner must retire BEFORE mandatory child admission");
    assert_eq!(
        targets.native.as_ref().unwrap().size(),
        SnapshotSize::new(W, H).unwrap()
    );
    assert_eq!(
        targets.picture.as_ref().unwrap().size(),
        SnapshotSize::new(W, H).unwrap()
    );
    assert_ne!(
        targets.picture.as_ref().unwrap().id(),
        targets.native.as_ref().unwrap().id()
    );
    assert_eq!(render.compositor.current_frame, current);
    render.child_opacity_src = targets.picture;
    let native = targets.native.unwrap();
    draw_root(&mut renderer, &mut render, native.view(), &root);
    let style = ChildFrameStyle {
        corner_radius: 0.0,
        shadow_enabled: false,
        shadow_layers: 0,
        shadow_offset: 0.0,
        shadow_opacity: 0.0,
    };
    render_frame_content_overlays(
        &mut renderer,
        (W, H),
        &mut render,
        native.view(),
        &root,
        false,
        &style,
    )
    .unwrap();
    let out = target(&renderer);
    let view = out.create_view(&Default::default());
    renderer.place_native_content(
        NativeContentPlacement::new(RenderTarget::new(&view, surface), &native).unwrap(),
        root.background,
        1.0,
    );
    let bg = px(&pixels(&renderer, &out), 48, 40);
    assert!(
        bg[1].abs_diff(bg[3]) <= 2 && (190..=192).contains(&bg[3]),
        "root and required child actually drawn after shrink: {bg:?}"
    );
    render.child_opacity_src = None;
    drop(native);
    let retry = prepare_frame_targets(&mut renderer, &mut render, surface).unwrap();
    assert!(retry.native.is_some() && retry.picture.is_some());
    drop(retry);
    drop(pressure);
}

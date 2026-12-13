use super::startup::{self, InitialWindowSize};
use super::RenderApp;
use crate::render_thread::frame_windows::{FrameLifecycle, GuiFrameNativeWindowState};
use crate::render_thread::state::RenderGpuContext;
use crate::thread_comm::{InputEvent, RenderComms};
use romacs_renderer_wgpu::WgpuRenderer;
use std::sync::Arc;
use winit::event_loop::{ActiveEventLoop, EventLoop};
#[cfg(target_os = "linux")]
use winit::platform::wayland::EventLoopBuilderExtWayland;
use winit::window::Window;

impl RenderApp {
    pub(super) fn init_wgpu(&mut self, event_loop: &dyn ActiveEventLoop, window: Arc<dyn Window>) {
        tracing::info!("Initializing wgpu for render thread");

        let instance_descriptor =
            crate::wgpu_instance_descriptor_with_display(event_loop.owned_display_handle());
        tracing::info!(
            "wgpu requested backends: {:?}",
            instance_descriptor.backends
        );
        let instance = romacs_renderer_wgpu::new_instance(instance_descriptor);

        let surface = match instance.create_surface(window.clone()) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("Failed to create wgpu surface: {:?}", e);
                return;
            }
        };

        let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
        let Some(adapter) = romacs_renderer_wgpu::choose_adapter(adapters, Some(&surface)) else {
            tracing::error!("Failed to find a GPU adapter that supports the native surface");
            return;
        };

        let (device, queue) = match pollster::block_on(
            romacs_renderer_wgpu::request_renderer_device(&adapter, "Romacs Render Thread Device"),
        ) {
            Ok((d, q)) => (d, q),
            Err(e) => {
                tracing::error!("Failed to create wgpu device: {e}");
                return;
            }
        };

        self.install_wgpu(super::gpu_startup::PreparedGpu {
            window,
            instance,
            surface,
            adapter,
            device,
            queue,
        });
    }

    /// A renderer is up on a new device: the models it draws and the
    /// other processes' frames it imports use it from now on.
    fn note_renderer_ready(&mut self) {
        self.note_models_renderer_ready();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.note_external_frames_device_ready();
    }

    /// The renderer and its device are gone (a loss, or the loop's end).
    pub(super) fn note_renderer_lost(&mut self) {
        self.note_models_renderer_lost();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.note_external_frames_device_lost();
    }

    pub(super) fn install_wgpu(&mut self, prepared: super::gpu_startup::PreparedGpu) {
        let super::gpu_startup::PreparedGpu {
            window,
            instance,
            surface,
            adapter,
            device,
            queue,
        } = prepared;
        let adapter_info = adapter.get_info();
        report_adapter(&adapter_info);
        let off = romacs_renderer_wgpu::gpu_policy::disabled_features(
            &device.limits(),
            adapter.get_downlevel_capabilities().flags,
        );
        if !off.is_empty() {
            eprintln!("romacs: gpu lacks what some features need; off: {}", off.join("; "));
        }
        if adapter_info.device_type == wgpu::DeviceType::Cpu {
            eprintln!(
                "romacs: WARNING: software GPU adapter; rendering uses the CPU, not native GPU acceleration (intentional for headless oracles)"
            );
        }
        let backend_profile =
            super::render_quality::RenderBackendProfile::from_device_type(adapter_info.device_type);
        self.comms.tell(crate::thread_comm::Fact::AdapterChosen { software: adapter_info.device_type == wgpu::DeviceType::Cpu });
        let device = Arc::new(device);
        let queue = Arc::new(queue);

        // Device-loss detection (docs/display-engine/SHADER_SURFACES.md): a
        // user shader with an infinite loop can hang the GPU; the driver
        // resets (TDR) and this device is lost. Latch the loss and let
        // handle_about_to_wait rebuild the GPU state. The callback may fire
        // on any thread from inside wgpu's maintain paths. `Destroyed` is an
        // intentional teardown (shutdown or a recovery rebuild), never a
        // loss.
        let lost_flag = self.device_lost.shared_flag();
        device.set_device_lost_callback(move |reason, message| {
            if matches!(reason, wgpu::DeviceLostReason::Destroyed) {
                return;
            }
            tracing::error!(?reason, message, "wgpu device lost");
            lost_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        // Never wgpu's default, which panics on any validation error.
        device.on_uncaptured_error(Arc::new(self.device_lost.uncaptured_errors()));

        crate::paint_host::trace_gpu("installing");
        let phys = window.surface_size();
        let raw_scale_factor = window.scale_factor();
        let effective_scale = self.comms.pixel_policy.effective_scale(raw_scale_factor);

        // The surface as the window has it now, not as it was asked for.
        let (pending_width, pending_height, pending_scale_factor) =
            (phys.width, phys.height, effective_scale);
        let config = configure_surface(&surface, &adapter, &device, phys);
        let format = config.format;

        let renderer = WgpuRenderer::with_device(
            device.clone(),
            queue.clone(),
            pending_width,
            pending_height,
            format,
            pending_scale_factor as f32,
        );

        tracing::info!(
            "wgpu initialized: {}x{}, format: {:?}",
            pending_width,
            pending_height,
            format
        );

        self.gpu = Some(RenderGpuContext {
            instance,
            adapter,
            device: device.clone(),
            queue: queue.clone(),
        });
        let mut renderer = renderer;
        if let Some(max_bytes) = super::state::media_budget_env_limit() {
            renderer.set_media_budget_limit(max_bytes);
        }
        self.renderer = Some(renderer);
        self.note_renderer_ready();

        self.activate_window(
            self.frame_windows.primary_event_frame_id(),
            GuiFrameNativeWindowState {
                window,
                surface: Some(surface),
                surface_backend: adapter_info.backend,
                surface_config: config,
                width: pending_width,
                height: pending_height,
                scale_factor: pending_scale_factor,
            },
            &device,
        );
        self.install_backend_profile(backend_profile);

    }

    /// Install FRAME's native window, tell the evaluator its size, and
    /// give it a glyph atlas on DEVICE.
    fn activate_window(&mut self, frame: u64, native: GuiFrameNativeWindowState, device: &wgpu::Device) {
        let scale_factor = native.scale_factor;
        // Hints may have changed while the GPU was starting, after the
        // window was created; apply the next request regardless.
        self.frame_windows.populate_native(frame, self.comms.pixel_policy, native);
        let Some(state) = self.frame_windows.get_mut(frame) else { return };
        if let FrameLifecycle::Active { native } = &state.lifecycle {
            // Reconcile native resize/scale changes received while adapter or
            // device acquisition was pending, including default-inset windows.
            let (width, height) = native.content_size();
            let (width, height) =
                super::state::emacs_pixels_from_window_size(width, height, native.scale_factor);
            self.comms.send_input(InputEvent::WindowResize {
                width,
                height,
                scale_factor: native.scale_factor,
                emacs_frame_id: state.render.emacs_frame_id,
            });
        }
        state.render.populate_glyph_atlas(device, scale_factor);
    }

    /// The bootstrap surface is already attached to the new device.
    fn rebuild_surfaces(&mut self) -> Result<(), String> {
        let primary = self.frame_windows.primary_event_frame_id();
        let windows: Vec<_> = self.frame_windows.windows.values()
            .filter(|ws| ws.render.emacs_frame_id != primary)
            .filter_map(|ws| Some((ws.render.emacs_frame_id, ws.window()?.clone()))).collect();
        for (frame, window) in windows {
            let gpu = self.gpu.as_ref().ok_or("missing GPU")?;
            let device = Arc::clone(&gpu.device);
            match native_window_on(gpu, self.comms.pixel_policy, window) {
                Ok(native) => self.activate_window(frame, native, &device),
                Err(error) => {
                    tracing::error!("Failed to rebuild surface for frame {frame}: {error}");
                    self.send_window_close(frame);
                    self.retire_window(frame);
                }
            }
        }
        Ok(())
    }

    /// Each pending root gets one independent surface on the shared device.
    pub(super) fn realize_pending(&mut self, event_loop: &dyn ActiveEventLoop) {
        let pending: Vec<_> = self.frame_windows.windows.values()
            .filter(|ws| !ws.lifecycle.is_active()).map(|ws| ws.render.emacs_frame_id).collect();
        for frame in pending {
            self.realize_window(event_loop, frame);
        }
    }

    fn realize_window(&mut self, event_loop: &dyn ActiveEventLoop, frame: u64) {
        let Some(gpu) = self.gpu.as_ref() else { return };
        let Some(FrameLifecycle::Pending { width, height, title, .. }) =
            self.frame_windows.get(frame).map(|ws| &ws.lifecycle)
        else {
            return;
        };
        let attrs = super::lifecycle::primary_window_attributes(
            self.comms.pixel_policy,
            event_loop,
            title,
            (*width, *height),
            false,
        );
        let device = Arc::clone(&gpu.device);
        let made = event_loop
            .create_window(attrs)
            .map_err(|error| error.to_string())
            .and_then(|window| native_window_on(gpu, self.comms.pixel_policy, Arc::from(window)));
        match made {
            Ok(native) => {
                #[cfg(target_os = "macos")]
                self.apply_option_key_policy(native.window.as_ref());
                self.window_icon.apply(native.window.as_ref(), &event_loop.owned_display_handle());
                tracing::info!("Created window for frame 0x{frame:x} on the running GPU");
                self.activate_window(frame, native, &device);
            }
            Err(error) => {
                self.failed_window(frame, &error);
            }
        }
    }

    /// Wake the evaluator even during a read. No user asked to close
    /// the editor, even when the previous window has just been hidden.
    pub(super) fn failed_window(&mut self, frame: u64, error: &str) {
        tracing::error!("Failed to create window for frame 0x{frame:x}: {error}");
        self.frame_windows.reject_ready(frame, &format!("Native window/surface creation failed for frame {frame}: {error}"));
        self.retire_window(frame);
        self.comms.send_input(crate::thread_comm::InputEvent::WindowFailed { emacs_frame_id: frame });
    }

    /// Rebuild the entire GPU stack after the wgpu device was lost (a user
    /// shader hang / TDR, or a simulated loss via
    /// `AssetCommand::DebugSimulateDeviceLoss`).
    ///
    /// Everything renderer-owned (pipelines and the image/video/
    /// shader-surface caches) dies with the old device and is recreated
    /// empty; each window's committed `current_frame` is CPU data and is
    /// kept, so the next redraw re-renders the same scene (media quads stay
    /// blank for a moment while the native video system reopens its retained
    /// GPU-independent recovery manifests; other media is re-resolved after
    /// `Fact::DisplayReset`.
    pub(super) fn recover_from_device_loss(&mut self, event_loop: &dyn ActiveEventLoop) -> bool {
        tracing::error!(
            "wgpu device lost — rebuilding GPU state and asking the evaluator to re-resolve media"
        );

        // Renderer first: pipelines and every media cache (image, video,
        // shader surfaces) hold old-device
        // objects.
        self.renderer = None;
        self.note_renderer_lost();

        // Per-window GPU-resident compositor state. `current_frame` (CPU
        // glyph data) is deliberately kept.
        self.frame_windows.clear_gpu_resident_state();

        // Destroy every old swapchain/native association before replacement creation.
        // Keep the windows and their CPU/input state, not their old surfaces.
        self.frame_windows.retire_native_surfaces();

        // Old instance/adapter/device/queue handles can now be released.
        self.gpu = None;

        let Some(primary_window) = self
            .frame_windows
            .primary_window()
            .and_then(|window_state| window_state.window())
            .cloned()
        else {
            tracing::error!("device-loss recovery: no active primary window, cannot rebuild wgpu");
            return false;
        };

        // New instance/adapter/device/queue + primary surface + renderer;
        // also re-registers the device-lost callback and repopulates the
        // primary glyph atlas (cleared above). populate_native is
        // replace-safe: it re-keys the same winit window id, and the
        // window's IME/mouse state lives beside its lifecycle.
        self.init_wgpu(event_loop, primary_window);

        if self.gpu.is_none() {
            // The driver may still be resetting. Leave the latch set so the
            // next event-loop pass retries; no explicit wake, so this cannot
            // busy-spin.
            tracing::error!(
                "device-loss recovery: wgpu re-initialization failed; will retry on the next wake"
            );
            self.device_lost.mark_lost_now();
            return false;
        }

        if let Err(error) = self.rebuild_surfaces() {
            tracing::error!("device-loss recovery: {error}");
            self.device_lost.mark_lost_now();
            return false;
        }
        // Everything re-renders from the kept CPU frames on the next pass.
        self.frame_windows.mark_top_level_dirty();
        self.frame_windows
            .for_each_top_level_window(|window_state| window_state.request_redraw());

        // Tell the evaluator: declarative surfaces re-create on the
        // next redisplay walk, video memo IDs remain stable for the restored
        // native sessions, images are re-uploaded, and a
        // full redisplay is forced.
        self.comms.tell(crate::thread_comm::Fact::DisplayReset);
        true
    }
}

/// WINDOW with a surface on GPU, its scale taken through PIXELS.
fn native_window_on(
    gpu: &RenderGpuContext,
    pixels: super::PixelPolicy,
    window: Arc<dyn Window>,
) -> Result<GuiFrameNativeWindowState, String> {
    super::frame_windows::NativeTextInputPolicy::for_gui_frame().apply_to_window(window.as_ref());
    let surface = gpu.instance.create_surface(window.clone()).map_err(|error| error.to_string())?;
    let phys = window.surface_size();
    let config =
        configure_surface(&surface, &gpu.adapter, &gpu.device, phys);
    Ok(GuiFrameNativeWindowState {
        scale_factor: pixels.effective_scale(window.scale_factor()),
        window,
        surface: Some(surface),
        surface_backend: gpu.adapter.get_info().backend,
        surface_config: config,
        width: phys.width,
        height: phys.height,
    })
}

/// SURFACE configured on DEVICE for USAGE at the window's physical SIZE:
/// an sRGB format when it offers one, the pacing's present mode and the
/// composite mode `composite_alpha_mode' picks.
fn configure_surface(
    surface: &wgpu::Surface<'static>,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    size: winit::dpi::PhysicalSize<u32>,
) -> wgpu::SurfaceConfiguration {
    let caps = surface.get_capabilities(adapter);
    let format = caps.formats.iter().copied().find(|f| f.is_srgb()).unwrap_or(caps.formats[0]);
    let config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        color_space: wgpu::SurfaceColorSpace::Auto,
        width: size.width,
        height: size.height,
        present_mode: crate::presentation::pacing::present_mode(&caps.present_modes),
        alpha_mode: composite_alpha_mode(&caps.alpha_modes, adapter.get_info().backend),
        view_formats: vec![],
        desired_maximum_frame_latency: crate::presentation::pacing::MAXIMUM_FRAME_LATENCY,
    };
    surface.configure(device, &config);
    romacs_renderer_wgpu::diagnostics::surface_fingerprint(adapter, surface, &config);
    config
}

/// Whether the compositor blends a surface of BACKEND composed in MODE as
/// the pre-multiplied colour the renderer writes. Metal offers no
/// `PreMultiplied`: its `PostMultiplied` is a `CAMetalLayer` that is not
/// opaque, whose contents Core Animation always blends as pre-multiplied.
/// Elsewhere `PostMultiplied` means straight alpha, which the renderer
/// does not write.
pub(super) fn blends_premultiplied(backend: wgpu::Backend, mode: wgpu::CompositeAlphaMode) -> bool {
    match mode {
        wgpu::CompositeAlphaMode::PreMultiplied => true,
        wgpu::CompositeAlphaMode::PostMultiplied => backend == wgpu::Backend::Metal,
        _ => false,
    }
}

/// A surface of BACKEND's composite mode, of its MODES: one that blends
/// pre-multiplied colour, which `alpha' and `alpha-background' need, else
/// the first, opaque in effect.
pub(super) fn composite_alpha_mode(modes: &[wgpu::CompositeAlphaMode], backend: wgpu::Backend) -> wgpu::CompositeAlphaMode {
    let blending = [wgpu::CompositeAlphaMode::PreMultiplied, wgpu::CompositeAlphaMode::PostMultiplied]
        .into_iter()
        .find(|mode| modes.contains(mode) && blends_premultiplied(backend, *mode));
    blending.unwrap_or_else(|| {
        eprintln!("romacs: surface composites {modes:?}, not pre-multiplied alpha; frame transparency renders opaque");
        modes[0]
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn build_render_event_loop(display: &super::DisplaySelection) -> Result<EventLoop, String> {
    use std::os::unix::net::UnixStream;
    use winit::platform::x11::EventLoopBuilderExtX11;

    let Some(socket) = display.wayland_socket() else {
        return EventLoop::builder().with_x11().build().map_err(|error| {
            format!("Cannot open X11 display {}: {error}", display.name().to_string_lossy())
        });
    };
    let stream = UnixStream::connect(socket).map_err(|error| {
        format!(
            "Cannot connect to Wayland socket {}: {error}",
            socket.display()
        )
    })?;
    build_render_event_loop_wayland_stream(stream, socket)
}

/// macOS's event loop, on AppKit: a regular application, in the Dock and
/// frontmost, even when started from a terminal and not from a bundle, with
/// winit's application menu (About, Services, Hide, Quit).
#[cfg(target_os = "macos")]
pub(crate) fn build_render_event_loop(_display: &super::DisplaySelection) -> Result<EventLoop, String> {
    use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
    let mut builder = EventLoop::builder();
    builder.with_activation_policy(ActivationPolicy::Regular).with_default_menu(true);
    builder.build().map_err(|error| format!("Cannot open the macOS window server: {error}"))
}

/// The caller retains an owned socket duplicate for cancellation of the actual
/// synchronous registry waits. Native construction remains on the caller.
#[cfg(target_os = "linux")]
pub(crate) fn build_render_event_loop_wayland_stream(
    stream: std::os::unix::net::UnixStream,
    socket: &std::path::Path,
) -> Result<EventLoop, String> {
    use winit::platform::wayland::WaylandConnection;
    let connection = WaylandConnection::from_socket(stream).map_err(|error| {
        format!(
            "Cannot initialize Wayland socket {}: {error}",
            socket.display()
        )
    })?;
    let mut builder = EventLoop::builder();
    builder.with_wayland_connection(connection);
    builder
        .build()
        .map_err(|error| format!("Cannot open Wayland socket {}: {error}", socket.display()))
}

/// Run the render loop on the current OS thread, opening its first window
/// at SIZE. Product GUI startup uses this path so winit ownership stays on
/// the process main thread; evaluator-to-render traffic must wake it via
/// EventLoopProxy.
pub(crate) fn run_render_loop_current_thread(
    event_loop: EventLoop,
    comms: RenderComms,
    size: InitialWindowSize,
    title: String,
    end: super::SessionEnd,
) -> ! {
    tracing::info!("Render thread entering winit event loop");
    let exit_input = comms.input_tx.clone();
    let interrupt = comms.input_interrupt.clone();
    let end: super::SessionEnd = Box::new(move |result| {
        // Notify Emacs that the render thread is exiting so it can shut down gracefully.
        // This handles cases like Wayland connection loss (ExitFailure(1)) where the
        // window disappears without an explicit close request.
        tracing::info!("Render thread exiting, sending WindowClose to Emacs");
        if let Some(hook) = interrupt { hook.window_closed(); }
        let _ = exit_input.send(InputEvent::WindowClose { emacs_frame_id: 0 });
        end(result)
    });
    startup::run(event_loop, RenderApp::new(comms, size.width, size.height, title), end)
}

fn report_adapter(adapter_info: &wgpu::AdapterInfo) {
    eprintln!(
            "romacs: gpu {} backend={:?} type={:?} driver={} driver_info={}",
            adapter_info.name,
            adapter_info.backend,
            adapter_info.device_type,
            adapter_info.driver,
            adapter_info.driver_info
        );
    tracing::info!(
            "wgpu adapter: {} (vendor={:04x}, device={:04x}, type={:?}, backend={:?})",
            adapter_info.name,
            adapter_info.vendor,
            adapter_info.device,
            adapter_info.device_type,
            adapter_info.backend
        );
}

#[cfg(test)]
mod composite_alpha_tests {
    use super::*;
    use wgpu::Backend::{Metal, Vulkan};
    use wgpu::CompositeAlphaMode::{Inherit, Opaque, PostMultiplied, PreMultiplied};

    #[test]
    fn metal_blends_its_post_multiplied_layer_as_pre_multiplied() {
        assert_eq!(composite_alpha_mode(&[Opaque, PostMultiplied], Metal), PostMultiplied);
        assert!(blends_premultiplied(Metal, PostMultiplied));
    }

    #[test]
    fn elsewhere_only_pre_multiplied_blends() {
        assert_eq!(composite_alpha_mode(&[Opaque, PreMultiplied, PostMultiplied], Vulkan), PreMultiplied);
        assert_eq!(composite_alpha_mode(&[Inherit, PostMultiplied], Vulkan), Inherit);
        assert!(!blends_premultiplied(Vulkan, PostMultiplied));
        assert!(!blends_premultiplied(Metal, Opaque));
    }
}

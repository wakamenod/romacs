//! One import thread's work: each paint copied into its producer's texture
//! on the renderer's device and delivered to its surface binding.

#[cfg(target_os = "linux")]
use std::os::fd::AsFd;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::Duration;

use romacs_browser_proto::frame::{Paint, PopupPaint};
use romacs_browser_proto::shm::{ShmPopup, ShmView};
use romacs_record::surface::{DmabufPaint, PixelFormat, ShmPaint};
use romacs_renderer_wgpu::renderer::external_surfaces;

use super::popup::{self, Popup, ViewIn};
use super::reader::Event;
use super::regions::Regions;
use super::shared::PageTexture;
#[cfg(target_os = "macos")]
use super::staging::Staging;
#[cfg(test)]
use super::shared::lock;
use super::{Ack, Binding, Gpu, Key, Shared, StreamId, ack_of, count};

/// Longest the import thread waits for the GPU to finish one paint.
pub(super) const COPY_WAIT: Duration = Duration::from_secs(1);

/// Why a paint was not delivered.
enum Refusal {
    /// Given up before the GPU was handed its pixels: acked, and the
    /// stream goes on.
    Dropped(String),
    /// The GPU did not finish with what it was handed in time and may
    /// still be reading the peer's buffer: no ack, and the stream ends,
    /// so the peer never writes over memory in use.
    Unfinished(String),
    /// A rectangle of a view this side holds no texture of that size
    /// for: acked, and the helper asked for the whole view.
    Whole(String),
}

impl From<String> for Refusal {
    fn from(error: String) -> Self { Refusal::Dropped(error) }
}

impl Refusal {
    fn text(self) -> String {
        match self {
            Refusal::Dropped(error) | Refusal::Unfinished(error) | Refusal::Whole(error) => error,
        }
    }
}

/// A DMA-BUF a paint names, whichever class carried it: SIZE pixels of
/// FOURCC with MODIFIER, each plane's (offset, stride) beside its
/// descriptor in FDS.
#[cfg_attr(target_os = "macos", expect(dead_code, reason = "only Linux imports a DMA-BUF's planes; macOS paints in shared memory"))]
struct Buffer<'a> {
    size: (u32, u32),
    fourcc: u32,
    modifier: u64,
    planes: Vec<(u64, u32)>,
    fds: &'a [OwnedFd],
}

impl<'a> Buffer<'a> {
    fn browser(paint: &Paint, fds: &'a [OwnedFd]) -> Self {
        let planes = paint.planes.iter().map(|plane| (plane.offset, plane.stride)).collect();
        Self { size: (paint.width, paint.height), fourcc: paint.format, modifier: paint.modifier, planes, fds }
    }

    fn surface(paint: &DmabufPaint, fds: &'a [OwnedFd]) -> Self {
        let planes = paint.planes.iter().map(|plane| (plane.offset, plane.stride)).collect();
        Self { size: (paint.width, paint.height), fourcc: paint.fourcc, modifier: paint.modifier, planes, fds }
    }

    #[cfg(target_os = "linux")]
    fn format(&self) -> Result<wgpu::TextureFormat, String> {
        romacs_dmabuf::texture_format(self.fourcc).ok_or_else(|| format!("DRM format {:#010x}", self.fourcc))
    }

    /// No DMA-BUF is imported off Linux.
    #[cfg(target_os = "macos")]
    fn format(&self) -> Result<wgpu::TextureFormat, String> {
        Err(format!("DRM format {:#010x}: DMA-BUFs are imported on Linux only", self.fourcc))
    }
}

/// The texture format of a shared-memory picture's pixels.
fn shm_format(format: PixelFormat) -> wgpu::TextureFormat {
    match format {
        PixelFormat::Rgba8Srgb => wgpu::TextureFormat::Rgba8UnormSrgb,
        PixelFormat::Bgra8Srgb => wgpu::TextureFormat::Bgra8UnormSrgb,
        PixelFormat::Rgba8Unorm => wgpu::TextureFormat::Rgba8Unorm,
        PixelFormat::Bgra8Unorm => wgpu::TextureFormat::Bgra8Unorm,
    }
}

/// Whether TEXTURE is SIZE (width, height) in FORMAT.
fn fits(texture: &wgpu::Texture, (width, height): (u32, u32), format: wgpu::TextureFormat) -> bool {
    (texture.width(), texture.height(), texture.format()) == (width, height, format)
}

/// The import thread's own state: its stream, and the regions its peer
/// mapped.
pub(super) struct Importer<W> {
    stream: StreamId,
    shared: Arc<Shared>,
    wake: W,
    regions: Regions,
    #[cfg(target_os = "macos")]
    staging: Staging,
}

impl<W: Fn()> Importer<W> {
    pub fn new(stream: StreamId, shared: Arc<Shared>, wake: W) -> Self {
        Self { stream, shared, wake, regions: Regions::default(), #[cfg(target_os = "macos")] staging: Staging::default() }
    }

    fn key(&self, producer: u64) -> Key { Key { stream: self.stream, producer } }

    /// Do what EVENT asks; the ack it gets, when it is a paint.
    ///
    /// # Errors
    /// The GPU did not finish with a `surface-frames` paint's buffer in
    /// time ([`Refusal::Unfinished`]): the paint is not acked, and the
    /// stream must end.
    pub fn handle(&mut self, event: Event) -> Result<Option<Ack>, String> {
        let result = match &event {
            Event::Paint(paint, fds) => self.paint(self.key(paint.page), &Buffer::browser(paint, fds)),
            Event::Popup(popup, fds) => self.popup(popup, fds),
            Event::Shm(paint) => self.shm(paint),
            Event::ShmView(view) => self.shm_view(view),
            Event::ShmPopup(popup) => self.shm_popup(popup),
            Event::Dmabuf(paint, fds) => self.paint(self.key(paint.producer), &Buffer::surface(paint, fds)),
            Event::Invalid(_, error) => Err(Refusal::Dropped(error.clone())),
            Event::Hide(_) | Event::Map(..) | Event::Unmap(_) => {
                self.note(event);
                return Ok(None);
            }
        };
        // A browser paint the GPU did not finish is dropped and acked, as
        // ever: the helper paints no more once its one frame socket closes.
        let browser = matches!(event, Event::Paint(..) | Event::Popup(..) | Event::ShmView(_) | Event::ShmPopup(_));
        let whole = matches!(result, Err(Refusal::Whole(_)));
        let result = match result {
            Err(Refusal::Unfinished(error)) if !browser => return Err(error),
            Err(refusal) => Err(refusal.text()),
            Ok(delivered) => Ok(delivered),
        };
        let ack = match ack_of(&event) {
            Some(Ack::Browser(page, seq)) if whole => Some(Ack::Whole(page, seq)),
            ack => ack,
        };
        match ack {
            Some(Ack::Browser(producer, seq) | Ack::Surface(producer, seq) | Ack::Whole(producer, seq)) => count(producer, seq, result),
            None => tracing::warn!(error = ?result.err(), "external frame record refused"),
        }
        Ok(ack)
    }

    /// Do what EVENT, which is no paint, asks.
    fn note(&mut self, event: Event) {
        let result = match event {
            Event::Hide(page) => self.hide(page).map(drop).map_err(Refusal::text),
            Event::Map(map, fd) => self.regions.map(map, &fd),
            Event::Unmap(region) => self.regions.unmap(region).then_some(()).ok_or_else(|| format!("region {region} is not mapped")),
            _ => Ok(()),
        };
        if let Err(error) = result {
            tracing::warn!(stream = self.stream.0, %error, "external frame record not applied");
        }
    }

    /// Where KEY's paint of SIZE goes: its binding and the device; `None`
    /// for a producer with no surface binding, or no device.
    ///
    /// # Errors
    /// The size cannot be a texture.
    fn target(&self, key: Key, (width, height): (u32, u32)) -> Result<Option<(Binding, Gpu)>, String> {
        let (Some(binding), Some(gpu)) = (self.shared.binding(key), self.shared.gpu()) else {
            return Ok(None);
        };
        let edge = gpu.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > edge || height > edge {
            return Err(format!("a {width}x{height} paint"));
        }
        Ok(Some((binding, gpu)))
    }

    /// Copy BUFFER into KEY's texture, or into the base under its popup
    /// and draw the popup over it again; and deliver it to KEY's current
    /// surface binding. `Ok(true)` when delivered, `Ok(false)` when KEY
    /// has no surface binding, there is no device, or the binding changed
    /// before delivery; `Err` when the import failed.
    fn paint(&mut self, key: Key, buffer: &Buffer<'_>) -> Result<bool, Refusal> {
        let Some((binding, gpu)) = self.target(key, buffer.size)? else { return Ok(false) };
        let format = buffer.format()?;
        let (texture, fresh, mut popup) = match self.shared.kept(key, binding, gpu.generation) {
            Some(kept) if fits(&kept.texture, buffer.size, format) => (kept.texture, false, kept.popup),
            // A new size keeps the popup over it, on a base of that size.
            kept => (external_surfaces::texture(&gpu.device, buffer.size, format), true, kept.and_then(|kept| kept.popup)),
        };
        #[cfg(test)]
        let start = std::time::Instant::now();
        match popup.as_mut() {
            None => copy(&gpu, buffer, &texture)?,
            Some(popup) => {
                if !fits(&popup.base, buffer.size, format) {
                    popup.base = popup::base_for(&gpu, &texture);
                }
                copy(&gpu, buffer, &popup.base)?;
                popup::compose(&gpu, &texture, popup, ViewIn::Base)?;
            }
        }
        #[cfg(test)]
        lock(&self.shared.copies).push(start.elapsed());
        Ok(self.deliver(key, PageTexture { binding, texture, generation: gpu.generation, popup }, fresh))
    }

    /// Copy POPUP, a paint of its page's popup widget with its planes in
    /// FDS, and draw it over the page's view; as [`Importer::paint`] says.
    /// A page whose view was never copied draws no popup.
    fn popup(&mut self, popup: &PopupPaint, fds: &[OwnedFd]) -> Result<bool, Refusal> {
        let (key, buffer) = (self.key(popup.paint.page), Buffer::browser(&popup.paint, fds));
        let Some((binding, gpu)) = self.target(key, buffer.size)? else { return Ok(false) };
        let format = buffer.format()?;
        let Some(mut kept) = self.shared.kept(key, binding, gpu.generation) else { return Ok(false) };
        let shown = kept.popup.take();
        let texture = popup_texture(&gpu, shown.as_ref(), buffer.size, format);
        copy(&gpu, &buffer, &texture)?;
        show_popup(&gpu, &mut kept, shown, texture, (popup.x, popup.y))?;
        Ok(self.deliver(key, kept, false))
    }

    /// PAGE's popup closed: copy the view under it back. Whether a page
    /// with a popup shown was delivered.
    fn hide(&mut self, page: u64) -> Result<bool, Refusal> {
        let key = self.key(page);
        let (Some(binding), Some(gpu)) = (self.shared.binding(key), self.shared.gpu()) else { return Ok(false) };
        let Some(mut kept) = self.shared.kept(key, binding, gpu.generation) else { return Ok(false) };
        let Some(shown) = kept.popup.take() else { return Ok(false) };
        popup::restore(&gpu, &kept.texture, &shown.base)?;
        Ok(self.deliver(key, kept, false))
    }

    /// Upload PAINT's pixels, copied out of its region, into its
    /// producer's texture, as [`Importer::paint`] says, and wait until
    /// the upload is done: a surface no window shows submits nothing else
    /// that would, and its uploads' staging would pile up unbounded.
    fn shm(&mut self, paint: &ShmPaint) -> Result<bool, Refusal> {
        let (key, size, format) = (self.key(paint.producer), (paint.width, paint.height), shm_format(paint.format));
        let Some((binding, gpu)) = self.target(key, size)? else { return Ok(false) };
        let span = paint.span().map_err(|error| error.to_string())?;
        let region = self.regions.get(paint.region).ok_or_else(|| format!("region {} is not mapped", paint.region))?;
        let pixels = region.copy(span).map_err(|error| error.to_string())?;
        let (texture, fresh) = match self.shared.kept(key, binding, gpu.generation) {
            Some(kept) if fits(&kept.texture, size, format) => (kept.texture, false),
            _ => (external_surfaces::texture(&gpu.device, size, format), true),
        };
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(paint.stride), rows_per_image: Some(paint.height) };
        let extent = wgpu::Extent3d { width: paint.width, height: paint.height, depth_or_array_layers: 1 };
        gpu.queue.write_texture(texture.as_image_copy(), &pixels, layout, extent);
        wait(&gpu, gpu.queue.submit([]))?;
        Ok(self.deliver(key, PageTexture { binding, texture, generation: gpu.generation, popup: None }, fresh))
    }

    /// Upload VIEW, a rectangle of a page's view, into the texture its
    /// page keeps, or into the base under its popup and draw the popup over
    /// it again, as [`Importer::shm`] says. A page that keeps no view of
    /// VIEW's size takes only a whole view, or its first band
    /// ([`ShmView::begins`]), for a new texture; a rectangle of it is
    /// [`Refusal::Whole`].
    fn shm_view(&mut self, view: &ShmView) -> Result<bool, Refusal> {
        let (paint, format) = (&view.paint, shm_format(view.paint.format));
        let key = self.key(paint.producer);
        let Some((binding, gpu)) = self.target(key, view.view)? else { return Ok(false) };
        if !view.inside() {
            return Err(Refusal::Dropped(format!("a {}x{} rectangle at {},{} of a {:?} view", paint.width, paint.height, view.x, view.y, view.view)));
        }
        let (texture, fresh, mut popup) = match self.shared.kept(key, binding, gpu.generation) {
            Some(kept) if fits(&kept.texture, view.view, format) => (kept.texture, false, kept.popup),
            _ if !view.begins() => return Err(Refusal::Whole(format!("a rectangle of a {:?} view not held", view.view))),
            kept => (external_surfaces::texture(&gpu.device, view.view, format), true, kept.and_then(|kept| kept.popup)),
        };
        match popup.as_mut() {
            None => self.upload(&gpu, &texture, (view.x, view.y), paint)?,
            Some(popup) => {
                if !fits(&popup.base, view.view, format) {
                    popup.base = popup::base_for(&gpu, &texture);
                }
                self.upload(&gpu, &popup.base, (view.x, view.y), paint)?;
                popup::compose(&gpu, &texture, popup, ViewIn::Base)?;
            }
        }
        wait(&gpu, gpu.queue.submit([]))?;
        #[cfg(target_os = "macos")]
        romacs_browser_proto::trace::note(&format!("import {} {}x{}", paint.producer, paint.width, paint.height));
        Ok(self.deliver(key, PageTexture { binding, texture, generation: gpu.generation, popup }, fresh))
    }

    /// Upload POPUP, a page's popup widget whole, and draw it over the
    /// page's view, as [`Importer::popup`] says.
    fn shm_popup(&mut self, popup: &ShmPopup) -> Result<bool, Refusal> {
        let (paint, format) = (&popup.paint, shm_format(popup.paint.format));
        let (key, size) = (self.key(paint.producer), (paint.width, paint.height));
        let Some((binding, gpu)) = self.target(key, size)? else { return Ok(false) };
        let Some(mut kept) = self.shared.kept(key, binding, gpu.generation) else { return Ok(false) };
        let shown = kept.popup.take();
        let texture = popup_texture(&gpu, shown.as_ref(), size, format);
        self.upload(&gpu, &texture, (0, 0), paint)?;
        show_popup(&gpu, &mut kept, shown, texture, (popup.x, popup.y))?;
        wait(&gpu, gpu.queue.submit([]))?;
        Ok(self.deliver(key, kept, false))
    }

    /// Copy PAINT's pixels out of its region into TEXTURE at ORIGIN; a
    /// submission after it carries it out. On macOS through the kept
    /// staging buffer, row by row ([`Staging`]).
    #[cfg(target_os = "macos")]
    fn upload(&mut self, gpu: &Gpu, texture: &wgpu::Texture, origin: (u32, u32), paint: &ShmPaint) -> Result<(), String> {
        let span = paint.span().map_err(|error| error.to_string())?;
        let region = self.regions.get(paint.region).ok_or_else(|| format!("region {} is not mapped", paint.region))?;
        self.staging.upload(gpu, region, span, paint, texture, origin)
    }

    /// Elsewhere as [`Importer::shm`] uploads: the pixels copied out,
    /// then written to TEXTURE at ORIGIN.
    #[cfg(not(target_os = "macos"))]
    fn upload(&mut self, gpu: &Gpu, texture: &wgpu::Texture, (x, y): (u32, u32), paint: &ShmPaint) -> Result<(), String> {
        let span = paint.span().map_err(|error| error.to_string())?;
        let region = self.regions.get(paint.region).ok_or_else(|| format!("region {} is not mapped", paint.region))?;
        let pixels = region.copy(span).map_err(|error| error.to_string())?;
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(paint.stride), rows_per_image: Some(paint.height) };
        let extent = wgpu::Extent3d { width: paint.width, height: paint.height, depth_or_array_layers: 1 };
        let target = wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d { x, y, z: 0 }, aspect: wgpu::TextureAspect::All };
        gpu.queue.write_texture(target, &pixels, layout, extent);
        Ok(())
    }

    /// Deliver KEPT as KEY's texture and wake the render thread, when KEY
    /// is still bound as it was copied for.
    fn deliver(&self, key: Key, kept: PageTexture, fresh: bool) -> bool {
        let delivered = self.shared.deliver(key, kept, fresh);
        if delivered {
            (self.wake)();
        }
        delivered
    }
}

/// The texture a popup of SIZE in FORMAT is copied into: the one SHOWN
/// has, when it fits, else a new one.
fn popup_texture(gpu: &Gpu, shown: Option<&Popup>, size: (u32, u32), format: wgpu::TextureFormat) -> wgpu::Texture {
    match shown.map(|shown| &shown.texture) {
        Some(texture) if fits(texture, size, format) => texture.clone(),
        _ => external_surfaces::texture(&gpu.device, size, format),
    }
}

/// Draw TEXTURE, a popup's new paint, at ORIGIN over KEPT's view, keeping
/// the base the popup SHOWN before it had, or the view as it is.
fn show_popup(gpu: &Gpu, kept: &mut PageTexture, shown: Option<Popup>, texture: wgpu::Texture, origin: (i32, i32)) -> Result<(), String> {
    let (layer, view) = match shown {
        Some(shown) => (Popup { texture, origin, base: shown.base }, ViewIn::Base),
        None => (Popup { texture, origin, base: popup::base_for(gpu, &kept.texture) }, ViewIn::Page),
    };
    popup::compose(gpu, &kept.texture, &layer, view)?;
    kept.popup = Some(layer);
    Ok(())
}

/// Copy BUFFER into TEXTURE on GPU and wait until it is done.
#[cfg(target_os = "linux")]
fn copy(gpu: &Gpu, buffer: &Buffer<'_>, texture: &wgpu::Texture) -> Result<(), Refusal> {
    let planes: Vec<_> = buffer.planes.iter().zip(buffer.fds).map(|(&(offset, stride), fd)| romacs_dmabuf::Plane { fd: fd.as_fd(), offset, stride }).collect();
    let (width, height) = buffer.size;
    let dmabuf = romacs_dmabuf::Dmabuf { width, height, fourcc: buffer.fourcc, modifier: buffer.modifier, planes: &planes };
    let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
    let copied = romacs_dmabuf::copy_into(&gpu.device, &gpu.queue, &dmabuf, texture);
    if let Some(error) = pollster::block_on(scope.pop()) {
        return Err(Refusal::Dropped(format!("the copy was refused: {error}")));
    }
    wait(gpu, copied?)
}

/// No DMA-BUF is copied off Linux ([`Buffer::format`]
/// refuses each first).
#[cfg(target_os = "macos")]
fn copy(_gpu: &Gpu, _buffer: &Buffer<'_>, _texture: &wgpu::Texture) -> Result<(), Refusal> {
    Err(Refusal::Dropped("DMA-BUFs are imported on Linux only".to_owned()))
}

/// Wait until SUBMISSION on GPU is done.
///
/// # Errors
/// [`Refusal::Unfinished`] when it is not done within [`COPY_WAIT`].
fn wait(gpu: &Gpu, submission: wgpu::SubmissionIndex) -> Result<(), Refusal> {
    let wait = wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(COPY_WAIT) };
    gpu.device.poll(wait).map(drop).map_err(|error| Refusal::Unfinished(format!("waiting for the GPU: {error}")))
}

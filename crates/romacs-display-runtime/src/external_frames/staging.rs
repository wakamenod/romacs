//! macOS: shared-memory pictures on their way to a texture, each row
//! copied from the peer's region into a buffer the GPU copies from, which
//! the import thread keeps for the next picture. `write_texture` would
//! copy the picture into a fresh staging buffer each time, and the
//! picture would first have to be copied out whole. The picture's span is
//! checked against the region, and its size against the device, before
//! any buffer is made: a peer's numbers may claim anything.

use std::sync::mpsc;

use romacs_record::surface::{PIXEL_BYTES, ShmPaint};
use romacs_record::{RegionReader, Span};

use super::Gpu;

/// The import thread's upload buffer, on the device of its generation.
#[derive(Default)]
pub(super) struct Staging {
    kept: Option<(wgpu::Buffer, u64)>,
    /// One row on its way: the buffer's mapping is written, never read,
    /// so a row crosses this first, where the cache keeps it.
    row: Vec<u8>,
}

impl Staging {
    /// Copy PAINT's pixels, SPAN of REGION, into TEXTURE at ORIGIN, and
    /// submit the copy; a wait on a later submission waits for it too.
    ///
    /// # Errors
    /// The picture lies outside REGION, is larger than a buffer the
    /// device makes, or the buffer would not map.
    pub fn upload(&mut self, gpu: &Gpu, region: &RegionReader, span: Span, paint: &ShmPaint, texture: &wgpu::Texture, (x, y): (u32, u32)) -> Result<(), String> {
        let row = u64::from(paint.width) * u64::from(PIXEL_BYTES);
        let padded = row.next_multiple_of(u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT));
        let size = padded * u64::from(paint.height);
        check(span, region.len(), size, gpu.device.limits().max_buffer_size)?;
        let buffer = self.buffer(gpu, size);
        let slice = buffer.slice(..size);
        map(gpu, &slice)?;
        let (row_len, padded_len) = (usize::try_from(row).map_err(|e| e.to_string())?, usize::try_from(padded).map_err(|e| e.to_string())?);
        self.row.resize(row_len, 0);
        let copied = slice.get_mapped_range_mut().map_err(|error| format!("the upload buffer's range: {error}")).and_then(|mut view| {
            (0..u64::from(paint.height)).zip((0..).step_by(padded_len)).try_for_each(|(line, start)| {
                let source = Span { offset: paint.offset + line * u64::from(paint.stride), len: row };
                region.copy_into(source, &mut self.row).map_err(|error| error.to_string())?;
                view.slice(start..start + row_len).copy_from_slice(&self.row);
                Ok(())
            })
        });
        buffer.unmap();
        copied?;
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Romacs shared-memory upload") });
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(u32::try_from(padded).map_err(|error| error.to_string())?), rows_per_image: Some(paint.height) };
        let target = wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d { x, y, z: 0 }, aspect: wgpu::TextureAspect::All };
        let extent = wgpu::Extent3d { width: paint.width, height: paint.height, depth_or_array_layers: 1 };
        encoder.copy_buffer_to_texture(wgpu::TexelCopyBufferInfo { buffer: &buffer, layout }, target, extent);
        gpu.queue.submit([encoder.finish()]);
        Ok(())
    }

    /// A buffer of at least SIZE bytes on GPU's device: the kept one, when
    /// it is, else a new one kept in its place.
    fn buffer(&mut self, gpu: &Gpu, size: u64) -> wgpu::Buffer {
        if let Some((buffer, generation)) = &self.kept
            && *generation == gpu.generation
            && buffer.size() >= size
        {
            return buffer.clone();
        }
        let usage = wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC;
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor { label: Some("Romacs shared-memory staging"), size, usage, mapped_at_creation: false });
        self.kept = Some((buffer.clone(), gpu.generation));
        buffer
    }
}

/// Whether a picture SPAN of a region LEN bytes long, SIZE bytes once its
/// rows are padded, may be staged in a buffer of at most MAX bytes.
fn check(span: Span, len: usize, size: u64, max: u64) -> Result<(), String> {
    let end = span.offset.checked_add(span.len);
    if end.is_none_or(|end| end > len as u64) {
        return Err(format!("a picture of {} bytes at {} past a region of {len}", span.len, span.offset));
    }
    if size > max {
        return Err(format!("a picture of {size} staged bytes, more than the device's {max}"));
    }
    Ok(())
}

/// Map SLICE for writing, waiting for the device: the last upload from it
/// was waited for, so the map is ready at once.
fn map(gpu: &Gpu, slice: &wgpu::BufferSlice<'_>) -> Result<(), String> {
    let (sender, receiver) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Write, move |result| {
        let _ = sender.send(result);
    });
    let wait = wgpu::PollType::Wait { submission_index: None, timeout: Some(super::importer::COPY_WAIT) };
    gpu.device.poll(wait).map_err(|error| format!("mapping the upload buffer: {error}"))?;
    match receiver.try_recv() {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(format!("mapping the upload buffer: {error}")),
        Err(_) => Err("the upload buffer did not map in time".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::{Span, check};

    #[test]
    fn a_picture_is_checked_before_a_buffer_is_made() {
        assert!(check(Span { offset: 0, len: 64 }, 64, 64, 1024).is_ok());
        assert!(check(Span { offset: 8, len: 64 }, 64, 64, 1024).is_err(), "past the region");
        assert!(check(Span { offset: u64::MAX, len: 2 }, 64, 64, 1024).is_err(), "an offset that overflows");
        assert!(check(Span { offset: 0, len: 64 }, 64, 2048, 1024).is_err(), "larger than the device's buffers");
    }
}

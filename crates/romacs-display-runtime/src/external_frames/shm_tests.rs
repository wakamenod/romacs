//! The `surface-frames` class over a socketpair: a peer maps a sealed
//! region (a memfd; on macOS a shared memory object) and paints from it.
//! Each test says `skipped:` without a GPU.

use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "linux")]
use romacs_dmabuf::testing::{read_back, verdict};
use romacs_record::surface::{self, PixelFormat, RegionMap, SURFACE_CLASS, ShmPaint, surface_class};
use romacs_record::{Decoder, Hello, RegionWriter, Span};
use romacs_renderer_wgpu::gpu_policy::test_gpu;

use super::{Gpu, Key, Shared, StreamId, run};

fn gpu() -> Option<Gpu> {
    let Some((device, queue)) = test_gpu::renderer_device("Romacs Surface Frames Test") else {
        println!("skipped: no GPU");
        return None;
    };
    Some(Gpu { device, queue, generation: 1 })
}

/// A peer of the `surface-frames` class: its socket, and a region of
/// 64 KiB it mapped as region 1.
struct Peer {
    socket: UnixStream,
    decoder: Decoder,
    region: RegionWriter,
    seq: u64,
}

impl Peer {
    fn send(&mut self, kind: u16, payload: &[u8], fds: &[BorrowedFd<'_>]) {
        self.seq += 1;
        let mut bytes = Vec::new();
        romacs_record::record::encode(self.seq, SURFACE_CLASS, kind, payload, &mut bytes);
        romacs_record::channel::send_all(&self.socket, &bytes, fds).expect("sent");
    }

    /// Paint SIZE pixels of PIXEL as PRODUCER in FORMAT from region 1,
    /// SHIFT bytes past where the pixels were put: its seq.
    fn paint(&mut self, producer: u64, (width, height): (u32, u32), format: PixelFormat, pixel: [u8; 4], shift: u64) -> u64 {
        let pixels: Vec<u8> = (0..width * height).flat_map(|_| pixel).collect();
        let Span { offset, .. } = self.region.put(&pixels).expect("room in the region");
        let paint = ShmPaint { producer, seq: self.seq + 1, region: 1, offset: offset + shift, width, height, stride: width * 4, format };
        self.send(surface::SHM_PAINT, &paint.encode(), &[]);
        self.region.release(Span { offset, len: pixels.len() as u64 }).expect("released");
        paint.seq
    }

    /// The next ack: (producer, seq).
    fn ack(&mut self) -> (u64, u64) {
        loop {
            if let Some(record) = self.decoder.pop().expect("a record") {
                if Hello::read(&record).is_ok() {
                    continue;
                }
                assert_eq!((record.class, record.kind), (SURFACE_CLASS, surface::ACK));
                return surface::read_ack(&record.payload).expect("an ack");
            }
            let mut buffer = [0u8; 256];
            let count = romacs_record::channel::receive(&self.socket, &mut buffer, &mut Vec::new()).expect("read");
            assert!(count > 0, "the import thread hung up");
            self.decoder.push(&buffer[..count]);
        }
    }
}

/// An import thread for stream ID on SHARED, and its peer, which has
/// said hello and mapped its region.
fn connect(id: StreamId, shared: &Arc<Shared>) -> Peer { connect_as(id, shared, vec![surface_class()]) }

/// As [`connect`], the peer speaking CLASSES.
fn connect_as(id: StreamId, shared: &Arc<Shared>, classes: Vec<romacs_record::ClassRange>) -> Peer {
    let (ours, theirs) = UnixStream::pair().expect("a socketpair");
    ours.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
    let thread_shared = Arc::clone(shared);
    std::thread::spawn(move || run(id, &theirs, thread_shared, || {}));
    let mut hello = Vec::new();
    Hello { epoch: 0, pid: 1, classes }.record().encode_into(&mut hello);
    romacs_record::channel::send_all(&ours, &hello, &[]).expect("hello");
    let mut peer = Peer { socket: ours, decoder: Decoder::default(), region: RegionWriter::create(64 << 10).expect("a region"), seq: 0 };
    let map = RegionMap { region: 1, size: 64 << 10 }.encode();
    let fd = peer.region.fd().try_clone_to_owned().expect("dup");
    peer.send(surface::REGION_MAP, &map, &[fd.as_fd()]);
    peer
}

fn producer(stream: StreamId, producer: u64) -> Key { Key { stream, producer } }

#[test]
fn a_bound_producers_picture_lands_in_its_surface_and_is_acked() {
    let Some(gpu) = gpu() else { return };
    let (device, queue) = (gpu.device.clone(), gpu.queue.clone());
    let shared = Arc::new(Shared::default());
    shared.set_gpu(Some(gpu));
    let stream = shared.new_stream();
    shared.bind(producer(stream, 1), 40);
    let mut peer = connect(stream, &shared);
    let seq = peer.paint(1, (4, 2), PixelFormat::Bgra8Srgb, [0x30, 0x60, 0x90, 0xff], 0);
    assert_eq!(peer.ack(), (1, seq));
    let installs = shared.take_mail().installs;
    assert_eq!(installs.len(), 1);
    let texture = &installs[0].texture;
    assert_eq!((installs[0].surface, texture.width(), texture.height(), texture.format()), (40, 4, 2, wgpu::TextureFormat::Bgra8UnormSrgb));
    assert!(verdict("shared memory", [0x30, 0x60, 0x90, 0xff], &read_back(&device, &queue, texture).expect("read back")));

    let seq = peer.paint(1, (4, 2), PixelFormat::Bgra8Srgb, [1, 2, 3, 0xff], 0);
    assert_eq!(peer.ack(), (1, seq));
    let mail = shared.take_mail();
    assert!(mail.installs.is_empty() && mail.painted.contains(&40), "the same size is written in place");
    assert!(verdict("written again", [1, 2, 3, 0xff], &read_back(&device, &queue, texture).expect("read back")));
}

#[test]
fn a_rebound_producer_paints_the_replacement_after_the_old_surface_is_freed() {
    let Some(gpu) = gpu() else { return };
    let shared = Arc::new(Shared::default());
    shared.set_gpu(Some(gpu));
    let stream = shared.new_stream();
    let key = producer(stream, 1);
    let mut peer = connect(stream, &shared);
    let paint = |peer: &mut Peer, surface| {
        let seq = peer.paint(1, (4, 2), PixelFormat::Rgba8Unorm, [1, 2, 3, 0xff], 0);
        assert_eq!(peer.ack(), (1, seq));
        let installs = shared.take_mail().installs;
        assert_eq!(installs.len(), 1);
        assert_eq!((installs[0].surface, installs[0].epoch), (surface, shared.binding(key).unwrap().epoch));
    };
    shared.bind(key, 40);
    paint(&mut peer, 40);
    shared.bind(key, 42);
    shared.unbind_surface(40);
    paint(&mut peer, 42);
}

#[test]
fn a_new_size_or_format_makes_a_new_texture() {
    let Some(gpu) = gpu() else { return };
    let shared = Arc::new(Shared::default());
    shared.set_gpu(Some(gpu));
    let stream = shared.new_stream();
    shared.bind(producer(stream, 1), 40);
    let mut peer = connect(stream, &shared);
    let installed = |peer: &mut Peer, size, format| {
        let seq = peer.paint(1, size, format, [9, 9, 9, 0xff], 0);
        assert_eq!(peer.ack(), (1, seq));
        shared.take_mail().installs.into_iter().map(|install| (install.texture.width(), install.texture.format())).collect::<Vec<_>>()
    };
    assert_eq!(installed(&mut peer, (4, 2), PixelFormat::Rgba8Unorm), [(4, wgpu::TextureFormat::Rgba8Unorm)]);
    assert_eq!(installed(&mut peer, (8, 2), PixelFormat::Rgba8Unorm), [(8, wgpu::TextureFormat::Rgba8Unorm)]);
    assert_eq!(installed(&mut peer, (8, 2), PixelFormat::Bgra8Unorm), [(8, wgpu::TextureFormat::Bgra8Unorm)]);
    assert_eq!(installed(&mut peer, (8, 2), PixelFormat::Bgra8Unorm), []);
}

/// A paint is acked whatever becomes of it: unbound, out of its region,
/// in a region never mapped, or of a format no one knows.
#[test]
fn every_paint_is_acked_even_when_dropped() {
    let Some(gpu) = gpu() else { return };
    let shared = Arc::new(Shared::default());
    shared.set_gpu(Some(gpu));
    let stream = shared.new_stream();
    let mut peer = connect(stream, &shared);
    let seq = peer.paint(1, (4, 2), PixelFormat::Rgba8Srgb, [1, 1, 1, 1], 0);
    assert_eq!(peer.ack(), (1, seq), "unbound");
    shared.bind(producer(stream, 1), 40);
    let seq = peer.paint(1, (4, 2), PixelFormat::Rgba8Srgb, [1, 1, 1, 1], 64 << 10);
    assert_eq!(peer.ack(), (1, seq), "past the region's end");
    let unmapped = ShmPaint { producer: 1, seq: 77, region: 9, offset: 0, width: 1, height: 1, stride: 4, format: PixelFormat::Rgba8Srgb };
    peer.send(surface::SHM_PAINT, &unmapped.encode(), &[]);
    assert_eq!(peer.ack(), (1, 77), "a region never mapped");
    let mut unknown = unmapped.encode();
    unknown[44..48].copy_from_slice(&9u32.to_le_bytes());
    peer.send(surface::SHM_PAINT, &unknown, &[]);
    assert_eq!(peer.ack(), (1, 77), "an unknown format");
    peer.send(surface::REGION_UNMAP, &surface::region_unmap(1), &[]);
    let seq = peer.paint(1, (4, 2), PixelFormat::Rgba8Srgb, [1, 1, 1, 1], 0);
    assert_eq!(peer.ack(), (1, seq), "a region since unmapped");
    assert!(shared.take_mail().installs.is_empty(), "nothing was installed");
}

/// Two streams whose peers both paint producer 1, bound to different
/// surfaces: each picture lands in its own.
#[test]
fn two_streams_with_the_same_producer_never_collide() {
    let Some(gpu) = gpu() else { return };
    let (device, queue) = (gpu.device.clone(), gpu.queue.clone());
    let shared = Arc::new(Shared::default());
    shared.set_gpu(Some(gpu));
    let (one, two) = (shared.new_stream(), shared.new_stream());
    shared.bind(producer(one, 1), 40);
    shared.bind(producer(two, 1), 41);
    let (mut first, mut second) = (connect(one, &shared), connect(two, &shared));
    let seq = first.paint(1, (4, 2), PixelFormat::Rgba8Unorm, [10, 20, 30, 0xff], 0);
    assert_eq!(first.ack(), (1, seq));
    let seq = second.paint(1, (4, 2), PixelFormat::Rgba8Unorm, [40, 50, 60, 0xff], 0);
    assert_eq!(second.ack(), (1, seq));
    let mut installs = shared.take_mail().installs;
    installs.sort_by_key(|install| install.surface);
    assert_eq!(installs.iter().map(|install| (install.key, install.surface)).collect::<Vec<_>>(), [(producer(one, 1), 40), (producer(two, 1), 41)]);
    assert!(verdict("stream one", [10, 20, 30, 0xff], &read_back(&device, &queue, &installs[0].texture).expect("read back")));
    assert!(verdict("stream two", [40, 50, 60, 0xff], &read_back(&device, &queue, &installs[1].texture).expect("read back")));
}

/// A region a peer could still shrink is refused: reading it would kill
/// the reader. Its paints are dropped, and acked. Linux's memfd.
#[cfg(target_os = "linux")]
#[test]
fn an_unsealed_region_is_refused() {
    let Some(gpu) = gpu() else { return };
    let shared = Arc::new(Shared::default());
    shared.set_gpu(Some(gpu));
    let stream = shared.new_stream();
    shared.bind(producer(stream, 1), 40);
    let mut peer = connect(stream, &shared);
    let fd = rustix::fs::memfd_create(c"unsealed", rustix::fs::MemfdFlags::CLOEXEC).expect("a memfd");
    std::fs::File::from(fd.try_clone().expect("dup")).set_len(4096).expect("sized");
    peer.send(surface::REGION_MAP, &RegionMap { region: 2, size: 4096 }.encode(), &[fd.as_fd()]);
    let paint = ShmPaint { producer: 1, seq: 5, region: 2, offset: 0, width: 1, height: 1, stride: 4, format: PixelFormat::Rgba8Srgb };
    peer.send(surface::SHM_PAINT, &paint.encode(), &[]);
    assert_eq!(peer.ack(), (1, 5));
    assert!(shared.take_mail().installs.is_empty());
}

/// The browser's view in shared memory: a whole view makes its texture, a
/// rectangle lands in it, and a rectangle of a view not held is dropped
/// with the whole view asked for ahead of its ack; a whole view in bands
/// makes its texture with the first and fills it with the rest.
#[test]
fn a_view_rectangle_lands_in_place_and_one_not_held_asks_for_the_whole() {
    use romacs_browser_proto::shm::{ShmView, read_whole};
    use romacs_browser_proto::{FRAME_CLASS, frame, frame_class};
    let Some(gpu) = gpu() else { return };
    let (device, queue) = (gpu.device.clone(), gpu.queue.clone());
    let shared = Arc::new(Shared::default());
    shared.set_gpu(Some(gpu));
    let stream = shared.new_stream();
    shared.bind(producer(stream, 3), 40);
    let mut peer = connect_as(stream, &shared, vec![surface_class(), frame_class()]);
    let send_view = |peer: &mut Peer, (x, y, width, height): (u32, u32, u32, u32), (view, starts): ((u32, u32), bool), pixel: [u8; 4]| {
        let pixels: Vec<u8> = (0..width * height).flat_map(|_| pixel).collect();
        let Span { offset, .. } = peer.region.put(&pixels).expect("room");
        let paint = ShmPaint { producer: 3, seq: peer.seq + 1, region: 1, offset, width, height, stride: width * 4, format: PixelFormat::Bgra8Srgb };
        peer.seq += 1;
        let mut bytes = Vec::new();
        romacs_record::record::encode(peer.seq, FRAME_CLASS, frame::SHM_VIEW, &ShmView { x, y, view, starts, paint }.encode(), &mut bytes);
        romacs_record::channel::send_all(&peer.socket, &bytes, &[]).expect("sent");
        peer.region.release(Span { offset, len: pixels.len() as u64 }).expect("released");
        paint.seq
    };
    // The next record from the import thread, the hello passed over.
    let next = |peer: &mut Peer| loop {
        if let Some(record) = peer.decoder.pop().expect("a record") {
            if Hello::read(&record).is_err() {
                return record;
            }
            continue;
        }
        let mut buffer = [0u8; 256];
        let count = romacs_record::channel::receive(&peer.socket, &mut buffer, &mut Vec::new()).expect("read");
        assert!(count > 0, "the import thread hung up");
        peer.decoder.push(&buffer[..count]);
    };
    let acked = |record: romacs_record::Record| (record.kind == frame::ACK).then(|| frame::read_ack(&record.payload).expect("an ack"));
    let seq = send_view(&mut peer, (0, 0, 4, 2), ((4, 2), false), [10, 20, 30, 0xff]);
    assert_eq!(acked(next(&mut peer)), Some((3, seq)));
    let texture = shared.take_mail().installs.pop().expect("installed").texture;
    let seq = send_view(&mut peer, (2, 1, 2, 1), ((4, 2), false), [90, 80, 70, 0xff]);
    assert_eq!(acked(next(&mut peer)), Some((3, seq)));
    let pixels = read_back(&device, &queue, &texture).expect("read back");
    let (row, at) = (4 * 4, |x: usize, y: usize| y * 16 + x * 4);
    assert_eq!(pixels.len(), row * 2);
    assert!(verdict("outside the rectangle", [10, 20, 30, 0xff], &pixels[..at(2, 1)]));
    assert!(verdict("the rectangle", [90, 80, 70, 0xff], &pixels[at(2, 1)..]));
    let seq = send_view(&mut peer, (0, 0, 2, 2), ((8, 2), false), [1, 1, 1, 0xff]);
    let whole = next(&mut peer);
    assert_eq!((whole.class, whole.kind, read_whole(&whole.payload)), (FRAME_CLASS, frame::WHOLE, Ok(3)));
    assert_eq!(acked(next(&mut peer)), Some((3, seq)), "acked after the ask");
    let seq = send_view(&mut peer, (0, 0, 4, 2), ((4, 4), true), [5, 6, 7, 0xff]);
    assert_eq!(acked(next(&mut peer)), Some((3, seq)), "the first band of a new view is taken");
    let seq = send_view(&mut peer, (0, 2, 4, 2), ((4, 4), false), [8, 9, 10, 0xff]);
    assert_eq!(acked(next(&mut peer)), Some((3, seq)));
    let texture = shared.take_mail().installs.pop().expect("installed").texture;
    let pixels = read_back(&device, &queue, &texture).expect("read back");
    assert!(verdict("the first band", [5, 6, 7, 0xff], &pixels[..row * 2]));
    assert!(verdict("the second band", [8, 9, 10, 0xff], &pixels[row * 2..]));
}

/// TEXTURE's pixels, read back on DEVICE (`romacs_dmabuf::testing`'s, which
/// is Linux's alone).
#[cfg(target_os = "macos")]
fn read_back(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) -> Result<Vec<u8>, String> {
    let (width, height) = (texture.width(), texture.height());
    let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: u64::from(row * height), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(height) };
    encoder.copy_texture_to_buffer(texture.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buffer, layout }, texture.size());
    let submission = queue.submit([encoder.finish()]);
    buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: None }).map_err(|e| e.to_string())?;
    let mapped = buffer.slice(..).get_mapped_range().map_err(|e| e.to_string())?;
    Ok(mapped.chunks(row as usize).flat_map(|line| &line[..width as usize * 4]).copied().collect())
}

/// Whether every pixel of PIXELS is EXPECTED, as `romacs_dmabuf::testing`
/// says it.
#[cfg(target_os = "macos")]
fn verdict(what: &str, expected: [u8; 4], pixels: &[u8]) -> bool {
    let wrong = pixels.chunks(4).position(|pixel| pixel != expected);
    println!("{what}: {wrong:?} of {} pixels differs from {expected:?}", pixels.len() / 4);
    !pixels.is_empty() && wrong.is_none()
}

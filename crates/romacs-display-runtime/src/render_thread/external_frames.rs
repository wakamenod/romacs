//! The render thread's side of other processes' pictures
//! (`crate::external_frames`): it starts an import thread on each stream
//! the session attaches, as the attach arrives, ends a stream's thread as
//! it is detached or attached again, unbinds what a freed surface showed,
//! hands the threads each new device, and installs the textures they
//! leave. The session binds a producer itself, at once
//! (`PaintSender::bind_external_surface`): a paint a page makes as soon as
//! it is shown finds its binding.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use crate::external_frames::{Binding, Gpu, Install, Shared, StreamId};
use romacs_display_protocol::SurfaceStreamEnd;

use super::RenderApp;

/// The streams and their import threads, as the render thread holds them.
pub(crate) struct ExternalFrames {
    shared: Arc<Shared>,
    /// Streams attached before the event loop's waker was known, for the
    /// first command drain that knows it to start.
    pending: HashMap<StreamId, UnixStream>,
    /// The event loop's waker, which an import thread calls after each
    /// copy; known from the first command drain of the running loop.
    waker: Option<winit::event_loop::EventLoopProxy>,
    /// The socket each running thread reads, to end it by, beside the
    /// serial its start was given.
    reading: HashMap<StreamId, (u64, UnixStream)>,
    /// The serial of the last thread started.
    serial: u64,
    /// Which device the renderer has: one more for each it made.
    generation: u64,
}

impl ExternalFrames {
    /// Pictures of the producers SHARED binds, the session's sender
    /// binding them.
    pub(super) fn new(shared: Arc<Shared>) -> Self {
        Self { shared, pending: HashMap::new(), waker: None, reading: HashMap::new(), serial: 0, generation: 0 }
    }

    /// End stream ID's thread, by shutting its socket, and forget a
    /// socket of it still waiting to start.
    fn end(&mut self, id: StreamId) {
        if let Some((_, old)) = self.reading.remove(&id) {
            let _ = old.shutdown(std::net::Shutdown::Both);
        }
        self.pending.remove(&id);
    }

    /// Forget the sockets of the threads that ENDED, each by its stream
    /// and serial: not a later thread's on the same stream. The streams
    /// whose own thread ended, and how: a thread ended by a detach, a new
    /// attach or the exit was forgotten already.
    fn forget_ended(&mut self, ended: &[(StreamId, u64, SurfaceStreamEnd)]) -> Vec<(StreamId, SurfaceStreamEnd)> {
        let mut gone = vec![];
        for &(id, serial, end) in ended {
            if self.reading.get(&id).is_some_and(|(running, _)| *running == serial) {
                self.reading.remove(&id);
                gone.push((id, end));
            }
        }
        gone
    }
}

impl RenderApp {
    /// Stream ID's socket: a new import thread reads it from now on (from
    /// the loop's first command drain, before the loop runs), and the
    /// thread of a socket it replaces ends.
    pub(super) fn handle_external_frames_attach(&mut self, id: StreamId, stream: UnixStream) {
        self.external_frames.end(id);
        // Nothing the last peer's thread still copies is installed.
        self.external_frames.shared.renew(id);
        match self.external_frames.waker.clone() {
            Some(waker) => self.start_external_frames(id, stream, waker),
            None => { self.external_frames.pending.insert(id, stream); }
        }
    }

    /// Stream ID is detached: its thread ends. The session's sender has
    /// already dropped its bindings (`Shared::close_stream`).
    pub(super) fn handle_external_frames_detach(&mut self, id: StreamId) { self.external_frames.end(id); }

    /// The running event loop's WAKER, as a command drain begins: streams
    /// attached before it was known are read from now on.
    pub(super) fn note_external_frames_waker(&mut self, waker: &winit::event_loop::EventLoopProxy) {
        if self.external_frames.waker.is_none() {
            self.external_frames.waker = Some(waker.clone());
        }
        for (id, stream) in std::mem::take(&mut self.external_frames.pending) {
            self.start_external_frames(id, stream, waker.clone());
        }
    }

    /// SURFACE is freed: what it showed is unbound, and the renderer lets
    /// it go; the windows showing it redraw (`redraw_written_surfaces`).
    pub(super) fn free_external_surface(&mut self, surface: u32) {
        self.external_frames.shared.unbind_surface(surface);
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.free_surface(surface);
        }
    }

    /// The renderer has a new device: the import threads copy on it, and
    /// the session learns what it can import.
    pub(super) fn note_external_frames_device_ready(&mut self) {
        let Some(gpu) = self.gpu.as_ref() else { return };
        let frames = &mut self.external_frames;
        frames.generation += 1;
        let (device, queue) = ((*gpu.device).clone(), (*gpu.queue).clone());
        #[cfg(target_os = "linux")]
        let display = romacs_dmabuf::display(&device).map(|display| (display.render_node, display.formats));
        // macOS: render node 0 and no format: the helper paints in
        // shared memory, which any device uploads.
        #[cfg(target_os = "macos")]
        let display = Some((0, Vec::new()));
        frames.shared.set_gpu(Some(Gpu { device, queue, generation: frames.generation }));
        self.comms.tell(crate::thread_comm::Fact::BrowserDisplay(display));
    }

    /// The device is lost: the import threads drop their textures and ack
    /// paints without copying until a new one is ready.
    pub(super) fn note_external_frames_device_lost(&mut self) {
        self.external_frames.shared.set_gpu(None);
        self.comms.tell(crate::thread_comm::Fact::BrowserDisplay(None));
    }

    /// Install the textures the import threads made for current bindings
    /// on this device, and tell the renderer which surfaces they painted:
    /// the windows showing them redraw (`redraw_written_surfaces`).
    pub(super) fn service_external_frames(&mut self) {
        let mail = self.external_frames.shared.take_mail();
        // A stream Lisp detached is not heard, though its detach is still queued.
        let ended = self.external_frames.forget_ended(&mail.ended);
        for (id, reason) in ended.into_iter().filter(|(id, _)| self.external_frames.shared.is_open(*id)) {
            self.comms.send_input(crate::thread_comm::InputEvent::SurfaceStreamEnded { stream_id: id.0, reason });
        }
        let installs = self.current_installs(mail.installs);
        let Some(renderer) = self.renderer.as_mut() else { return };
        for install in installs {
            if let Err(error) = renderer.install_external_surface(install.surface, install.texture) {
                tracing::warn!(surface = install.surface, %error, "external surface not installed");
            }
        }
        for surface in mail.painted {
            renderer.external_surface_written(surface);
        }
    }

    /// Of INSTALLS, those made on the renderer's device for a binding that
    /// is still current: one for a producer unbound or rebound, or of a
    /// stream attached again or detached since its copy began, is dropped,
    /// its texture with it.
    fn current_installs(&self, installs: Vec<Install>) -> Vec<Install> {
        let (shared, generation) = (&self.external_frames.shared, self.external_frames.generation);
        installs
            .into_iter()
            .filter(|install| install.generation == generation && shared.is_current(install.key, Binding { surface: install.surface, epoch: install.epoch }))
            .collect()
    }

    /// The render thread is exiting: every import thread's socket is shut,
    /// which ends it, and the textures they kept go before the device does.
    pub(super) fn shutdown_external_frames(&mut self) {
        let ids: Vec<StreamId> = self.external_frames.reading.keys().chain(self.external_frames.pending.keys()).copied().collect();
        for id in ids {
            self.external_frames.end(id);
        }
        self.external_frames.shared.set_gpu(None);
    }

    fn start_external_frames(&mut self, id: StreamId, stream: UnixStream, proxy: winit::event_loop::EventLoopProxy) {
        let reading = match stream.try_clone() {
            Ok(reading) => reading,
            Err(error) => return tracing::warn!(%error, "external frame socket not read"),
        };
        let shared = Arc::clone(&self.external_frames.shared);
        self.external_frames.serial += 1;
        let serial = self.external_frames.serial;
        let started = std::thread::Builder::new().name(format!("romacs-frames-{}", id.0)).spawn(move || {
            let waker = proxy.clone();
            let end = crate::external_frames::run(id, &stream, Arc::clone(&shared), move || waker.wake_up());
            shared.ended(id, serial, end);
            proxy.wake_up();
        });
        match started {
            Ok(_) => { self.external_frames.reading.insert(id, (serial, reading)); }
            Err(error) => tracing::warn!(%error, "external frame thread not started"),
        }
    }
}

#[cfg(test)]
mod tests;

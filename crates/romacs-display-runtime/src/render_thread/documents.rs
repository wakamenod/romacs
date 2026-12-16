//! Document views on the render thread: the glue between the
//! renderer-independent [`DocumentStore`], the document engine
//! (crates/romacs-documents) that opens documents and renders pages on its
//! threads, the renderer that draws them, the frame loop and the input
//! channel. Nothing here waits on the engine: opens, pages and answers come
//! back through the store's channel and are taken at each loop wake.

use std::path::PathBuf;
use std::sync::Arc;

use romacs_display_protocol::document::{DocumentChange, DocumentEvent, PageRect};
use romacs_documents::{DocId, Engine, Lease, Priority, RenderJob, Target};
use romacs_renderer_wgpu::document::{DocumentGpuHost, Message, Opened, Opening, PageKey, PageSource, Pending, Picture};
use romacs_renderer_wgpu::document::store::MAX_PICTURE;

use super::RenderApp;

/// How often the loop looks for the engine's work while some is out.
pub(super) const ENGINE_POLL: std::time::Duration = std::time::Duration::from_millis(8);

/// One open document as the store asks the engine for it. The lease keeps
/// the document open while a view holds this source; the last drop releases
/// it to the engine's idle list.
struct Source {
    engine: &'static Engine,
    lease: Lease,
}

impl Source {
    fn doc(&self) -> DocId {
        self.lease.info().id
    }
}

struct Job(romacs_documents::JobHandle);

impl Pending for Job {
    fn cancel(&self) {
        self.0.cancel();
    }
}

impl PageSource for Source {
    fn render(&self, key: PageKey, ahead: bool, done: Box<dyn FnOnce(Result<Picture, String>) + Send>) -> Box<dyn Pending> {
        let priority = if ahead { Priority::Ahead } else { Priority::Visible };
        let job = RenderJob { doc: self.doc(), page: key.page, width: key.width, rect: None, invert: key.invert, priority };
        Box::new(Job(self.engine.render_with_limit(job, Some(MAX_PICTURE), Box::new(move |pixels| {
            done(pixels.map(|p| Picture { width: p.width, height: p.height, rgba: p.rgba }).map_err(|e| e.to_string()));
        }))))
    }

    fn link_at(&self, page: u32, x: f32, y: f32) -> Option<DocumentEvent> {
        let links = self.engine.links(self.doc(), page).ok()?;
        let link = links.into_iter().find(|l| l.rect[0] <= x && x <= l.rect[2] && l.rect[1] <= y && y <= l.rect[3])?;
        Some(match link.target {
            Target::Page { page, y } => DocumentEvent::Link { page: Some(page), y, uri: None },
            Target::Uri(uri) => DocumentEvent::Link { page: None, y: None, uri: Some(uri) },
        })
    }

    fn select(&self, page: u32, from: (f32, f32), to: (f32, f32)) -> Result<(String, Vec<PageRect>), String> {
        let selection = self.engine.select(self.doc(), page, from, to).map_err(|e| e.to_string())?;
        Ok((selection.text, selection.rects))
    }

    fn page_sizes(&self) -> Result<Vec<(f32, f32)>, String> {
        Ok(self.engine.page_sizes(self.doc()).map_err(|e| e.to_string())?.as_ref().clone())
    }
}

/// Whether ERROR says the document needs a (better) password.
fn needs_password(error: &romacs_documents::Error) -> bool {
    matches!(error, romacs_documents::Error::NeedsPassword)
}

/// Open PATH with the engine: its source, page count and first page's
/// size, or why not. Every page's size is asked for later, by the store.
fn open(path: &std::path::Path, password: Option<&str>) -> Opened {
    let engine = Engine::global();
    let lease = engine.lease(path, password).map_err(|e| (e.to_string(), needs_password(&e)))?;
    let (pages, first_page) = (lease.info().pages, lease.info().first_page);
    Ok(Opening { source: Arc::new(Source { engine, lease }), pages, first_page })
}

impl RenderApp {
    fn document_host(&mut self) -> Option<&mut dyn DocumentGpuHost> {
        self.renderer.as_mut().map(|renderer| renderer as &mut dyn DocumentGpuHost)
    }

    /// Send every pending document event to the evaluator, in order.
    pub(super) fn flush_document_events(&mut self) {
        for (id, event) in self.documents.take_events() {
            self.comms.send_input(crate::thread_comm::InputEvent::Document { id, event });
        }
    }

    pub(super) fn handle_document_create(&mut self, id: u32, path: PathBuf, password: Option<String>, logical: (u32, u32)) {
        self.documents.create(id, logical);
        let sender = self.documents.sender();
        std::thread::spawn(move || {
            let _ = sender.send(Message::Opened(id, open(&path, password.as_deref())));
        });
        self.request_documents_redraw();
    }

    pub(super) fn handle_document_update(&mut self, id: u32, change: DocumentChange) {
        self.documents.update(id, change);
        self.request_documents_redraw();
    }

    pub(super) fn handle_document_free(&mut self, id: u32) {
        let mut documents = std::mem::take(&mut self.documents);
        documents.free(id, self.document_host());
        self.documents = documents;
    }

    /// Before a frame composites: follow the device scale, take the
    /// engine's work and draw every view that changed into its texture.
    pub(super) fn render_dirty_documents(&mut self, now: std::time::Instant) {
        if self.documents.is_empty() {
            return;
        }
        #[expect(clippy::cast_possible_truncation, reason = "display scale factor fits in f32")]
        let scale = self.frame_windows.windows.values().filter(|w| w.window().is_some())
            .map(|w| w.scale_factor() as f32).fold(0.0f32, f32::max);
        self.documents.set_scale(scale);
        // A view drawn is a surface written: the windows showing it redraw
        // (`redraw_written_surfaces`), and a scroll still moving keeps the
        // loop awake (`documents_busy`).
        let mut documents = std::mem::take(&mut self.documents);
        if let Some(host) = self.document_host() {
            documents.tick(now, host);
        }
        self.documents = documents;
        self.flush_document_events();
    }

    /// Whether a view needs the loop again soon: a scroll still moving, or
    /// work out on the engine's threads.
    pub(super) fn documents_busy(&self) -> bool {
        self.documents.busy()
    }

    pub(super) fn request_documents_redraw(&mut self) {
        self.frame_windows.mark_top_level_dirty();
        self.frame_windows.for_each_top_level_window(super::frame_windows::GuiFrameWindowState::request_redraw);
    }
}

/// Logical pixels a wheel DELTA scrolls a view by (positive down), at
/// SCALE device pixels per logical one.
pub(super) fn wheel_pixels(delta: winit::event::MouseScrollDelta, scale: f64) -> f32 {
    match delta {
        winit::event::MouseScrollDelta::LineDelta(_, lines)
        | winit::event::MouseScrollDelta::ContinuousLineDelta(_, lines) => -lines * 3.0 * 40.0,
        #[expect(clippy::cast_possible_truncation, reason = "a wheel's pixels are small")]
        winit::event::MouseScrollDelta::PixelDelta(position) => -(position.y / scale.max(0.1)) as f32,
        _ => 0.0,
    }
}

impl RenderApp {
    /// The left button over a document view: a press starts a drag there,
    /// the release ends it, selecting the text it covered or following the
    /// link clicked. Lisp still gets the button afterwards.
    pub(super) fn route_document_button(&mut self, state: winit::event::ElementState, hit: Option<super::pointer_events::SurfaceHitAt>) {
        if self.documents.is_empty() {
            return;
        }
        let hit = hit.filter(|hit| hit.role == super::pointer_events::SurfaceRole::Document);
        match state {
            winit::event::ElementState::Pressed => {
                if let Some(hit) = hit.filter(|_| self.modifiers == 0) {
                    self.documents.press(hit.id, (hit.u, hit.v));
                    self.document_press = Some(hit.id);
                }
            }
            winit::event::ElementState::Released => {
                if let Some(id) = self.document_press.take() {
                    self.documents.release(id);
                }
            }
        }
        self.request_documents_redraw();
    }
}

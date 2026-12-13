//! The window system a GUI embedder provides (ledger/divergences VM2-WIN5):
//! the backend GNU's frames on it report, its display's name, and the
//! fonts it draws with. The VM asks synchronously, as it asks the layout
//! host; no Lisp value crosses. The display opens once the session leaves
//! the batch chain, so a world, captured before that, never holds it.
use crate::Vm;

mod models;
mod documents;
mod key_edges;
mod surface_streams;
mod surface_ime;
mod surface_pointer;
pub(crate) use models::Surfaces;

/// An installed font face: GNU's font-entity, with styles in font.c's
/// numeric scales (Fontconfig's numbers).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FontEntity {
    pub foundry: Option<String>,
    pub family: String,
    /// font.c weight_table: 80 regular, 200 bold.
    pub weight: i64,
    /// font.c slant_table: 100 normal, 200 italic, 210 oblique.
    pub slant: i64,
    /// font.c width_table: 100 normal.
    pub width: i64,
    /// FONT_SPACING_*: 0 proportional, 90 dual, 100 mono, 110 charcell.
    pub spacing: Option<i64>,
    pub registry: String,
    pub file: String,
    pub index: u32,
}

/// A face opened at a pixel size: GNU's font-object metrics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedFont {
    pub entity: FontEntity,
    pub pixel_size: i64,
    pub ascent: i64,
    pub descent: i64,
    pub max_width: i64,
    pub space_width: i64,
    pub average_width: i64,
    /// Its OpenType GSUB and GPOS layout, as hbfont.c reports it: shared,
    /// as a host hands the same opened font out per character asked.
    pub otf: std::sync::Arc<(OtfTable, OtfTable)>,
}

/// A glyph as text_extents measures it, in whole pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlyphMetrics {
    pub code: u32,
    pub width: i64,
    pub lbearing: i64,
    pub rbearing: i64,
    pub ascent: i64,
    pub descent: i64,
}

/// One OpenType layout table: each script's tag with its language systems
/// (None the default), each with its feature tags.
pub type OtfTable = Vec<(String, Vec<(Option<String>, Vec<String>)>)>;

/// What `list-fonts' asks for: each given property must match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontQuery {
    pub family: Option<String>,
    pub foundry: Option<String>,
    pub weight: Option<i64>,
    pub slant: Option<i64>,
    pub width: Option<i64>,
    pub spacing: Option<i64>,
    pub registry: Option<String>,
}

/// A face's font as painting requests it: its family and pixel size, and
/// its weight (CSS, 400 normal), slant and width (OS/2 class, 5 normal).
#[derive(Clone, Debug, PartialEq)]
pub struct FaceFont {
    pub family: String,
    pub pixel_size: f32,
    pub weight: u16,
    pub italic: bool,
    pub width: u16,
}

impl FaceFont {
    /// The request as a hashable key.
    pub fn key(&self) -> (String, u32, u16, bool, u16) {
        (self.family.clone(), self.pixel_size.to_bits(), self.weight, self.italic, self.width)
    }
}

/// `DisplayHost::finish_decode''s error when the wait was quit.
pub const DECODE_QUIT: &str = "quit";

/// The embedder's window system, asked synchronously.
pub trait DisplayHost {
    /// The `window-system' symbol's name for frames on this display.
    fn window_system(&self) -> &str;
    /// The display's name, as GNU's frame `display' parameter.
    fn display_name(&self) -> String;
    /// Installed faces matching QUERY, in the platform's order.
    fn list_fonts(&mut self, query: &FontQuery) -> Vec<FontEntity>;
    /// FAMILY's fonts (any family's for None) for repeated matching: a host
    /// may keep them, since asking its font database is the slow part of
    /// `display-supports-face-attributes-p'. `list_fonts' stays live.
    fn family_fonts(&mut self, family: Option<&str>) -> std::rc::Rc<Vec<FontEntity>> {
        std::rc::Rc::new(self.list_fonts(&FontQuery { family: family.map(str::to_owned), ..Default::default() }))
    }
    /// Installed family names.
    fn font_families(&mut self) -> Vec<String>;
    /// ENTITY opened at PIXEL_SIZE, if it opens.
    fn open_font(&mut self, entity: &FontEntity, pixel_size: i64) -> Option<OpenedFont>;
    /// The font and glyph code the frame draws CH with in a face asking for
    /// FACE's font, as painting resolves it, its weight, slant and width
    /// included; None when no font has CH.
    fn char_font(&mut self, face: &FaceFont, ch: char) -> Option<(OpenedFont, u32)>;
    /// CH in FONT: its glyph code and metrics; None when FONT lacks it.
    fn glyph_metrics(&mut self, _font: &OpenedFont, _ch: char) -> Option<GlyphMetrics> { None }
    /// Forget every font opened (Fclear_font_cache).
    fn clear_font_cache(&mut self) {}
    /// Adopt STATE: `char_font' answers by its rules from here on.
    fn set_fontsets(&mut self, _state: std::sync::Arc<romacs_layout_input::FontsetState>) {}
    /// The font a fontset's def was realized to, opened.
    fn opened_def_font(&mut self, _font: &romacs_layout_input::OpenedDefFont) -> Option<OpenedFont> { None }
    /// Apply an `alpha' setter of the frame the display knows as FRAME
    /// (pgtkterm.c:4663 pgtk_set_frame_alpha): ALPHA while it is active and
    /// inactive, negative leaving its opacity alone, raised to LIMIT,
    /// `frame-alpha-lower-limit'.
    fn set_frame_alpha(&mut self, _frame: u64, _alpha: [f32; 2], _limit: f32) {}
    /// Ask the native window of the frame the display knows as FRAME to
    /// be STATE: a `fullscreen` setter (pgtkfns.c `pgtk_set_fullscreen`).
    fn set_frame_fullscreen(&mut self, _frame: u64, _state: romacs_display_protocol::FrameFullscreen) {}
    /// Show CONFIG, the visual configuration Lisp asked for
    /// (`romacs--effect-set'): cursor motion, transitions, effects.
    fn set_visual_config(&mut self, _config: &romacs_display_protocol::VisualConfig) {}
    /// Debug: make the display lose its GPU device as a driver reset would,
    /// so its device-loss recovery runs (`romacs--debug-lose-device'). Whether
    /// the request reached a display that has a device to lose.
    fn lose_device(&mut self) -> bool { false }
    /// What a launch is doing, for the screen it shows until its first
    /// frame (`romacs-startup-progress'): STAGE a step's name (`init',
    /// `agents', `restore'), LABEL what it is at, COUNT its (DONE . OF)
    /// when it counts, FAILED when it failed.  Whether a screen took it:
    /// past the first frame, or with none, a host ignores it.
    fn startup_progress(&mut self, _stage: &str, _label: &str, _count: Option<(u64, u64)>, _failed: bool) -> bool { false }
    /// Decode QUERY's image as GNU's loaders do (`load_img'), keeping its
    /// pixels under the facts' id until `release_image'.  An error is the
    /// loader's message; the image then shows as a placeholder.
    fn decode_image(&mut self, _query: crate::ImageQuery) -> Result<crate::ImageFacts, String> {
        Err("images are not supported on this display".into())
    }
    /// Forget the pixels kept under ID.
    fn release_image(&mut self, _id: u64) {}
    /// Start decoding QUERY for display: the image's facts at once, PENDING
    /// when the host sized it without decoding (its pixels and final facts
    /// follow through `finished_decodes'), else after a decode here.
    fn begin_decode(&mut self, query: crate::ImageQuery) -> Result<crate::ImageFacts, String> {
        self.decode_image(query)
    }
    /// Wait for image ID's pending decode: its final facts, or the loader's
    /// error.  QUIT says when to give up (`C-g'); then the error is
    /// [`DECODE_QUIT`].
    fn finish_decode(&mut self, _id: u64, _quit: &dyn Fn() -> bool) -> Result<crate::ImageFacts, String> {
        Err("no pending decode".into())
    }
    /// The decodes finished since the last call: each image's id and its
    /// final facts or the loader's error.
    fn finished_decodes(&mut self) -> Vec<(u64, Result<crate::ImageFacts, String>)> { vec![] }
    /// The size `image-size` reports at scale 1 for the image file PATH,
    /// from its header alone (`romacs-image-header-size`); None when the
    /// header does not give it.
    fn image_header_size(&mut self, _path: &str) -> Option<(u32, u32)> { None }
    /// Whether a GPU renderer is live now to draw native models
    /// (`romacs-model-available-p`).
    fn model_available(&self) -> bool { false }
    /// Create native model surface ID as MODEL describes. It loads
    /// asynchronously: its outcome comes back as a [`crate::HostEvent::Model`].
    /// # Errors
    /// The display's refusal (no renderer, or busy); nothing was created.
    fn create_model(&mut self, _id: u32, _model: ModelCreate) -> Result<(), String> {
        Err(NO_MODELS.into())
    }
    /// Lisp's request REQ for model ID, settled in order by the renderer.
    ///
    /// # Errors
    /// The display's refusal (no renderer, or busy); nothing was sent.
    fn update_model(&mut self, _id: u32, _req: u64, _change: romacs_display_protocol::model::ModelChange) -> Result<(), String> {
        Err(NO_MODELS.into())
    }
    /// Free surface ID once no presented frame shows it.
    fn free_surface(&mut self, _id: u32) {}
    /// Create document view surface ID as DOCUMENT describes. It opens
    /// asynchronously: its outcome comes back as a
    /// [`crate::HostEvent::Document`].
    /// # Errors
    /// The display's refusal (no renderer, or busy); nothing was created.
    fn create_document(&mut self, _id: u32, _document: DocumentCreate) -> Result<(), String> {
        Err(NO_MODELS.into())
    }
    /// Draw browser PAGE's paints as surface ID, from its next paint on.
    /// # Errors
    /// The display's refusal (no renderer, or busy); nothing was bound.
    fn bind_browser_surface(&mut self, _page: u64, _id: u32) -> Result<(), String> {
        Err(NO_MODELS.into())
    }
    /// Attach STREAM, a socket to a process that paints pictures for
    /// surfaces (`surface-frames`), to the display: its stream id.
    /// # Errors
    /// The display's refusal (none, or busy); STREAM is closed.
    fn attach_surface_stream(&mut self, _stream: std::os::unix::net::UnixStream) -> Result<u64, String> {
        Err(NO_MODELS.into())
    }
    /// Detach stream STREAM: its producers' paints are dropped and its
    /// socket closed. Whether it was attached.
    /// # Errors
    /// The display's refusal (busy); the stream stays attached.
    fn detach_surface_stream(&mut self, _stream: u64) -> Result<bool, String> { Ok(false) }
    /// Whether stream STREAM is attached, not since detached: only an
    /// attached stream's end is Lisp's to hear.
    fn surface_stream_attached(&mut self, _stream: u64) -> bool { false }
    /// Draw PRODUCER's paints on stream STREAM as surface ID, from its
    /// next paint on.
    /// # Errors
    /// The display's refusal (no renderer, or busy); nothing was bound.
    fn bind_external_surface(&mut self, _stream: u64, _producer: u64, _id: u32) -> Result<(), String> {
        Err(NO_MODELS.into())
    }
    /// Drop PRODUCER's paints on stream STREAM; its surface keeps its
    /// last picture.
    fn unbind_external_surface(&mut self, _stream: u64, _producer: u64) {}
    /// Send each key's press and release as a key edge (ON) or not: the
    /// selected buffer's `romacs-key-edge-events`.
    fn set_key_edges(&mut self, _on: bool) {}
    /// Cook a Mac keyboard's modifier keys by POLICIES from now on, one for
    /// each kind of event: GNU's NS modifier variables, as
    /// `romacs--set-modifier-policy` was given them. True: the display
    /// honours them.
    fn set_modifier_policy(&mut self, _policies: romacs_display_protocol::modifier_policy::ModifierPolicies) -> bool { false }
    /// The platform's request to quit ended without ending the session
    /// (`romacs--decline-quit`). True: the display, which asks Lisp
    /// whether to quit, took it.
    fn decline_quit(&mut self) -> bool { false }
    /// REQUEST's answer about macOS's keyboard input sources
    /// (`romacs--input-source`): None without a display that answers.
    fn input_source(&mut self, _request: romacs_display_protocol::input_source::InputSourceRequest) -> Option<romacs_display_protocol::input_source::InputSourceAnswer> { None }
    /// Send the pointer over surfaces (ON) or not: the selected buffer's
    /// `romacs-surface-pointer-function`.
    fn set_surface_pointers(&mut self, _on: bool) {}
    /// The selected buffer composes the input method's text itself (WISH),
    /// or not (None): its `romacs-surface-ime-function` and anchor.
    fn set_surface_ime(&mut self, _wish: Option<romacs_display_protocol::surface_ime::SurfaceIme>) {}
    /// Capture the pointer for SURFACE as GENERATION; the display answers
    /// with a `capture` surface pointer event of that generation. A
    /// capture asked for before and not yet taken is superseded, never
    /// answered: its generation, if any.
    /// # Errors
    /// The display's refusal (no renderer, or busy); nothing was sent.
    fn capture_pointer(&mut self, _surface: u32, _generation: u64) -> Result<Option<u64>, String> { Err(NO_MODELS.into()) }
    /// Let any pointer capture go for REASON.
    fn release_pointer(&mut self, _reason: romacs_display_protocol::surface_pointer::PointerResetReason) {}
    /// Lisp's request for document view ID.
    /// # Errors
    /// The display's refusal (no renderer, or busy); nothing was sent.
    fn update_document(&mut self, _id: u32, _change: romacs_display_protocol::document::DocumentChange) -> Result<(), String> {
        Err(NO_MODELS.into())
    }
}

/// What showing a document asks of the display.
#[derive(Clone, Debug, PartialEq)]
pub struct DocumentCreate {
    pub path: std::path::PathBuf,
    pub password: Option<String>,
    /// Logical pixels.
    pub size: (u32, u32),
}

/// A display without native model support says so.
pub const NO_MODELS: &str = "this display draws no native models";

/// What creating a native model asks of the display.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelCreate {
    pub meshes: Vec<romacs_display_protocol::model::ModelMeshSpec>,
    pub view: romacs_display_protocol::model::ModelView,
    /// sRGB RGBA, alpha linear.
    pub background: [f32; 4],
    /// Logical pixels.
    pub size: (u32, u32),
}

/// Where each opened font's object is in `prim::FONT_OBJECTS`: by font,
/// then pixel size, an index below LEN, the vector's slots in use (it
/// doubles when full, so keeping one more is amortized constant).
#[derive(Default)]
pub(crate) struct FontObjects {
    pub index: rustc_hash::FxHashMap<FontEntity, rustc_hash::FxHashMap<i64, usize>>,
    pub len: usize,
}

/// The attached display: closed until the session opens it.
pub(crate) struct Display {
    pub host: Box<dyn DisplayHost>,
    pub open: bool,
    /// The ASCII font's name for each family and pixel size (its bits) a
    /// face realized to: `frame-parameters' and `face-font' name them on
    /// every call.
    pub face_fonts: rustc_hash::FxHashMap<(String, u32, u16, bool, u16), String>,
    /// Each font opened at a pixel size, as the index of its font-object in
    /// `prim::FONT_OBJECTS`: font.c `font_open_entity`'s object list, so a
    /// font opened again (`char-displayable-p` in a mode line, at every
    /// redisplay) is the same object, never a new one.
    pub font_objects: FontObjects,
    /// The native surfaces Lisp holds on this display.
    pub surfaces: Surfaces,
    /// Whether the display was told to send key edges (`set_key_edges`).
    pub key_edges: bool,
    /// Whether it was told to send the pointer over surfaces.
    pub surface_pointers: bool,
    /// What it was told of the selected buffer composing its text itself.
    pub surface_ime: Option<romacs_display_protocol::surface_ime::SurfaceIme>,
    /// The last pointer capture asked of it: each request's own number.
    pub capture_generation: u64,
}

impl Vm {
    /// Attach (Some) or detach (None) the embedder's window system. It
    /// stays closed, the frame an initial-terminal frame, until
    /// [`Vm::open_display`].
    pub fn set_display_host(&mut self, host: Option<Box<dyn DisplayHost>>) {
        // Another display's font-objects are none of this one's.
        let objects = self.slot(crate::prim::FONT_OBJECTS);
        self.set_var(objects, crate::Value::NIL);
        // Nor are the pane headers it painted: their bands and click maps.
        self.pane_headers = crate::display::HeaderParts::default();
        let display = host.map(|host| Display { host: Box::new(crate::host_calls::Counted(host)), open: false, face_fonts: rustc_hash::FxHashMap::default(), font_objects: FontObjects::default(), surfaces: Surfaces::default(), key_edges: false, surface_pointers: false, surface_ime: None, capture_generation: 0 });
        self.ui_set(display, |ui| &mut ui.display);
    }
    /// Put the frame on the attached display, as GNU's window-system
    /// initialization does: from here `framep' and `window-system' answer
    /// the display's backend. False when no display is attached.
    pub fn open_display(&mut self) -> bool {
        // What Lisp asked for before the display opened shows on it.
        let visual = (*self.visual != romacs_display_protocol::VisualConfig::default()).then(|| (*self.visual).clone());
        self.with_display(|display| {
            display.open = true;
            if let Some(visual) = &visual { display.host.set_visual_config(visual); }
        }).is_some()
    }
    /// Whether frames show fringes: on an open display, and in an owner,
    /// whose frames are laid out for its master's display with none open
    /// here (`WindowState::laid_for_display`).
    pub(crate) fn fringes_shown(&self) -> bool {
        self.window_system_open() || self.window_state.laid_for_display
    }
    /// Whether the frame is on an open display: GNU's FRAME_WINDOW_P.
    pub(crate) fn window_system_open(&self) -> bool {
        self.ui_ref(|ui| ui.display.as_ref().is_some_and(|display| display.open)).unwrap_or(false)
    }
    /// EVENT, one of the display's special events, as Lisp reads it: a
    /// native model's `(romacs-model ID TYPE PLIST)`, a document view's, a
    /// key's edge, or a surface's pointer, composition step or stream end.
    pub(crate) fn display_event_value(&mut self, event: crate::host_input::HostEvent) -> crate::Result<crate::Value> {
        use crate::host_input::HostEvent;
        Ok(match event {
            HostEvent::Model { id, event } => self.model_event_value(id, &event),
            HostEvent::Document { id, event } => self.document_event_value(id, &event),
            HostEvent::KeyEdge(edge) => self.key_edge_value(edge),
            HostEvent::SurfacePointer(pointer) => self.take_surface_pointer(pointer)?,
            HostEvent::SurfaceIme(ime) => self.surface_ime_value(&ime)?,
            HostEvent::SurfaceStreamEnded { stream_id, reason } => self.surface_stream_ended_value(stream_id, reason)?,
            other => unreachable!("not a display event: {other:?}"),
        })
    }
    /// GNU's frame type: the open display's backend symbol, else t.
    pub(crate) fn frame_type(&mut self) -> crate::Value {
        match self.with_window_system_host(|host| host.window_system().to_owned()) {
            Some(name) => self.intern(&name),
            None => crate::Value::TRUE,
        }
    }
}

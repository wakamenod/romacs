//! The VM's window system (`romacs_vm::DisplayHost`, ledger/divergences
//! VM2-WIN5 and VM2-FONT1): frames on the GUI's display are GNU pgtk's,
//! and the fonts Lisp lists, opens and asks about are the ones painting
//! draws with. A character's font is resolved as layout resolves it: the
//! face's family at its pixel size, with no fontset of its own.
mod decodes;
use romacs_display_protocol::px;
use romacs_font::{FontRequest, FontResolver, entity};
use romacs_vm::{FontEntity, FontQuery, OpenedFont};
use std::collections::HashMap;

/// The fonts Romacs ships (assets/fonts, ledger/divergences VM2-FONT-BUNDLED),
/// in the runtime tree: an installation's share/romacs, or the checkout
/// this binary was built from.
fn bundled_fonts_dir() -> std::path::PathBuf {
    romacs_vm::host::runtime_root().join("assets/fonts")
}

/// Where Romacs Icons, which this binary holds (romacs-icon-font), may be
/// written for Fontconfig, which reads fonts from files, in the order
/// tried: Romacs's cache (`startup::cache_dir`), then a directory of this
/// user's own in the temporary directory, for a home that cannot be
/// written.
#[must_use]
pub fn icon_font_dirs() -> Vec<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    // The user: the owner of this process's /proc entry.
    let user = std::fs::metadata("/proc/self").map_or(0, |entry| entry.uid());
    let temporary = std::env::temp_dir().join(format!("romacs-{user}/fonts"));
    crate::startup::cache_dir(|name| std::env::var_os(name)).map(|cache| cache.join("fonts")).into_iter()
        .chain([temporary]).collect()
}

/// Register Romacs Icons from the first writable directory in DIRS via
/// REGISTER: verifies cached bytes match the embedded font (atomically
/// repairing any mismatch via `romacs_icon_font::file_in`), and falls back to
/// the next directory in DIRS if a directory cannot be written or repaired.
fn register_icon_font_in(
    dirs: &[std::path::PathBuf],
    mut register: impl FnMut(&std::path::Path) -> bool,
) -> Result<(), String> {
    let mut failures = Vec::new();
    for dir in dirs {
        match romacs_icon_font::file_in(dir) {
            Ok(path) => {
                if register(&path) {
                    return Ok(());
                }
                return Err(format!("Fontconfig refused the bundled font {}", path.display()));
            }
            Err(error) => failures.push(format!("{}: {error}", dir.display())),
        }
    }
    Err(format!("the icon font could not be written ({})", failures.join("; ")))
}

/// Whether ARGV invokes a headless mode that never opens a display or font
/// resolver (`--batch`, `--world-build`, `--compile-lisp`, `--isolate`, ...).
fn is_headless_args(args: impl IntoIterator<Item = std::ffi::OsString>) -> bool {
    let mut iter = args.into_iter().skip(1);
    while let Some(arg) = iter.next() {
        let Some(flag) = arg.to_str() else { continue };
        match flag {
            "--" => return false,
            "--serve" | "--world-store" | "--wayland" | "--geometry" | "--gc-floor"
            | "-l" | "-load" | "--load" | "-f" | "-funcall" | "--funcall" | "-e"
            | "-eval" | "--eval" | "-execute" | "--execute" | "--restore" => {
                let _ = iter.next();
            }
            "--batch" | "-batch" | "--compile-lisp" | "--compile-lisp-tree" | "--world-build"
            | "--world-census" | "--world-reset" | "--world-reset=all" | "--isolate"
            | "--terminal-helper" | "--terminal-versions" | "--help" | "--help-all" | "--loadup-report" => {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Make every font Romacs ships a Fontconfig application font, for this
/// process only: the icon font, so a character only it has resolves to it
/// as any font's fallback does, and Iosevka, the default face's family,
/// which wins a tie with a system copy of the same face. Nothing is
/// installed into a font directory. Run before a resolver is built, so
/// none has cached a codepoint or family as missing. Headless invocations
/// that open no display skip Fontconfig entirely. What went wrong, one
/// line each: a font Fontconfig refused, an icon font that could not be
/// written.
pub fn register_bundled_fonts() -> Vec<String> {
    if is_headless_args(std::env::args_os()) {
        return Vec::new();
    }
    let mut fonts: Vec<_> = std::fs::read_dir(bundled_fonts_dir()).into_iter().flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| matches!(ext, "ttf" | "otf" | "ttc")))
        .collect();
    fonts.sort();
    let mut problems: Vec<String> = fonts.into_iter().filter(|font| !romacs_font::register_font_file(font))
        .map(|font| format!("Fontconfig refused the bundled font {}", font.display())).collect();
    if let Err(problem) = register_icon_font_in(&icon_font_dirs(), romacs_font::register_font_file) {
        problems.push(problem);
    }
    problems
}

/// The decoded pixels this display keeps for the renderer.
#[path = "residency.rs"]
pub mod residency;

/// Characters' fonts by face (`FaceFont::key`) and character, with the glyph.
type CharFonts = HashMap<((String, u32, u16, bool, u16), char), Option<(OpenedFont, u32)>>;
/// An `alpha` setter for the window (`set_frame_alpha`): display id, active and inactive alpha, limit.
type AlphaHook = Box<dyn FnMut(u64, [f32; 2], f32)>;
type VisualHook = Box<dyn FnMut(&romacs_display_protocol::VisualConfig)>;

#[must_use]
pub struct Display {
    name: String,
    resolver: FontResolver,
    /// Opened faces by file, index and pixel size, and characters' fonts by
    /// family, pixel size and character: `frame-parameters` asks for the
    /// frame's font each time.
    opened: HashMap<(String, u32, i64), Option<OpenedFont>>,
    chars: CharFonts,
    /// Each family's fonts as `family_fonts' listed them from `catalog', one
    /// listing per family asked for (empty for one not installed), kept
    /// until Fontconfig reloads its catalog or the font cache is cleared.
    families: HashMap<Option<String>, std::rc::Rc<Vec<FontEntity>>>,
    catalog: Option<entity::Catalog>,
    /// Where `alpha` setters go, with the frame's display id: the window's
    /// opacity state.
    alpha_hook: Option<AlphaHook>,
    visual_hook: Option<VisualHook>,
    lose_device_hook: Option<Box<dyn FnMut() -> bool>>,
    /// The window's render thread, which draws native models.
    models: Option<std::sync::Arc<romacs_display_runtime::paint_host::PaintSender>>,
    images: decodes::Decodes,
}

impl Display {
    /// Open the system font catalog and glyph resolver.
    ///
    /// # Errors
    /// Returns an error if the system font catalog or `FreeType` is unavailable.
    pub fn new() -> Result<Self, String> {
        Ok(Self { name: "initial_terminal".into(), resolver: FontResolver::new().map_err(|e| e.to_string())?,
                  opened: HashMap::new(), chars: HashMap::new(), families: HashMap::new(), catalog: None, alpha_hook: None, visual_hook: None, lose_device_hook: None, models: None,
                  images: decodes::Decodes::default() })
    }
    pub fn with_name(self, name: String) -> Self {
        Self { name, ..self }
    }
    /// This display, keeping decoded images' pixels in IMAGES.
    pub fn with_images(mut self, images: residency::Shared) -> Self {
        self.images.pixels = images;
        self
    }
    /// This display, waking the GUI's wait with WAKE when a decode finishes.
    pub fn with_wake(mut self, wake: std::sync::Arc<dyn Fn() + Send + Sync>) -> Self {
        self.images.wake = Some(wake);
        self
    }
    /// This display, sending each `alpha` setter to HOOK.
    pub fn with_alpha_hook(self, hook: impl FnMut(u64, [f32; 2], f32) + 'static) -> Self {
        Self { alpha_hook: Some(Box::new(hook)), ..self }
    }
    /// Call HOOK with each visual configuration Lisp asks for.
    pub fn with_visual_hook(self, hook: impl FnMut(&romacs_display_protocol::VisualConfig) + 'static) -> Self {
        Self { visual_hook: Some(Box::new(hook)), ..self }
    }
    /// This display, drawing native models on SENDER's render thread.
    pub fn with_models(self, sender: std::sync::Arc<romacs_display_runtime::paint_host::PaintSender>) -> Self {
        Self { models: Some(sender), ..self }
    }
    /// Call HOOK for `romacs--debug-lose-device`: whether the request went.
    pub fn with_lose_device_hook(self, hook: impl FnMut() -> bool + 'static) -> Self {
        Self { lose_device_hook: Some(Box::new(hook)), ..self }
    }
    fn open_uncached(entity: &FontEntity, pixel_size: i64) -> Option<OpenedFont> {
        let metrics = romacs_font::probe::probe_font_px_metrics(&entity.file, entity.index, u32::try_from(pixel_size).ok()?.max(1), None)?;
        Some(OpenedFont {
            entity: entity.clone(),
            pixel_size: i64::from(metrics.pixel_size),
            ascent: i64::from(metrics.ascent),
            descent: i64::from(metrics.descent),
            max_width: i64::from(metrics.max_width),
            space_width: i64::from(metrics.space_width),
            average_width: i64::from(metrics.average_width),
            otf: std::sync::Arc::new(romacs_font::probe::otf_capability(&entity.file, entity.index & 0xffff)
                .map_or_else(Default::default, |otf| (otf_table(otf.gsub), otf_table(otf.gpos)))),
        })
    }
    fn char_font_uncached(&mut self, face: &romacs_vm::FaceFont, ch: char) -> Option<(OpenedFont, u32)> {
        // The request painting makes (romacs-layout `font_request').
        let slant = if face.italic { romacs_display_protocol::font::FontSlantKind::Italic } else { romacs_display_protocol::font::FontSlantKind::Normal };
        let request = FontRequest { weight: face.weight, slant, width: face.width, ..FontRequest::new(&face.family, face.pixel_size) };
        let resolved = self.resolver.resolve_char(&request, ch).ok()?;
        let file = resolved.font.identity.file_path.clone()?;
        let index = resolved.font.identity.freetype_selector()?;
        let entity = entity::find(&resolved.font.family, &file, index).map(font_entity)?;
        let opened = romacs_vm::DisplayHost::open_font(self, &entity, px::truncate(resolved.font.pixel_size.round()))?;
        Some((opened, resolved.glyph.glyph_id.get()))
    }
}

/// A model command's outcome: a full channel refuses it, so Lisp's request
/// number stays unissued.
fn sent(result: Result<bool, String>) -> Result<(), String> {
    if result? { Ok(()) } else { Err("the renderer is busy; try again".into()) }
}

fn font_entity(entity: entity::Entity) -> FontEntity {
    FontEntity {
        foundry: entity.foundry,
        family: entity.family,
        weight: entity.weight,
        slant: entity.slant,
        width: entity.width,
        spacing: entity.spacing,
        registry: "iso10646-1".to_owned(),
        file: entity.file,
        index: entity.index,
    }
}

fn otf_table(scripts: Vec<romacs_font::probe::OtfScript>) -> romacs_vm::OtfTable {
    scripts.into_iter().map(|script| (script.tag, script.lang_syses.into_iter().map(|lang| (lang.tag, lang.features)).collect())).collect()
}

/// Whether ENTITY has each property QUERY gives (the pattern ftfont.c
/// hands `FcFontList`). Every face Romacs lists is a Unicode face, so any
/// registry matches.
fn matches(query: &FontQuery, entity: &FontEntity) -> bool {
    query.foundry.as_ref().is_none_or(|foundry| entity.foundry.as_ref().is_some_and(|f| f.eq_ignore_ascii_case(foundry)))
        && query.weight.is_none_or(|weight| weight == entity.weight)
        && query.slant.is_none_or(|slant| slant == entity.slant)
        && query.width.is_none_or(|width| width == entity.width)
        && query.spacing.is_none_or(|spacing| Some(spacing) == entity.spacing)
}

impl romacs_vm::DisplayHost for Display {
    fn window_system(&self) -> &'static str {
        "pgtk"
    }
    fn display_name(&self) -> String {
        self.name.clone()
    }
    fn list_fonts(&mut self, query: &FontQuery) -> Vec<FontEntity> {
        // The family's listing, kept: `font-info' on a face's font name asks
        // at every call.
        romacs_vm::DisplayHost::family_fonts(self, query.family.as_deref()).iter().filter(|entity| matches(query, entity)).cloned().collect()
    }
    fn family_fonts(&mut self, family: Option<&str>) -> std::rc::Rc<Vec<FontEntity>> {
        // The catalog moves when Fontconfig's refresh, which each listing
        // used to run, reloads it, or a font is added to it: the listings
        // kept from the old one go.
        let catalog = entity::Catalog::current();
        if catalog != self.catalog {
            self.families.clear();
            self.catalog = catalog;
        }
        let key = family.map(str::to_owned);
        if let Some(found) = self.families.get(&key) { return found.clone(); }
        let fonts = std::rc::Rc::new(entity::list(family).into_iter().map(font_entity).collect::<Vec<_>>());
        self.families.insert(key, fonts.clone());
        fonts
    }
    fn font_families(&mut self) -> Vec<String> {
        entity::families()
    }
    fn open_font(&mut self, entity: &FontEntity, pixel_size: i64) -> Option<OpenedFont> {
        self.opened.entry((entity.file.clone(), entity.index, pixel_size))
            .or_insert_with(|| Self::open_uncached(entity, pixel_size))
            .clone()
            .map(|opened| OpenedFont { entity: entity.clone(), ..opened })
    }
    fn char_font(&mut self, face: &romacs_vm::FaceFont, ch: char) -> Option<(OpenedFont, u32)> {
        let key = (face.key(), ch);
        if let Some(found) = self.chars.get(&key) { return found.clone(); }
        let found = self.char_font_uncached(face, ch);
        self.chars.insert(key, found.clone());
        found
    }
    fn glyph_metrics(&mut self, font: &OpenedFont, ch: char) -> Option<romacs_vm::GlyphMetrics> {
        let (glyph, metrics) = self.resolver.glyph_extents(
            &font.entity.file, font.entity.index, px::signed(font.pixel_size), ch,
        )?;
        let [width, lbearing, rbearing, ascent, descent] = metrics.map(px::truncate);
        Some(romacs_vm::GlyphMetrics { code: glyph.get(), width, lbearing, rbearing, ascent, descent })
    }
    fn clear_font_cache(&mut self) {
        self.resolver.clear_fonts();
        self.families.clear();
        self.opened.clear();
        self.chars.clear();
    }
    fn set_fontsets(&mut self, state: std::sync::Arc<romacs_font::FontsetState>) {
        self.resolver.set_fontsets(state);
        self.chars.clear();
    }
    fn opened_def_font(&mut self, font: &romacs_font::OpenedDefFont) -> Option<OpenedFont> {
        let entity = entity::find(&font.family, &font.file, font.selector).map(font_entity)?;
        romacs_vm::DisplayHost::open_font(self, &entity, i64::from(font.pixel_size))
    }
    fn set_frame_alpha(&mut self, frame: u64, alpha: [f32; 2], limit: f32) {
        if let Some(hook) = &mut self.alpha_hook { hook(frame, alpha, limit); }
    }
    fn set_visual_config(&mut self, config: &romacs_display_protocol::VisualConfig) {
        crate::loading::motion_reduced(config.motion.reduced);
        if let Some(hook) = &mut self.visual_hook { hook(config); }
    }
    fn lose_device(&mut self) -> bool {
        self.lose_device_hook.as_mut().is_some_and(|hook| hook())
    }
    /// The launch screen shows what startup reports (loading.rs).
    fn startup_progress(&mut self, stage: &str, label: &str, count: Option<(u64, u64)>, failed: bool) -> bool {
        crate::loading::step_counted(stage, label, count, failed)
    }
    fn decode_image(&mut self, query: romacs_vm::ImageQuery) -> Result<romacs_vm::ImageFacts, String> {
        self.images.decode_image(query)
    }
    fn begin_decode(&mut self, query: romacs_vm::ImageQuery) -> Result<romacs_vm::ImageFacts, String> {
        self.images.begin_decode(query)
    }
    fn finish_decode(&mut self, id: u64, quit: &dyn Fn() -> bool) -> Result<romacs_vm::ImageFacts, String> {
        let id = u32::try_from(id).map_err(|_| "invalid renderer image id")?;
        self.images.finish_decode(id, quit)
    }
    fn finished_decodes(&mut self) -> Vec<(u64, Result<romacs_vm::ImageFacts, String>)> {
        self.images.finished_decodes()
    }
    fn image_header_size(&mut self, path: &str) -> Option<(u32, u32)> {
        romacs_imaging::image_probe::probe_file_pixels(path)
    }
    fn model_available(&self) -> bool {
        self.models.as_ref().is_some_and(|sender| sender.model_renderer_live())
    }
    fn create_model(&mut self, id: u32, model: romacs_vm::ModelCreate) -> Result<(), String> { sent(self.models.as_ref().ok_or(romacs_vm::NO_MODELS)?.create_model(id, model.meshes, model.view, model.background, model.size)) }
    fn update_model(&mut self, id: u32, req: u64, change: romacs_display_protocol::model::ModelChange) -> Result<(), String> { sent(self.models.as_ref().ok_or(romacs_vm::NO_MODELS)?.update_model(id, req, change)) }
    fn create_document(&mut self, id: u32, document: romacs_vm::DocumentCreate) -> Result<(), String> {
        let sender = self.models.as_ref().ok_or(romacs_vm::NO_MODELS)?;
        sent(sender.create_document(id, document.path, document.password, document.size))
    }
    fn update_document(&mut self, id: u32, change: romacs_display_protocol::document::DocumentChange) -> Result<(), String> {
        let sender = self.models.as_ref().ok_or(romacs_vm::NO_MODELS)?;
        sent(sender.update_document(id, change))
    }
    fn bind_browser_surface(&mut self, page: u64, id: u32) -> Result<(), String> { self.bind_external_surface(self.models.as_ref().ok_or(romacs_vm::NO_MODELS)?.browser_stream(), page, id) }
    fn set_key_edges(&mut self, on: bool) { if let Some(sender) = self.models.as_ref() { let _ = sender.set_key_edges(on); } }
    fn set_modifier_policy(&mut self, policies: romacs_display_protocol::modifier_policy::ModifierPolicies) -> bool { self.models.as_ref().is_some_and(|sender| sender.set_modifier_policy(policies).unwrap_or(false)) }
    fn decline_quit(&mut self) -> bool { self.models.as_ref().is_some_and(|sender| sender.decline_quit().unwrap_or(false)) }
    fn set_frame_fullscreen(&mut self, frame: u64, state: romacs_display_protocol::FrameFullscreen) { if let Some(sender) = self.models.as_ref() { let _ = sender.set_fullscreen(frame, state); } }
    fn set_surface_pointers(&mut self, on: bool) { if let Some(sender) = self.models.as_ref() { let _ = sender.set_surface_pointers(on); } }
    fn capture_pointer(&mut self, surface: u32, generation: u64) -> Result<Option<u64>, String> { self.models.as_ref().ok_or(romacs_vm::NO_MODELS)?.capture_pointer(surface, generation) }
    fn release_pointer(&mut self, reason: romacs_display_protocol::surface_pointer::PointerResetReason) { if let Some(sender) = self.models.as_ref() { let _ = sender.release_pointer(reason); } }
    fn attach_surface_stream(&mut self, stream: std::os::unix::net::UnixStream) -> Result<u64, String> { self.models.as_ref().ok_or(romacs_vm::NO_MODELS)?.attach_external_frames(stream) }
    fn detach_surface_stream(&mut self, stream: u64) -> Result<bool, String> { self.models.as_ref().map_or(Ok(false), |sender| sender.detach_external_frames(stream)) }
    fn surface_stream_attached(&mut self, stream: u64) -> bool { self.models.as_ref().is_some_and(|sender| sender.external_frames_attached(stream)) }
    fn bind_external_surface(&mut self, stream: u64, producer: u64, id: u32) -> Result<(), String> { self.models.as_ref().ok_or(romacs_vm::NO_MODELS)?.bind_external_surface(stream, producer, id); Ok(()) }
    fn unbind_external_surface(&mut self, stream: u64, producer: u64) { if let Some(sender) = self.models.as_ref() { sender.unbind_external_surface(stream, producer); } }
    fn free_surface(&mut self, id: u32) {
        // Sent after the next frame, which no longer draws it (residency.rs).
        self.images.pixels.borrow_mut().free_surface(id);
    }
    fn release_image(&mut self, id: u64) {
        if let Ok(id) = u32::try_from(id) { self.images.release_image(id); }
    }
}

#[cfg(test)]
mod tests;

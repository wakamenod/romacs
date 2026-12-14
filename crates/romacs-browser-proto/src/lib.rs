//! What the browser helper (`romacs-browser`) and a Romacs session say to
//! each other.
//!
//! The helper is the only process that loads libcef. A session talks to it
//! over two sockets, in romacs-record records:
//!
//! - **control** (class [`CLASS`]): the session opens, drives and closes
//!   pages, and calls the browser's debugging protocol (CDP) on them. The helper pushes each
//!   page's state, coalesced, and answers calls by request id. Nothing here
//!   carries pixels.
//! - **frames** (class [`FRAME_CLASS`]): the helper sends each accelerated
//!   paint as DMA-BUF planes, their descriptors beside the record, and waits
//!   for the frame's ack, bounded. The display runtime reads this socket; the
//!   VM never does.
//!
//! A page is named by the id the session gave it when it opened it, or,
//! for a page a page opened (a popup, a link to a new tab), by the id the
//! helper gave it, from the base [`Request::PopupIds`] gives it (at least
//! [`POPUP_BASE`]): one id everywhere, the frame socket's included. Both sides are built from one tree, so each speaks exactly [`VERSION`], and
//! [`FRAME_VERSION`] on the frame socket.
//!
//! What a page asks the user (a dialog, a file, a permission, credentials,
//! a download's path) is one seam, [`prompt`]: a [`Push::Prompt`] the
//! session answers with a [`Request::PromptReply`].
//!
//! Each request that may start a load (open, navigate, a move in history)
//! carries the page's load serial, which the session raises per page. The
//! helper notes the latest serial asked for, takes it as the serial of the
//! load the main frame starts next, and echoes that serial in the load's
//! end event: a session waiting on serial N ignores the end of a load that
//! began before it asked.

pub mod endpoint;
pub mod ime;
pub mod prompt;
pub mod shm;
pub mod stage;
pub mod trace;

pub use ime::Ime;
pub use prompt::{Ask, Dialog, Download, DownloadAction, DownloadStatus, FileMode};

use romacs_record::{ClassRange, Error, Reader, Writer};

pub const CLASS: u16 = 3;
pub const NAME: &str = "browser";
pub const FRAME_CLASS: u16 = 4;
pub const FRAME_NAME: &str = "browser-frames";
/// The version both sides built from this source speak: 6 added
/// [`Push::PopupOpened`], [`Request::PopupIds`] and the self-close flag of
/// [`Push::Closed`], 7 the input method's composition ([`Request::Ime`],
/// [`Push::ImeBounds`]).
pub const VERSION: u16 = 7;
/// The least base of the ids the helper gives pages pages open; the
/// session's own count from 1 and stay below it. Each helper's popups
/// take ids above its base and below the next [`POPUP_BASE`] multiple.
pub const POPUP_BASE: u64 = 1 << 32;
/// The bases stay below it: every id is a Lisp fixnum.
pub const POPUP_LIMIT: u64 = 1 << 60;
const _: () = assert!(POPUP_BASE < POPUP_LIMIT, "a popup's id is a Lisp fixnum");
/// The frame socket's version, apart from the control socket's: 5 added
/// the popup widget's records, 6 the shared-memory ones ([`shm`]).
pub const FRAME_VERSION: u16 = 6;

#[must_use]
pub fn class() -> ClassRange { ClassRange::new(CLASS, NAME, VERSION..=VERSION) }
#[must_use]
pub fn frame_class() -> ClassRange { ClassRange::new(FRAME_CLASS, FRAME_NAME, FRAME_VERSION..=FRAME_VERSION) }

/// The helper's exit statuses before it can speak, which the session turns
/// into the plain "what to install" message. The dynamic loader exits 127
/// when libcef or one of its libraries is missing.
pub mod exit {
    /// The libcef found does not serve the API version the helper was built for.
    pub const ABI: i32 = 3;
    /// libcef refused to initialise (the profile is locked, the sandbox is
    /// missing, ...); stderr says which.
    pub const INIT: i32 = 4;
    /// The arguments or descriptors were not what the session passes.
    pub const USAGE: i32 = 2;
    /// The dynamic loader could not load libcef or a library it needs.
    pub const LOADER: i32 = 127;
}

/// How a page moves through its history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Go {
    Back,
    Forward,
    Reload,
    Stop,
}

impl Go {
    fn code(self) -> u8 {
        match self {
            Go::Back => 0,
            Go::Forward => 1,
            Go::Reload => 2,
            Go::Stop => 3,
        }
    }
    fn of(code: u8) -> Result<Self, Error> {
        Ok(match code {
            0 => Go::Back,
            1 => Go::Forward,
            2 => Go::Reload,
            3 => Go::Stop,
            _ => return Err(Error::Truncated),
        })
    }
}

/// A page's size in device pixels and the scale of the window showing it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
}

impl Viewport {
    fn write(self, w: Writer) -> Writer { w.u32(self.width).u32(self.height).u32(self.scale.to_bits()) }
    fn read(r: &mut Reader<'_>) -> Result<Self, Error> { Ok(Self { width: r.u32()?, height: r.u32()?, scale: f32::from_bits(r.u32()?) }) }
}

/// What a session sends on the control socket.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Open page ID at URL. Hidden pages paint nothing until shown. LOAD
    /// (here and below) is the page's load serial as of this request.
    Open { page: u64, url: String, viewport: Viewport, hidden: bool, load: u32 },
    Navigate { page: u64, url: String, load: u32 },
    Go { page: u64, go: Go, load: u32 },
    Resize { page: u64, viewport: Viewport },
    Hidden { page: u64, hidden: bool },
    Focus { page: u64, focused: bool },
    /// Call the debugging protocol (CDP) on the page: METHOD with PARAMS, a JSON
    /// object. The answer is a [`Push::Reply`] with the same REQUEST.
    Call { page: u64, request: u64, method: String, params: String },
    Close { page: u64 },
    /// Close every page and end the helper.
    Shutdown,
    /// The display a helper with a frame socket renders for: the DRM render
    /// node (its `dev_t`) of the GPU that imports the frames, and the
    /// DMA-BUF formats that GPU can sample, as (fourcc, modifier). Such a
    /// helper reads this before anything else and before it starts CEF: its
    /// private Wayland endpoint advertises exactly these.
    Display { render_node: u64, formats: Vec<(u32, u64)> },
    /// One press of a key on the page, down and up: KEY is its Windows
    /// key code (Chromium's `VKEY_*`), MODS its [`modifier`] bits, TEXT
    /// what it types (empty for a key that types nothing), and COMMANDS
    /// any Chromium editing commands the press runs (empty for a plain
    /// key).
    Key { page: u64, key: u16, mods: u8, text: String, commands: Vec<String> },
    /// TEXT typed into the page's focused element at once, as an input
    /// method commits it.
    Text { page: u64, text: String },
    /// The pointer did ACTION at (X, Y) of the page's view, in CSS pixels,
    /// with MODS its [`modifier`] bits.
    Mouse { page: u64, action: Mouse, x: i32, y: i32, mods: u8 },
    /// The answer to [`Push::Prompt`] PROMPT: OK with VALUES, or not
    /// (cancel, deny), as [`prompt`] says. An answer to a prompt the helper
    /// no longer holds is dropped.
    PromptReply { prompt: u64, ok: bool, values: Vec<String> },
    /// Do ACTION to download DOWNLOAD.
    Download { download: u32, action: DownloadAction },
    /// A step of the input method's composition on the page's focused
    /// element ([`ime`]).
    Ime { page: u64, ime: Ime },
    /// The pages pages open take ids from BASE + 1 on, BASE a multiple of
    /// [`POPUP_BASE`] below [`POPUP_LIMIT`]: each helper the session starts
    /// gets a new one first, so no id names pages of two helpers.
    PopupIds { base: u64 },
}

/// A mouse button, as CEF numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

impl Button {
    fn code(self) -> u8 {
        match self {
            Button::Left => 0,
            Button::Middle => 1,
            Button::Right => 2,
        }
    }
    fn of(code: u8) -> Result<Self, Error> {
        Ok(match code {
            0 => Button::Left,
            1 => Button::Middle,
            2 => Button::Right,
            _ => return Err(Error::Truncated),
        })
    }
}

/// What the pointer did, in a [`Request::Mouse`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mouse {
    Move,
    /// BUTTON went down, the CLICKS-th time in a row (2 for a double click).
    Down { button: Button, clicks: u8 },
    Up { button: Button, clicks: u8 },
    /// The wheel turned by DX, DY CSS pixels; positive DY scrolls up, as
    /// CEF takes it.
    Wheel { dx: i32, dy: i32 },
    /// The pointer left the view.
    Leave,
}

impl Mouse {
    fn write(self, w: Writer) -> Writer {
        match self {
            Mouse::Move => w.u8(0),
            Mouse::Down { button, clicks } => w.u8(1).u8(button.code()).u8(clicks),
            Mouse::Up { button, clicks } => w.u8(2).u8(button.code()).u8(clicks),
            Mouse::Wheel { dx, dy } => w.u8(3).u32(dx.cast_unsigned()).u32(dy.cast_unsigned()),
            Mouse::Leave => w.u8(4),
        }
    }
    fn read(r: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(match r.u8()? {
            0 => Mouse::Move,
            1 => Mouse::Down { button: Button::of(r.u8()?)?, clicks: r.u8()? },
            2 => Mouse::Up { button: Button::of(r.u8()?)?, clicks: r.u8()? },
            3 => Mouse::Wheel { dx: r.u32()?.cast_signed(), dy: r.u32()?.cast_signed() },
            4 => Mouse::Leave,
            _ => return Err(Error::Truncated),
        })
    }
}

/// The modifier bits of a [`Request::Key`].
pub mod modifier {
    pub const SHIFT: u8 = 1;
    pub const CONTROL: u8 = 2;
    /// Alt, which Emacs calls Meta.
    pub const ALT: u8 = 4;
}

/// Request kinds. Each line: the body.
pub mod kind {
    /// page u64, url str, viewport, hidden u8, load u32.
    pub const OPEN: u16 = 1;
    /// page u64, url str, load u32.
    pub const NAVIGATE: u16 = 2;
    /// page u64, go u8, load u32.
    pub const GO: u16 = 3;
    /// page u64, viewport.
    pub const RESIZE: u16 = 4;
    /// page u64, hidden u8.
    pub const HIDDEN: u16 = 5;
    /// page u64, focused u8.
    pub const FOCUS: u16 = 6;
    /// page u64, request u64, method str, params str (JSON).
    pub const CALL: u16 = 7;
    /// page u64.
    pub const CLOSE: u16 = 8;
    /// No body.
    pub const SHUTDOWN: u16 = 9;
    /// render node u64, count u32, then count × (fourcc u32, modifier u64).
    pub const DISPLAY: u16 = 10;
    /// page u64, key u16, mods u8, text str, count u8, then count × str.
    pub const KEY: u16 = 11;
    /// page u64, text str.
    pub const TEXT: u16 = 12;
    /// page u64, action (tag u8: 0 move, 1 down and 2 up with button u8
    /// and clicks u8, 3 wheel with dx u32 and dy u32, 4 leave), x u32,
    /// y u32 (both two's complement), mods u8.
    pub const MOUSE: u16 = 13;
    /// prompt u64, ok u8, count u16, then count × str.
    pub const PROMPT_REPLY: u16 = 14;
    /// download u32, action u8 (0 cancel, 1 pause, 2 resume).
    pub const DOWNLOAD: u16 = 15;
    /// base u64.
    pub const POPUP_IDS: u16 = 16;
    /// page u64, then [`super::Ime`] (tag u8 and its fields).
    pub const IME: u16 = 17;

    /// Helper: cef version str, chromium version str, api version u32.
    /// Sent once, after libcef initialised.
    pub const READY: u16 = 20;
    /// Helper: page u64, then [`super::PageState`].
    pub const STATE: u16 = 21;
    /// Helper: page u64, event u8, status i64, load u32.
    pub const EVENT: u16 = 22;
    /// Helper: request u64, ok u8, result str (JSON, or an error message).
    pub const REPLY: u16 = 23;
    /// Helper: page u64, itself u8 (it closed itself). The page is gone; its id is free.
    pub const CLOSED: u16 = 24;
    /// Helper: page u64, prompt u64, then [`super::Ask`] (tag u8 and its fields).
    pub const PROMPT: u16 = 25;
    /// Helper: page u64, prompt u64. The page no longer waits on it.
    pub const PROMPT_GONE: u16 = 26;
    /// Helper: page u64, then [`super::Download`].
    pub const DOWNLOAD_STATE: u16 = 27;
    /// Helper: opener u64, page u64, url str, disposition u8 (0 popup,
    /// 1 foreground tab, 2 background tab, 3 new window).
    pub const POPUP_OPENED: u16 = 28;
    /// Helper: page u64, then bounds (0, or 1 and x, y, width, height,
    /// each u32 two's complement): where the page shows its composition.
    pub const IME_BOUNDS: u16 = 29;
}

impl Request {
    #[must_use]
    pub fn encode(&self) -> (u16, Vec<u8>) {
        let w = Writer::default();
        let (kind, w) = match self {
            Request::Open { page, url, viewport, hidden, load } => (kind::OPEN, viewport.write(w.u64(*page).str(url)).u8(u8::from(*hidden)).u32(*load)),
            Request::Navigate { page, url, load } => (kind::NAVIGATE, w.u64(*page).str(url).u32(*load)),
            Request::Go { page, go, load } => (kind::GO, w.u64(*page).u8(go.code()).u32(*load)),
            Request::Resize { page, viewport } => (kind::RESIZE, viewport.write(w.u64(*page))),
            Request::Hidden { page, hidden } => (kind::HIDDEN, w.u64(*page).u8(u8::from(*hidden))),
            Request::Focus { page, focused } => (kind::FOCUS, w.u64(*page).u8(u8::from(*focused))),
            Request::Call { page, request, method, params } => (kind::CALL, w.u64(*page).u64(*request).str(method).str(params)),
            Request::Close { page } => (kind::CLOSE, w.u64(*page)),
            Request::Shutdown => (kind::SHUTDOWN, w),
            Request::Display { render_node, formats } => {
                let count = u32::try_from(formats.len()).unwrap_or(u32::MAX);
                let w = formats.iter().take(count as usize).fold(w.u64(*render_node).u32(count), |w, (fourcc, modifier)| w.u32(*fourcc).u64(*modifier));
                (kind::DISPLAY, w)
            }
            Request::Key { page, key, mods, text, commands } => {
                let count = u8::try_from(commands.len()).unwrap_or(u8::MAX);
                let w = commands.iter().take(usize::from(count))
                    .fold(w.u64(*page).u16(*key).u8(*mods).str(text).u8(count), |w, command| w.str(command));
                (kind::KEY, w)
            }
            Request::Text { page, text } => (kind::TEXT, w.u64(*page).str(text)),
            Request::Mouse { page, action, x, y, mods } => {
                (kind::MOUSE, action.write(w.u64(*page)).u32(x.cast_unsigned()).u32(y.cast_unsigned()).u8(*mods))
            }
            Request::PromptReply { prompt, ok, values } => (kind::PROMPT_REPLY, prompt::write_values(w.u64(*prompt).u8(u8::from(*ok)), values)),
            Request::Download { download, action } => (kind::DOWNLOAD, w.u32(*download).u8(action.code())),
            Request::PopupIds { base } => (kind::POPUP_IDS, w.u64(*base)),
            Request::Ime { page, ime } => (kind::IME, ime.write(w.u64(*page))),
        };
        (kind, w.finish())
    }

    /// The request of KIND with PAYLOAD; `None` for a kind this version
    /// does not name.
    ///
    /// # Errors
    /// The payload is shorter than its kind's fields.
    pub fn decode(kind: u16, payload: &[u8]) -> Result<Option<Self>, Error> {
        let mut r = Reader(payload);
        Ok(Some(match kind {
            kind::OPEN => Request::Open { page: r.u64()?, url: r.str()?.to_owned(), viewport: Viewport::read(&mut r)?, hidden: r.u8()? != 0, load: r.u32()? },
            kind::NAVIGATE => Request::Navigate { page: r.u64()?, url: r.str()?.to_owned(), load: r.u32()? },
            kind::GO => Request::Go { page: r.u64()?, go: Go::of(r.u8()?)?, load: r.u32()? },
            kind::RESIZE => Request::Resize { page: r.u64()?, viewport: Viewport::read(&mut r)? },
            kind::HIDDEN => Request::Hidden { page: r.u64()?, hidden: r.u8()? != 0 },
            kind::FOCUS => Request::Focus { page: r.u64()?, focused: r.u8()? != 0 },
            kind::CALL => Request::Call { page: r.u64()?, request: r.u64()?, method: r.str()?.to_owned(), params: r.str()?.to_owned() },
            kind::CLOSE => Request::Close { page: r.u64()? },
            kind::SHUTDOWN => Request::Shutdown,
            kind::DISPLAY => {
                let (render_node, count) = (r.u64()?, r.u32()?);
                // Each entry is 12 bytes: a count the payload cannot hold is short.
                if (count as usize).saturating_mul(12) > r.0.len() {
                    return Err(Error::Truncated);
                }
                let formats = (0..count).map(|_| Ok((r.u32()?, r.u64()?))).collect::<Result<_, Error>>()?;
                Request::Display { render_node, formats }
            }
            kind::KEY => {
                let (page, key, mods, text, count) = (r.u64()?, r.u16()?, r.u8()?, r.str()?.to_owned(), r.u8()?);
                let commands = (0..count).map(|_| Ok(r.str()?.to_owned())).collect::<Result<_, Error>>()?;
                Request::Key { page, key, mods, text, commands }
            }
            kind::TEXT => Request::Text { page: r.u64()?, text: r.str()?.to_owned() },
            kind::MOUSE => Request::Mouse {
                page: r.u64()?, action: Mouse::read(&mut r)?, x: r.u32()?.cast_signed(), y: r.u32()?.cast_signed(), mods: r.u8()?,
            },
            kind::PROMPT_REPLY => Request::PromptReply { prompt: r.u64()?, ok: r.u8()? != 0, values: prompt::read_values(&mut r)? },
            kind::DOWNLOAD => Request::Download { download: r.u32()?, action: DownloadAction::of(r.u8()?)? },
            kind::POPUP_IDS => Request::PopupIds { base: r.u64()? },
            kind::IME => Request::Ime { page: r.u64()?, ime: Ime::read(&mut r)? },
            _ => return Ok(None),
        }))
    }
}

/// A page's state as the helper last saw it. The helper sends the whole
/// state whenever any of it changes, coalesced to one record per page per
/// turn of its loop. The flags are independent facts, one bit each on the
/// wire, not states of one machine.
#[derive(Clone, Debug, Default, PartialEq)]
#[expect(clippy::struct_excessive_bools, reason = "four independent page flags, as CEF reports them")]
pub struct PageState {
    pub url: String,
    pub title: String,
    pub loading: bool,
    /// 0.0 to 1.0.
    pub progress: f32,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    /// The focused element takes text: keys go to the page (Insert).
    pub editable_focus: bool,
}

impl PageState {
    fn write(&self, w: Writer) -> Writer {
        let flags = u8::from(self.loading) | u8::from(self.can_go_back) << 1 | u8::from(self.can_go_forward) << 2 | u8::from(self.editable_focus) << 3;
        w.str(&self.url).str(&self.title).u32(self.progress.to_bits()).u8(flags)
    }
    fn read(r: &mut Reader<'_>) -> Result<Self, Error> {
        let (url, title, progress, flags) = (r.str()?.to_owned(), r.str()?.to_owned(), f32::from_bits(r.u32()?), r.u8()?);
        Ok(Self { url, title, progress, loading: flags & 1 != 0, can_go_back: flags & 2 != 0, can_go_forward: flags & 4 != 0, editable_focus: flags & 8 != 0 })
    }
}

/// An edge in a page's life, as opposed to its state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageEvent {
    /// The main frame finished loading, with its HTTP STATUS (0 for none).
    LoadFinished,
    /// The main frame failed to load; STATUS is CEF's error code.
    LoadFailed,
    /// The page's renderer died; STATUS is its termination status.
    Crashed,
}

impl PageEvent {
    fn code(self) -> u8 {
        match self {
            PageEvent::LoadFinished => 0,
            PageEvent::LoadFailed => 1,
            PageEvent::Crashed => 2,
        }
    }
    fn of(code: u8) -> Option<Self> {
        Some(match code {
            0 => PageEvent::LoadFinished,
            1 => PageEvent::LoadFailed,
            2 => PageEvent::Crashed,
            _ => return None,
        })
    }
}

/// Where a page a page opened wants to be shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopupDisposition {
    /// `window.open` with window features: a small window, an OAuth login.
    Popup,
    /// A new tab the user looks at: a `target="_blank"` link.
    ForegroundTab,
    /// A new tab left behind: a middle click.
    BackgroundTab,
    NewWindow,
}

impl PopupDisposition {
    fn code(self) -> u8 {
        match self {
            PopupDisposition::Popup => 0,
            PopupDisposition::ForegroundTab => 1,
            PopupDisposition::BackgroundTab => 2,
            PopupDisposition::NewWindow => 3,
        }
    }
    fn of(code: u8) -> Option<Self> {
        Some(match code {
            0 => PopupDisposition::Popup,
            1 => PopupDisposition::ForegroundTab,
            2 => PopupDisposition::BackgroundTab,
            3 => PopupDisposition::NewWindow,
            _ => return None,
        })
    }
}

/// What the helper sends on the control socket.
#[derive(Clone, Debug, PartialEq)]
pub enum Push {
    Ready { cef: String, chromium: String, api: u32 },
    State { page: u64, state: PageState },
    /// LOAD is the serial of the load the event ends (a load's end), or of
    /// the load the page started last (a crash).
    Event { page: u64, event: PageEvent, status: i64, load: u32 },
    /// The answer to a [`Request::Call`]: OK with the result object as JSON,
    /// or not with the error's message.
    Reply { request: u64, ok: bool, result: String },
    /// PAGE is gone; ITSELF when the page closed itself (`window.close()`),
    /// not when the session closed it or the helper could not make it.
    Closed { page: u64, itself: bool },
    /// PAGE asks ASK and waits for the answer to PROMPT, a helper-wide id.
    Prompt { page: u64, prompt: u64, ask: Ask },
    /// PAGE no longer waits on PROMPT: it closed, moved on or crashed.
    PromptGone { page: u64, prompt: u64 },
    /// A download of PAGE changed.
    Download { page: u64, download: Download },
    /// OPENER opened PAGE, a page of its own, loading URL (empty for none
    /// yet), which wants to be shown as DISPOSITION says: it comes before
    /// anything else of PAGE's, whose first load's serial is 1.
    PopupOpened { opener: u64, page: u64, url: String, disposition: PopupDisposition },
    /// Where PAGE shows its composition's selection end now, or that it
    /// shows none.
    ImeBounds { page: u64, bounds: Option<ime::Bounds> },
}

impl Push {
    #[must_use]
    pub fn encode(&self) -> (u16, Vec<u8>) {
        let w = Writer::default();
        let (kind, w) = match self {
            Push::Ready { cef, chromium, api } => (kind::READY, w.str(cef).str(chromium).u32(*api)),
            Push::State { page, state } => (kind::STATE, state.write(w.u64(*page))),
            Push::Event { page, event, status, load } => (kind::EVENT, w.u64(*page).u8(event.code()).i64(*status).u32(*load)),
            Push::Reply { request, ok, result } => (kind::REPLY, w.u64(*request).u8(u8::from(*ok)).str(result)),
            Push::Closed { page, itself } => (kind::CLOSED, w.u64(*page).u8(u8::from(*itself))),
            Push::Prompt { page, prompt, ask } => (kind::PROMPT, ask.write(w.u64(*page).u64(*prompt))),
            Push::PromptGone { page, prompt } => (kind::PROMPT_GONE, w.u64(*page).u64(*prompt)),
            Push::Download { page, download } => (kind::DOWNLOAD_STATE, download.write(w.u64(*page))),
            Push::PopupOpened { opener, page, url, disposition } => (kind::POPUP_OPENED, w.u64(*opener).u64(*page).str(url).u8(disposition.code())),
            Push::ImeBounds { page, bounds } => (kind::IME_BOUNDS, ime::Bounds::write(*bounds, w.u64(*page))),
        };
        (kind, w.finish())
    }

    /// The push of KIND with PAYLOAD; `None` for a kind (or event) this
    /// version does not name.
    ///
    /// # Errors
    /// The payload is shorter than its kind's fields.
    pub fn decode(kind: u16, payload: &[u8]) -> Result<Option<Self>, Error> {
        let mut r = Reader(payload);
        Ok(Some(match kind {
            kind::READY => Push::Ready { cef: r.str()?.to_owned(), chromium: r.str()?.to_owned(), api: r.u32()? },
            kind::STATE => Push::State { page: r.u64()?, state: PageState::read(&mut r)? },
            kind::EVENT => {
                let page = r.u64()?;
                let Some(event) = PageEvent::of(r.u8()?) else { return Ok(None) };
                Push::Event { page, event, status: r.i64()?, load: r.u32()? }
            }
            kind::REPLY => Push::Reply { request: r.u64()?, ok: r.u8()? != 0, result: r.str()?.to_owned() },
            kind::CLOSED => Push::Closed { page: r.u64()?, itself: r.u8()? != 0 },
            kind::PROMPT => Push::Prompt { page: r.u64()?, prompt: r.u64()?, ask: Ask::read(&mut r)? },
            kind::PROMPT_GONE => Push::PromptGone { page: r.u64()?, prompt: r.u64()? },
            kind::DOWNLOAD_STATE => Push::Download { page: r.u64()?, download: Download::read(&mut r)? },
            kind::POPUP_OPENED => {
                let (opener, page, url) = (r.u64()?, r.u64()?, r.str()?.to_owned());
                let Some(disposition) = PopupDisposition::of(r.u8()?) else { return Ok(None) };
                Push::PopupOpened { opener, page, url, disposition }
            }
            kind::IME_BOUNDS => Push::ImeBounds { page: r.u64()?, bounds: ime::Bounds::read(&mut r)? },
            _ => return Ok(None),
        }))
    }
}

/// The frame socket's records. A page's popup widget (an open `<select>`
/// list, a picker) paints the same way as its view, at its place in the
/// view, and says when it closed.
pub mod frame {
    use romacs_record::{Error, Reader, Writer};

    /// Helper: one accelerated paint. Its plane descriptors ride beside
    /// the record, in plane order.
    pub const PAINT: u16 = 1;
    /// Display runtime: the paint SEQ was copied out; the helper may return
    /// CEF's buffer.
    pub const ACK: u16 = 2;
    /// Helper: one accelerated paint of a page's popup widget (an open
    /// `<select>` list, a date picker), a [`PopupPaint`], acked as a paint.
    /// Its plane descriptors ride beside it.
    pub const POPUP_PAINT: u16 = 3;
    /// Helper: a page's popup widget closed, [`hide`]; nothing answers it.
    pub const POPUP_HIDE: u16 = 4;
    /// Helper: a rectangle of a page's view in shared memory, a
    /// [`crate::shm::ShmView`], acked as a paint.
    pub const SHM_VIEW: u16 = 5;
    /// Helper: a page's popup widget in shared memory, a
    /// [`crate::shm::ShmPopup`], acked as a paint.
    pub const SHM_POPUP: u16 = 6;
    /// Display runtime: send the page's whole view next, [`crate::shm::whole`];
    /// it comes before the ack of the rectangle it could not place.
    pub const WHOLE: u16 = 7;

    /// One plane of a DMA-BUF, as `cef_accelerated_paint_info_t` gives it.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Plane {
        pub stride: u32,
        pub offset: u64,
        pub size: u64,
    }

    /// An accelerated paint of PAGE: WIDTH × HEIGHT device pixels in DRM
    /// FORMAT (a fourcc) with MODIFIER, and its planes.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Paint {
        pub page: u64,
        pub seq: u64,
        pub width: u32,
        pub height: u32,
        pub format: u32,
        pub modifier: u64,
        pub planes: Vec<Plane>,
    }

    /// At most this many planes, as CEF's paint info holds.
    pub const MAX_PLANES: usize = 4;

    impl Paint {
        #[must_use]
        pub fn encode(&self) -> Vec<u8> {
            let count = self.planes.iter().take(MAX_PLANES).fold(0_u8, |n, _| n + 1);
            let mut w = Writer::default().u64(self.page).u64(self.seq).u32(self.width).u32(self.height).u32(self.format).u64(self.modifier).u8(count);
            for plane in self.planes.iter().take(MAX_PLANES) {
                w = w.u32(plane.stride).u64(plane.offset).u64(plane.size);
            }
            w.finish()
        }

        /// # Errors
        /// The payload is shorter than its fields, or names more planes than
        /// [`MAX_PLANES`].
        pub fn decode(payload: &[u8]) -> Result<Self, Error> {
            let mut r = Reader(payload);
            let (page, seq, width, height, format, modifier, count) = (r.u64()?, r.u64()?, r.u32()?, r.u32()?, r.u32()?, r.u64()?, r.u8()?);
            if usize::from(count) > MAX_PLANES {
                return Err(Error::Truncated);
            }
            let planes = (0..count).map(|_| Ok(Plane { stride: r.u32()?, offset: r.u64()?, size: r.u64()? })).collect::<Result<_, Error>>()?;
            Ok(Self { page, seq, width, height, format, modifier, planes })
        }
    }

    /// A paint of a page's popup widget, whose top-left corner is at X, Y
    /// device pixels in the page's view; it may reach past the view.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct PopupPaint {
        pub x: i32,
        pub y: i32,
        pub paint: Paint,
    }

    impl PopupPaint {
        #[must_use]
        pub fn encode(&self) -> Vec<u8> {
            let mut bytes = Writer::default().u32(self.x.cast_unsigned()).u32(self.y.cast_unsigned()).finish();
            bytes.extend(self.paint.encode());
            bytes
        }

        /// # Errors
        /// As [`Paint::decode`], or the payload is shorter than the origin.
        pub fn decode(payload: &[u8]) -> Result<Self, Error> {
            let mut r = Reader(payload);
            let (x, y) = (r.u32()?.cast_signed(), r.u32()?.cast_signed());
            Ok(Self { x, y, paint: Paint::decode(r.0)? })
        }
    }

    /// Which part of a popup lands in its view: the rectangle SIZE at
    /// SOURCE in the popup goes to TARGET in the view.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Clip {
        pub source: (u32, u32),
        pub target: (u32, u32),
        pub size: (u32, u32),
    }

    /// The part of a POPUP (width, height) at ORIGIN that lies in a VIEW
    /// (width, height); `None` when none does.
    #[must_use]
    pub fn clip(origin: (i32, i32), popup: (u32, u32), view: (u32, u32)) -> Option<Clip> {
        let axis = |at: i32, length: u32, limit: u32| {
            let (start, end) = (i64::from(at).max(0), (i64::from(at) + i64::from(length)).min(i64::from(limit)));
            let source = u32::try_from(start - i64::from(at)).ok()?;
            Some((source, u32::try_from(start).ok()?, u32::try_from(end - start).ok().filter(|&n| n > 0)?))
        };
        let (sx, tx, width) = axis(origin.0, popup.0, view.0)?;
        let (sy, ty, height) = axis(origin.1, popup.1, view.1)?;
        Some(Clip { source: (sx, sy), target: (tx, ty), size: (width, height) })
    }

    /// The payload of PAGE's [`POPUP_HIDE`].
    #[must_use]
    pub fn hide(page: u64) -> Vec<u8> { Writer::default().u64(page).finish() }

    /// # Errors
    /// The payload is shorter than a hide.
    pub fn read_hide(payload: &[u8]) -> Result<u64, Error> { Reader(payload).u64() }

    #[must_use]
    pub fn ack(page: u64, seq: u64) -> Vec<u8> { Writer::default().u64(page).u64(seq).finish() }

    /// # Errors
    /// The payload is shorter than an ack.
    pub fn read_ack(payload: &[u8]) -> Result<(u64, u64), Error> {
        let mut r = Reader(payload);
        Ok((r.u64()?, r.u64()?))
    }
}

#[cfg(test)]
mod tests;

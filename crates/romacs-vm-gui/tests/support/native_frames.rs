//! Native frame harness: one editor on an isolated Wayland (`labwc` +
//! `wtype`) or X11 (`Xvfb` + `x11rb` XTEST) display, real native keys, marker
//! files from `tests/fixtures/native-frames.el`, and paint evidence by
//! frame id from `--trace-scene` and `ROMACS_PRESENT_TRACE`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use romacs_infra::display::DisplaySession;
use serde_json::Value;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{self, ConnectionExt as _, InputFocus, MapState, Window};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

const XK_SHIFT_L: u32 = 0xffe1;
const XK_CONTROL_L: u32 = 0xffe3;
const XK_ALT_L: u32 = 0xffe9;
const XK_RETURN: u32 = 0xff0d;
const XK_F6: u32 = 0xffc3;
const XK_F7: u32 = 0xffc4;
const XK_F8: u32 = 0xffc5;
const XK_F9: u32 = 0xffc6;
/// W-F12 asks labwc to close the focused window, as a user's binding would.
const LABWC_CONFIG: &str = concat!(
    "<labwc_config><core><xwayland>no</xwayland><gap>0</gap></core>",
    "<keyboard><keybind key=\"W-F5\"><action name=\"NextWindow\"/></keybind>",
    "<keybind key=\"W-F12\"><action name=\"Close\"/></keybind></keyboard>",
    "</labwc_config>",
);

#[derive(Clone, Copy)]
pub enum Key {
    Letter(char),
    Quit,
    Return,
    MakeFrame,
    DeleteFrame,
    /// The display server asks the focused window to close.
    CloseFocused,
    Cycle,
    /// M-: (`eval-expression`), Alt+Shift+semicolon as a user types it.
    EvalExpression,
    /// M-p in the minibuffer: `previous-history-element`.
    MetaP,
    F6,
    F7,
    F8,
    F9,
}

pub struct Guard(Child);

impl Guard {
    fn wait_bounded(&mut self, timeout: Duration, diag: impl FnOnce() -> String) {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.0.try_wait().expect("poll editor exit") {
                assert!(status.success(), "editor failed on shutdown: {status}\n{}", diag());
                return;
            }
            assert!(Instant::now() < deadline, "editor timed out shutting down\n{}", diag());
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct X11Driver {
    conn: RustConnection,
    screen: usize,
    min_keycode: u8,
    per_keycode: usize,
    keysyms: Vec<u32>,
}

impl X11Driver {
    fn connect(session: &DisplaySession) -> Self {
        let (display, authority) = super::display_test::x11_display_and_authority(session);
        let (conn, screen) = super::display_test::connect_x11(display, &authority).expect("connect isolated Xvfb");
        conn.xtest_get_version(2, 2).expect("query XTEST").reply().expect("XTEST available on Xvfb");
        let min_keycode = conn.setup().min_keycode;
        let count = conn.setup().max_keycode - min_keycode + 1;
        let map = conn.get_keyboard_mapping(min_keycode, count).expect("keyboard mapping").reply().expect("keymap reply");
        Self { conn, screen, min_keycode, per_keycode: usize::from(map.keysyms_per_keycode), keysyms: map.keysyms }
    }

    fn keycode(&self, keysym: u32) -> u8 {
        self.keycode_at(keysym, 0)
    }

    /// The keycode whose COLUMN (0 plain, 1 shifted) is KEYSYM.
    fn keycode_at(&self, keysym: u32, column: usize) -> u8 {
        assert!(self.per_keycode > 0, "empty X11 keymap");
        let offset = self.keysyms.chunks_exact(self.per_keycode).position(|c| c.get(column) == Some(&keysym))
            .unwrap_or_else(|| panic!("X11 keymap missing keysym {keysym:#x} in column {column}"));
        self.min_keycode + u8::try_from(offset).expect("keycode offset")
    }

    pub fn viewable_editor_windows(&self) -> Result<Vec<(Window, u32, u32)>, String> {
        let root = self.conn.setup().roots[self.screen].root;
        let tree = self.conn.query_tree(root).map_err(|e| format!("query_tree: {e}"))?
            .reply().map_err(|e| format!("query_tree reply: {e}"))?;
        let mut windows = Vec::new();
        for window in tree.children {
            let Some(attrs) = self.conn.get_window_attributes(window).ok().and_then(|c| c.reply().ok()) else { continue };
            if attrs.map_state != MapState::VIEWABLE { continue; }
            let Some(geom) = self.conn.get_geometry(window).ok().and_then(|c| c.reply().ok()) else { continue };
            let (w, h) = (u32::from(geom.width), u32::from(geom.height));
            if w >= 100 && h >= 100 { windows.push((window, w, h)); }
        }
        Ok(windows)
    }

    pub fn find_initial_window(&self, width: u32, timeout: Duration) -> Result<Window, String> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(win) = super::display_test::find_viewable_window(&self.conn, self.screen, width) {
                return Ok(win);
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err(format!("no single viewable {width}px X11 window; seen={:?}", self.viewable_editor_windows()))
    }

    pub fn wait_for_second_window(&self, first: Window, timeout: Duration) -> Result<Window, String> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(windows) = self.viewable_editor_windows()
                && windows.len() == 2
                && windows.iter().any(|(w, _, _)| *w == first)
                && let Some((second, _, _)) = windows.iter().find(|(w, _, _)| *w != first)
            {
                return Ok(*second);
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err(format!("expected two viewable X11 top-level windows (first={first:#x}); seen={:?}", self.viewable_editor_windows()))
    }

    pub fn wait_for_single_window(&self, only: Window, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(windows) = self.viewable_editor_windows() && windows.len() == 1 && windows[0].0 == only {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err(format!("expected only X11 window {only:#x} after delete-frame; seen={:?}", self.viewable_editor_windows()))
    }

    pub fn focus_window(&self, win: Window) {
        self.conn.set_input_focus(InputFocus::PARENT, win, x11rb::CURRENT_TIME).expect("focus").check().expect("focus check");
        let _ = self.conn.get_input_focus().expect("sync X11 focus").reply();
        thread::sleep(Duration::from_millis(10));
    }

    fn fake_key(&self, keycode: u8, pressed: bool) {
        let kind = if pressed { xproto::KEY_PRESS_EVENT } else { xproto::KEY_RELEASE_EVENT };
        self.conn.xtest_fake_input(kind, keycode, x11rb::CURRENT_TIME, x11rb::NONE, 0, 0, 0).expect("XTEST").check().expect("XTEST check");
        let _ = self.conn.get_input_focus().expect("sync X11").reply();
        thread::sleep(Duration::from_millis(6));
    }

    fn tap(&self, keysym: u32) {
        let code = self.keycode(keysym);
        self.fake_key(code, true);
        self.fake_key(code, false);
    }

    fn ctrl(&self, keysym: u32) {
        let ctrl = self.keycode(XK_CONTROL_L);
        self.fake_key(ctrl, true);
        self.tap(keysym);
        self.fake_key(ctrl, false);
    }

    fn meta(&self, keysym: u32, shifted: bool) {
        let (alt, shift) = (self.keycode(XK_ALT_L), self.keycode(XK_SHIFT_L));
        let code = self.keycode_at(keysym, usize::from(shifted));
        self.fake_key(alt, true);
        if shifted { self.fake_key(shift, true); }
        self.fake_key(code, true);
        self.fake_key(code, false);
        if shifted { self.fake_key(shift, false); }
        self.fake_key(alt, false);
    }

    /// ICCCM `WM_DELETE_WINDOW` to the focused window, as a window manager
    /// sends for its close button.
    fn close_focused(&self) {
        let focus = self.conn.get_input_focus().expect("input focus").reply().expect("input focus reply").focus;
        let editors = self.viewable_editor_windows();
        assert!(editors.as_ref().is_ok_and(|w| w.iter().any(|(win, _, _)| *win == focus)),
            "X11 focus {focus:#x} is no editor window; seen={editors:?}");
        let atom = |name: &[u8]| self.conn.intern_atom(false, name).expect("intern atom").reply().expect("atom reply").atom;
        let (protocols, delete) = (atom(b"WM_PROTOCOLS"), atom(b"WM_DELETE_WINDOW"));
        let event = xproto::ClientMessageEvent::new(32, focus, protocols, [delete, x11rb::CURRENT_TIME, 0, 0, 0]);
        self.conn.send_event(false, focus, xproto::EventMask::NO_EVENT, event)
            .expect("send WM_DELETE_WINDOW").check().expect("WM_DELETE_WINDOW check");
    }

    fn send(&self, key: Key) {
        match key {
            Key::Quit => self.ctrl(u32::from(b'g')),
            Key::Letter(ch) => self.tap(u32::from(ch)),
            Key::MakeFrame => { self.ctrl(u32::from(b'x')); self.tap(u32::from(b'5')); self.tap(u32::from(b'2')); }
            Key::DeleteFrame => { self.ctrl(u32::from(b'x')); self.tap(u32::from(b'5')); self.tap(u32::from(b'0')); }
            Key::Return => self.tap(XK_RETURN),
            Key::CloseFocused => self.close_focused(),
            Key::Cycle => unreachable!("X11 focuses a specific window"),
            Key::EvalExpression => self.meta(u32::from(b':'), true),
            Key::MetaP => self.meta(u32::from(b'p'), false),
            Key::F6 => self.tap(XK_F6),
            Key::F7 => self.tap(XK_F7),
            Key::F8 => self.tap(XK_F8),
            Key::F9 => self.tap(XK_F9),
        }
    }
}

pub enum Backend {
    Wayland { wtype: PathBuf, _seat_holder: Guard },
    X11(Box<X11Driver>),
}

impl Backend {
    fn class(&self) -> &'static str {
        match self {
            Self::Wayland { .. } => "GdkWaylandDisplay",
            Self::X11(_) => "GdkX11Display",
        }
    }

    fn display_name(&self, session: &DisplaySession) -> String {
        let key = match self { Self::Wayland { .. } => "WAYLAND_DISPLAY", Self::X11(_) => "DISPLAY" };
        session.env().iter().find_map(|(k, v)| (k == key).then(|| v.clone()))
            .unwrap_or_else(|| panic!("isolated session missing {key}"))
    }

    fn send(&self, root: &Path, session: &DisplaySession, key: Key) {
        match self {
            Self::Wayland { wtype, .. } => {
                let mut letter = [0u8; 4];
                let letter_ref: &str;
                let args: &[&str] = match key {
                    Key::Quit => &["-M", "ctrl", "g", "-m", "ctrl"],
                    Key::Letter(ch) => {
                        letter_ref = ch.encode_utf8(&mut letter);
                        std::slice::from_ref(&letter_ref)
                    }
                    Key::MakeFrame => &["-M", "ctrl", "x", "-m", "ctrl", "-d", "20", "5", "-d", "20", "2"],
                    Key::DeleteFrame => &["-M", "ctrl", "x", "-m", "ctrl", "-d", "20", "5", "-d", "20", "0"],
                    Key::Return => &["-k", "Return"],
                    Key::CloseFocused => &["-M", "logo", "-k", "F12", "-m", "logo"],
                    Key::Cycle => &["-M", "logo", "-k", "F5", "-m", "logo"],
                    Key::EvalExpression => &["-M", "alt", "-k", "colon", "-m", "alt"],
                    Key::MetaP => &["-M", "alt", "p", "-m", "alt"],
                    Key::F6 => &["-k", "F6"],
                    Key::F7 => &["-k", "F7"],
                    Key::F8 => &["-k", "F8"],
                    Key::F9 => &["-k", "F9"],
                };
                let out = session.isolated_command(root, "timeout").expect("wtype cmd")
                    .arg("10").arg(wtype).args(args).output().expect("run wtype");
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(out.status.success() && stderr.trim().is_empty(),
                    "wtype {args:?} failed ({}): {}", out.status, stderr.trim());
            }
            Self::X11(x) => x.send(key),
        }
    }
}

pub fn start_wayland(root: &Path) -> Option<(DisplaySession, Backend)> {
    let Some((session, wtype)) = super::display_test::start_labwc_or_skip(root, LABWC_CONFIG) else {
        assert!(std::env::var_os("ROMACS_DISPLAY_TOOLS").is_none(),
            "Wayland display tools missing in configured run (ROMACS_DISPLAY_TOOLS is set)");
        return None;
    };
    let holder = session.isolated_command(root, &wtype.to_string_lossy()).expect("wtype seat holder")
        .args(["-s", "120000", "-k", "Shift_L"]).stdout(Stdio::null()).stderr(Stdio::null())
        .spawn().expect("spawn wtype seat holder");
    thread::sleep(Duration::from_millis(200));
    Some((session, Backend::Wayland { wtype, _seat_holder: Guard(holder) }))
}

pub fn start_x11(root: &Path) -> Option<(DisplaySession, Backend)> {
    let Some(session) = super::display_test::start_xvfb_or_skip(root) else {
        assert!(std::env::var_os("ROMACS_TEST_WTYPE").is_none() && std::env::var_os("ROMACS_TEST_LABWC").is_none(),
            "X11 display tools (Xvfb) missing in configured display run");
        return None;
    };
    let driver = X11Driver::connect(&session);
    Some((session, Backend::X11(Box::new(driver))))
}

#[derive(Default)]
struct RenderEvidence {
    submitted_by_frame: BTreeMap<u64, BTreeSet<u64>>,
    rows_by_frame_pres: BTreeMap<(u64, u64), Vec<String>>,
    paint_by_frame: BTreeMap<u64, BTreeSet<u64>>,
    presented_by_frame: BTreeMap<u64, BTreeSet<u64>>,
}

impl RenderEvidence {
    fn collect(log_path: &Path, trace_path: &Path) -> Self {
        let mut evidence = Self::default();
        if let Ok(log) = std::fs::read_to_string(log_path) {
            for line in log.lines() { evidence.parse_log_line(line); }
        }
        if let Ok(trace) = std::fs::read_to_string(trace_path) {
            for line in trace.lines() { evidence.parse_trace_line(line); }
        }
        evidence
    }

    fn parse_log_line(&mut self, line: &str) {
        if !line.starts_with('{') { return; }
        let Ok(value) = serde_json::from_str::<Value>(line) else { return };
        match value.get("diagnostic").and_then(Value::as_str) {
            Some("submitted-scene") => self.parse_submitted_scene(&value),
            Some("paint" | "prompt-drawn" | "prompt-paint") => {
                if value["diagnostic"] == "prompt-paint" && value["drawn"] != true { return; }
                if let Some(pres) = value.get("presentation").and_then(Value::as_u64).filter(|&p| p > 0)
                    && let Some(frame) = value.get("frame").and_then(Value::as_u64).filter(|&f| f > 0)
                {
                    self.paint_by_frame.entry(frame).or_default().insert(pres);
                }
            }
            _ => {}
        }
    }

    fn parse_submitted_scene(&mut self, value: &Value) {
        let Some(pres) = value.get("presentation").and_then(Value::as_u64).filter(|&p| p > 0) else { return };
        let Some(root) = value.get("frame").and_then(Value::as_u64).filter(|&f| f > 0) else { return };
        self.submitted_by_frame.entry(root).or_default().insert(pres);
        let Some(glyphs) = value.get("glyphs").and_then(Value::as_array) else { return };
        let mut chars_by_frame: BTreeMap<u64, Vec<(f64, f64, &str)>> = BTreeMap::new();
        for glyph in glyphs {
            let Some(frame) = glyph.get("frame").and_then(Value::as_u64).filter(|&f| f > 0) else { continue };
            if glyph.get("role").and_then(Value::as_str) == Some("Text")
                && let (Some(x), Some(y), Some(ch)) = (
                    glyph.get("x").and_then(Value::as_f64),
                    glyph.get("y").and_then(Value::as_f64),
                    glyph.get("char").and_then(Value::as_str),
                )
            {
                chars_by_frame.entry(frame).or_default().push((y, x, ch));
            }
        }
        // Minibuffer child frames are drawn by their native root, in
        // this exact presentation. Keep each child's text rows separate.
        for mut items in chars_by_frame.into_values() {
            items.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
            self.rows_by_frame_pres.entry((root, pres)).or_default().extend(group_rows(&items));
        }
    }

    fn parse_trace_line(&mut self, line: &str) {
        let Ok(value) = serde_json::from_str::<Value>(line) else { return };
        if value.get("stage").and_then(Value::as_str) == Some("present")
            && let (Some(frame), Some(pres)) = (
                value.get("frame").and_then(Value::as_u64).filter(|&f| f > 0),
                value.get("presentation").and_then(Value::as_u64).filter(|&p| p > 0),
            )
        {
            self.presented_by_frame.entry(frame).or_default().insert(pres);
        }
    }

    fn frame_rendered(&self, frame_id: u64, required_text: Option<&str>) -> bool {
        let Some(presented) = self.presented_by_frame.get(&frame_id).filter(|s| !s.is_empty()) else { return false };
        let Some(submitted) = self.submitted_by_frame.get(&frame_id).filter(|s| !s.is_empty()) else { return false };
        let Some(painted) = self.paint_by_frame.get(&frame_id) else { return false };
        submitted.intersection(presented).any(|p| {
            painted.contains(p) && required_text.is_none_or(|needle| {
                self.rows_by_frame_pres.get(&(frame_id, *p))
                    .is_some_and(|rows| rows.iter().any(|row| row.contains(needle)))
            })
        })
    }

    fn summary(&self) -> String {
        let latest_rows: BTreeMap<u64, Vec<String>> = self.submitted_by_frame.iter()
            .filter_map(|(&frame, pres)| {
                let &last = pres.iter().next_back()?;
                let rows = self.rows_by_frame_pres.get(&(frame, last))?.iter().take(2).cloned().collect();
                Some((frame, rows))
            }).collect();
        format!(
            "presented_by_frame={:?}\nsubmitted_by_frame={:?}\npaint_by_frame={:?}\nlatest_rows={:?}",
            self.presented_by_frame, self.submitted_by_frame, self.paint_by_frame, latest_rows
        )
    }
}

fn group_rows(items: &[(f64, f64, &str)]) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    let mut current_y: Option<f64> = None;
    for &(y, _, ch) in items {
        if current_y.is_none_or(|prev| (y - prev).abs() >= 1.0) {
            rows.push(String::new());
            current_y = Some(y);
        }
        if let Some(row) = rows.last_mut() { row.push_str(ch); }
    }
    rows
}

fn bounded_log_tail(log_path: &Path, max_lines: usize) -> String {
    let Ok(raw) = std::fs::read_to_string(log_path) else { return "<no editor.log>".to_owned() };
    let summarized: Vec<String> = raw.lines().map(|line| {
        if line.starts_with('{')
            && line.contains("\"submitted-scene\"")
            && let Ok(v) = serde_json::from_str::<Value>(line)
        {
            let pres = v.get("presentation").and_then(Value::as_u64).unwrap_or(0);
            let frames: BTreeSet<u64> = v.get("glyphs").and_then(Value::as_array)
                .into_iter().flatten().filter_map(|g| g.get("frame").and_then(Value::as_u64)).collect();
            return format!("submitted-scene(presentation={pres}, frames={frames:?})");
        }
        line.chars().take(240).collect()
    }).collect();
    let start = summarized.len().saturating_sub(max_lines);
    summarized[start..].join("\n")
}

pub struct Session {
    _dir: tempfile::TempDir,
    root: PathBuf,
    display: DisplaySession,
    backend: Backend,
    editor: Guard,
    log: PathBuf,
    present_trace: PathBuf,
    pub label: &'static str,
}

impl Session {
    pub fn launch(
        label: &'static str,
        scenario: &str,
        start: fn(&Path) -> Option<(DisplaySession, Backend)>,
    ) -> Option<Self> {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let (display, backend) = start(&root)?;
        let fixture = romacs_infra::crate_root!().join("tests/fixtures/native-frames.el");
        let log = root.join("editor.log");
        let present_trace = root.join("present-trace.jsonl");
        let file = std::fs::File::create(&log).expect("editor log");
        let child = display
            .isolated_command(&root, super::display_test::editor_binary().to_str().expect("editor path"))
            .expect("editor command")
            .args(["-Q", "--loadup", "--trace-scene", "--geometry", "640x480"])
            .args(if scenario == "server" { &["--serve", "frameproof", "--serve-frame"][..] } else { &[] })
            .arg("-l")
            .arg(fixture)
            .env("ROMACS_RUNTIME_ROOT", romacs_infra::workspace_root())
            .env("ROMACS_WORLD", "off")
            .env("ROMACS_DIAGNOSTICS", "1")
            .env("ROMACS_PRESENT_TRACE", &present_trace)
            .env("ROMACS_NATIVE_FRAMES_DIR", &root)
            .env("ROMACS_NATIVE_FRAMES_SCENARIO", scenario)
            .env("ROMACS_NATIVE_FRAMES_CLASS", backend.class())
            .env("ROMACS_NATIVE_FRAMES_DISPLAY", backend.display_name(&display))
            .stdout(file.try_clone().expect("clone log"))
            .stderr(file)
            .spawn()
            .expect("spawn romacs-vm-gui");
        Some(Self { _dir: dir, root, display, backend, editor: Guard(child), log, present_trace, label })
    }

    pub fn diagnostics(&self) -> String {
        let err_marker = std::fs::read_to_string(self.root.join("error"))
            .map(|text| format!("lisp_error:\n{text}")).unwrap_or_default();
        let evidence = RenderEvidence::collect(&self.log, &self.present_trace);
        format!("[{}]\n{err_marker}{}\neditor.log (tail):\n{}",
            self.label, evidence.summary(), bounded_log_tail(&self.log, 25))
    }

    pub fn send(&self, key: Key) {
        self.backend.send(&self.root, &self.display, key);
    }

    pub fn x11(&self) -> Option<&X11Driver> {
        match &self.backend { Backend::X11(x) => Some(x), Backend::Wayland { .. } => None }
    }

    fn check_alive_and_no_error(&mut self, waiting_for: &str) {
        if let Ok(err) = std::fs::read_to_string(self.root.join("error")) {
            panic!("{}: Lisp error while waiting for {waiting_for}:\n{err}\n{}", self.label, self.diagnostics());
        }
        if let Ok(Some(status)) = self.editor.0.try_wait() {
            panic!("{}: editor exited ({status}) while waiting for {waiting_for}\n{}", self.label, self.diagnostics());
        }
    }

    pub fn wait_kv(&mut self, name: &str, timeout: Duration) -> BTreeMap<String, String> {
        self.try_wait_kv(name, timeout).unwrap_or_else(|| {
            panic!("{}: timed out after {timeout:?} waiting for {name}\n{}", self.label, self.diagnostics())
        })
    }

    /// Marker NAME once written within TIMEOUT, else None; a zero TIMEOUT
    /// reads it once.
    pub fn try_wait_kv(&mut self, name: &str, timeout: Duration) -> Option<BTreeMap<String, String>> {
        let path = self.root.join(name);
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(text) = std::fs::read_to_string(&path) { return Some(parse_kv(&text)); }
            self.check_alive_and_no_error(name);
            if Instant::now() >= deadline { return None; }
            thread::sleep(Duration::from_millis(15));
        }
    }

    /// Create the empty file NAME a fixture's child waits for.
    pub fn open_gate(&self, name: &str) {
        std::fs::write(self.root.join(name), "").expect("open gate");
    }

    pub fn wait_rendered(&mut self, frame_id: u64, required_text: Option<&str>, timeout: Duration) {
        let label = format!("rendered frame {frame_id} ({required_text:?})");
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if RenderEvidence::collect(&self.log, &self.present_trace).frame_rendered(frame_id, required_text) {
                return;
            }
            self.check_alive_and_no_error(&label);
            thread::sleep(Duration::from_millis(20));
        }
        panic!("{}: timed out after {timeout:?} waiting for {label}\n{}", self.label, self.diagnostics());
    }

    pub fn assert_single_result(&self, frame: u64, text: &str) {
        let evidence = RenderEvidence::collect(&self.log, &self.present_trace);
        assert!(evidence.frame_rendered(frame, Some(text)));
        for (&(id, pres), rows) in &evidence.rows_by_frame_pres {
            if id == frame && evidence.paint_by_frame[&frame].contains(&pres)
                && evidence.presented_by_frame[&frame].contains(&pres)
            {
                let copies: usize = rows.iter().map(|row| row.matches(text).count()).sum();
                assert!(copies <= 1, "frame {id} presentation {pres} displayed {copies} results: {rows:?}");
            }
        }
    }

    pub fn assert_title(&self, id: u64, buffer: &str) {
        let expected = format!("Test: {buffer}");
        let log = std::fs::read_to_string(&self.log).expect("editor log");
        let titles: Vec<Value> = log.lines().filter(|l| l.contains("window_title"))
            .filter_map(|line| serde_json::from_str(line).ok()).collect();
        assert!(titles.iter().any(|t| t["frame"] == id && t["window_title"] == expected),
            "{}: expected {expected:?} on frame {id}, got {titles:?}", self.label);
    }

    pub fn shutdown(&mut self) {
        self.send(Key::F9);
        let (log, trace, label) = (self.log.clone(), self.present_trace.clone(), self.label);
        self.editor.wait_bounded(Duration::from_secs(5), || {
            format!("[{label}]\n{}\neditor.log (tail):\n{}",
                RenderEvidence::collect(&log, &trace).summary(), bounded_log_tail(&log, 25))
        });
    }
}

fn parse_kv(text: &str) -> BTreeMap<String, String> {
    text.lines().filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned()))).collect()
}

pub fn kv_u64(map: &BTreeMap<String, String>, key: &str) -> u64 {
    map.get(key).and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("missing integer {key:?} in {map:?}"))
}

pub fn kv_str<'a>(map: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    map.get(key).unwrap_or_else(|| panic!("missing key {key:?} in {map:?}")).as_str()
}

#[test]
fn prompt_draws_can_finish_during_submission_or_on_a_later_read() {
    let mut trace = RenderEvidence::default();
    trace.parse_log_line(r#"{"diagnostic":"prompt-paint","frame":1,"presentation":22,"drawn":false}"#);
    trace.parse_log_line(r#"{"diagnostic":"prompt-paint","frame":3,"presentation":23,"drawn":true}"#);
    assert!(!trace.paint_by_frame.contains_key(&1));
    trace.parse_log_line(r#"{"diagnostic":"prompt-drawn","frame":1,"presentation":22}"#);
    assert_eq!(trace.paint_by_frame[&1], BTreeSet::from([22]));
    assert_eq!(trace.paint_by_frame[&3], BTreeSet::from([23]));
}

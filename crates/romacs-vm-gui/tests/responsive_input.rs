//! Buffer responsiveness, file editing, worker evaluation and cancellation on
//! isolated Wayland (`labwc` + `wtype`) and X11 (`Xvfb` + `x11rb` XTEST) displays.
//!
//! Never touches or inherits the host's live display.

#![cfg(target_os = "linux")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use romacs_infra::display::DisplaySession;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{self, ConnectionExt as _, InputFocus};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

#[path = "support/display_test.rs"]
mod display_test;

const XK_SHIFT_L: u32 = 0xffe1;
const XK_CONTROL_L: u32 = 0xffe3;
const XK_ALT_L: u32 = 0xffe9;
const XK_TAB: u32 = 0xff09;
const XK_RETURN: u32 = 0xff0d;
const XK_F7: u32 = 0xffc4;
const XK_F8: u32 = 0xffc5;
const XK_F9: u32 = 0xffc6;

#[derive(Clone, Copy)]
enum Key {
    F7,
    F8,
    F9,
    OtherWindow,
    FindFile,
    SaveBuffer,
    SwitchBuffer,
    EvalExpression,
    MetaP,
    Tab,
    Return,
    Text(&'static str),
    LetterZ,
    CtrlG,
}

struct Guard(Child);

impl Guard {
    fn wait_bounded(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.0.try_wait().expect("wait for editor") {
                assert!(status.success(), "editor failed on shutdown: {status}");
                return;
            }
            assert!(Instant::now() < deadline, "editor failed to exit");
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

struct X11Keys {
    conn: RustConnection,
    screen: usize,
    min_keycode: u8,
    per_keycode: usize,
    keysyms: Vec<u32>,
    focused: bool,
}

impl X11Keys {
    fn connect(session: &DisplaySession) -> Self {
        let (display, authority) = display_test::x11_display_and_authority(session);
        let (conn, screen) = display_test::connect_x11(display, &authority).expect("connect isolated Xvfb");
        conn.xtest_get_version(2, 2).expect("query XTEST").reply().expect("XTEST available on Xvfb");
        let min_keycode = conn.setup().min_keycode;
        let count = conn.setup().max_keycode - min_keycode + 1;
        let map = conn.get_keyboard_mapping(min_keycode, count).expect("keyboard mapping").reply().expect("keyboard mapping reply");
        Self { conn, screen, min_keycode, per_keycode: usize::from(map.keysyms_per_keycode), keysyms: map.keysyms, focused: false }
    }

    fn keycode(&self, keysym: u32) -> u8 {
        self.keycode_at(keysym, 0)
    }

    fn keycode_at(&self, keysym: u32, column: usize) -> u8 {
        assert!(self.per_keycode > 0, "empty X11 keymap");
        let offset = self.keysyms
            .chunks_exact(self.per_keycode)
            .position(|chunk| chunk.get(column) == Some(&keysym))
            .unwrap_or_else(|| panic!("X11 keymap missing keysym {keysym:#x} in column {column}"));
        self.min_keycode + u8::try_from(offset).expect("keycode offset")
    }

    fn focus(&mut self, width: u32) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(win) = display_test::find_viewable_window(&self.conn, self.screen, width) {
                self.conn.set_input_focus(InputFocus::PARENT, win, x11rb::CURRENT_TIME).expect("focus").check().expect("focus check");
                let _ = self.conn.get_input_focus().expect("sync").reply();
                self.focused = true;
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("X11: no single viewable {width}px editor window to focus");
    }

    fn fake_key(&self, keycode: u8, pressed: bool) {
        let kind = if pressed { xproto::KEY_PRESS_EVENT } else { xproto::KEY_RELEASE_EVENT };
        self.conn.xtest_fake_input(kind, keycode, x11rb::CURRENT_TIME, x11rb::NONE, 0, 0, 0).expect("XTEST FakeInput").check().expect("XTEST check");
        let _ = self.conn.get_input_focus().expect("sync").reply();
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
        let alt = self.keycode(XK_ALT_L);
        let shift = self.keycode(XK_SHIFT_L);
        let code = self.keycode_at(keysym, usize::from(shifted));
        self.fake_key(alt, true);
        if shifted { self.fake_key(shift, true); }
        self.fake_key(code, true);
        self.fake_key(code, false);
        if shifted { self.fake_key(shift, false); }
        self.fake_key(alt, false);
    }

    fn send(&mut self, key: Key, width: u32) {
        if !self.focused {
            self.focus(width);
        }
        match key {
            Key::F7 => self.tap(XK_F7),
            Key::F8 => self.tap(XK_F8),
            Key::F9 => self.tap(XK_F9),
            Key::OtherWindow => {
                self.ctrl(u32::from(b'x'));
                self.tap(u32::from(b'o'));
            }
            Key::FindFile => {
                self.ctrl(u32::from(b'x'));
                self.ctrl(u32::from(b'f'));
            }
            Key::SaveBuffer => {
                self.ctrl(u32::from(b'x'));
                self.ctrl(u32::from(b's'));
            }
            Key::SwitchBuffer => {
                self.ctrl(u32::from(b'x'));
                self.tap(u32::from(b'b'));
            }
            Key::EvalExpression => self.meta(u32::from(b':'), true),
            Key::MetaP => self.meta(u32::from(b'p'), false),
            Key::Tab => self.tap(XK_TAB),
            Key::Return => self.tap(XK_RETURN),
            Key::Text(text) => {
                for byte in text.bytes() {
                    self.tap(u32::from(byte));
                }
            }
            Key::LetterZ => self.tap(u32::from(b'z')),
            Key::CtrlG => self.ctrl(u32::from(b'g')),
        }
    }
}

enum Keys {
    Wayland { wtype: PathBuf, _seat_holder: Guard },
    X11(Box<X11Keys>),
}

impl Keys {
    fn send(&mut self, root: &Path, session: &DisplaySession, key: Key, width: u32) {
        match self {
            Self::Wayland { wtype, .. } => {
                let typed;
                let args: &[&str] = match key {
                    Key::F7 => &["-k", "F7"],
                    Key::F8 => &["-k", "F8"],
                    Key::F9 => &["-k", "F9"],
                    Key::OtherWindow => &["-M", "ctrl", "x", "-m", "ctrl", "-d", "20", "o"],
                    Key::FindFile => &["-M", "ctrl", "x", "-m", "ctrl", "-d", "20", "-M", "ctrl", "f", "-m", "ctrl"],
                    Key::SaveBuffer => &["-M", "ctrl", "x", "-m", "ctrl", "-d", "20", "-M", "ctrl", "s", "-m", "ctrl"],
                    Key::SwitchBuffer => &["-M", "ctrl", "x", "-m", "ctrl", "-d", "20", "b"],
                    Key::EvalExpression => &["-M", "alt", "-k", "colon", "-m", "alt"],
                    Key::MetaP => &["-M", "alt", "p", "-m", "alt"],
                    Key::Tab => &["-k", "Tab"],
                    Key::Return => &["-k", "Return"],
                    Key::Text(text) => {
                        typed = ["-d", "10", "--", text];
                        &typed
                    }
                    Key::LetterZ => &["z"],
                    Key::CtrlG => &["-M", "ctrl", "g", "-m", "ctrl"],
                };
                let out = session.isolated_command(root, "timeout").expect("wtype cmd").arg("10").arg(wtype).args(args).output().expect("run wtype");
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(out.status.success() && stderr.trim().is_empty(), "wtype {args:?} failed ({}): {}", out.status, stderr.trim());
            }
            Self::X11(x) => x.send(key, width),
        }
    }
}

fn start_wayland(root: &Path) -> Option<(DisplaySession, Keys)> {
    let config = concat!(
        "<labwc_config><core><xwayland>no</xwayland><gap>0</gap></core>",
        "<windowRules><windowRule identifier=\"*\" serverDecoration=\"no\">",
        "<action name=\"Maximize\"/></windowRule></windowRules></labwc_config>",
    );
    let (session, wtype) = display_test::start_labwc_or_skip(root, config)?;
    let holder = session
        .isolated_command(root, &wtype.to_string_lossy())
        .expect("wtype seat holder")
        .args(["-s", "60000", "-k", "Shift_L"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn wtype seat holder");
    thread::sleep(Duration::from_millis(200));
    Some((session, Keys::Wayland { wtype, _seat_holder: Guard(holder) }))
}

fn start_x11(root: &Path) -> Option<(DisplaySession, Keys)> {
    let session = display_test::start_xvfb_or_skip(root)?;
    let keys = X11Keys::connect(&session);
    Some((session, Keys::X11(Box::new(keys))))
}

struct Session {
    _dir: tempfile::TempDir,
    root: PathBuf,
    display: DisplaySession,
    keys: Keys,
    editor: Guard,
    log: PathBuf,
    width: u32,
}

impl Session {
    fn launch(mode: &str, start: fn(&Path) -> Option<(DisplaySession, Keys)>) -> Option<Self> {
        let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
        let root = dir.path().to_path_buf();
        if mode.starts_with("journey-") {
            let journey = root.join("journey");
            std::fs::create_dir_all(&journey).expect("journey dir");
            std::fs::write(journey.join("journey-target.txt"), "orig-line\n").expect("journey target");
            std::fs::write(journey.join("other-entry.txt"), "other\n").expect("journey distractor");
        }
        let probe_bin = (mode == "ffap-order").then(|| write_gxx_probe(&root));
        let (display, keys) = start(&root)?;
        let fixture = romacs_infra::crate_root!().join("tests/fixtures/responsive-input.el");
        let log = root.join("editor.log");
        let file = std::fs::File::create(&log).expect("editor log");
        let mut cmd = display
            .isolated_command(&root, display_test::editor_binary().to_str().expect("editor path"))
            .expect("editor cmd");
        cmd.args(["-Q", "--loadup", "--geometry", "800x600", "-l"])
            .arg(fixture)
            .env("ROMACS_RUNTIME_ROOT", romacs_infra::workspace_root())
            .env("ROMACS_WORLD", "off")
            .env("ROMACS_RESP_DIR", &root)
            .env("ROMACS_RESP_MODE", mode)
            .stdout(file.try_clone().expect("clone log"))
            .stderr(file);
        if let Some(bin) = probe_bin {
            let path = std::env::var("PATH").unwrap_or_default();
            cmd.env("PATH", format!("{}:{path}", bin.display()));
        }
        if mode.starts_with("journey-") || mode == "ffap-order" || mode == "filter-order" {
            cmd.arg("--trace-scene");
        }
        let child = cmd.spawn().expect("spawn romacs-vm-gui");
        let mut session = Self { _dir: dir, root, display, keys, editor: Guard(child), log, width: 0 };
        session.width = session.wait_file("ready", Duration::from_secs(25)).trim().parse().expect("frame width");
        Some(session)
    }

    fn send(&mut self, key: Key) {
        self.keys.send(&self.root, &self.display, key, self.width);
    }

    fn wait_file(&mut self, name: &str, timeout: Duration) -> String {
        let path = self.root.join(name);
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(&path) {
                return text;
            }
            if let Ok(Some(status)) = self.editor.0.try_wait() {
                let log = std::fs::read_to_string(&self.log).unwrap_or_default();
                panic!("editor exited ({status}) while waiting for {name}\n{log}");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let log = std::fs::read_to_string(&self.log).unwrap_or_default();
        panic!("timed out after {timeout:?} waiting for {name}\n{log}");
    }

    fn wait_marker_before_a_ends(&mut self, label: &str, mode: &str, name: &str, timeout: Duration) {
        let marker = self.root.join(name);
        let result = self.root.join("a-result");
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if marker.exists() {
                assert!(!result.exists(), "{label}/{mode}: A ended before keys were injected");
                return;
            }
            if let Ok(raw) = std::fs::read_to_string(&result) {
                let a = parse_kv(&raw);
                self.shutdown();
                panic!("{label}/{mode}: A ended before writing {name}: {a:?}");
            }
            if let Ok(Some(status)) = self.editor.0.try_wait() {
                let log = std::fs::read_to_string(&self.log).unwrap_or_default();
                panic!("{label}/{mode}: editor exited ({status}) waiting for {name}\n{log}");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let log = std::fs::read_to_string(&self.log).unwrap_or_default();
        panic!("{label}/{mode}: timed out after {timeout:?} waiting for {name}\n{log}");
    }

    fn wait_kv(&mut self, name: &str, timeout: Duration) -> BTreeMap<String, String> {
        parse_kv(&self.wait_file(name, timeout))
    }

    fn scene_paints(&self, needle: &str) -> (BTreeSet<u64>, BTreeSet<u64>) {
        let Ok(log) = std::fs::read_to_string(&self.log) else { return (BTreeSet::new(), BTreeSet::new()) };
        let (mut scenes, mut painted) = (BTreeSet::new(), BTreeSet::new());
        for line in log.lines() {
            let is_scene = line.contains("\"diagnostic\":\"submitted-scene\"");
            let is_paint = !is_scene && line.contains("\"diagnostic\":\"paint\"");
            if !is_scene && !is_paint { continue; }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
            let Some(p) = v.get("presentation").and_then(serde_json::Value::as_u64) else { continue };
            if is_paint {
                painted.insert(p);
            } else if let Some(glyphs) = v.get("glyphs").and_then(serde_json::Value::as_array) {
                let text: String = glyphs
                    .iter()
                    .filter(|g| g.get("role").and_then(serde_json::Value::as_str) == Some("Text"))
                    .filter_map(|g| g.get("char").and_then(serde_json::Value::as_str))
                    .collect();
                if text.contains(needle) {
                    scenes.insert(p);
                }
            }
        }
        (scenes, painted)
    }

    fn wait_scene_paint(&mut self, needle: &str, timeout: Duration) -> u64 {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let (scenes, painted) = self.scene_paints(needle);
            if let Some(&p) = scenes.intersection(&painted).next() {
                return p;
            }
            if let Ok(Some(status)) = self.editor.0.try_wait() {
                let log = std::fs::read_to_string(&self.log).unwrap_or_default();
                panic!("editor exited ({status}) waiting for painted scene containing {needle:?}\n{log}");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let (scenes, painted) = self.scene_paints(needle);
        panic!("timed out after {timeout:?} waiting for painted scene containing {needle:?} (scenes={scenes:?}, painted={painted:?})");
    }

    fn shutdown(&mut self) {
        self.send(Key::F9);
        self.editor.wait_bounded(Duration::from_secs(5));
    }
}

fn parse_kv(text: &str) -> BTreeMap<String, String> {
    text.lines().filter_map(|line| line.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned()))).collect()
}

fn kv_u64(map: &BTreeMap<String, String>, key: &str) -> u64 {
    map.get(key).and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("missing integer {key:?} in {map:?}"))
}

fn kv_str<'a>(map: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    map.get(key).unwrap_or_else(|| panic!("missing key {key:?} in {map:?}"))
}

fn run_order_case(label: &str, mode: &str, start: fn(&Path) -> Option<(DisplaySession, Keys)>) {
    let Some(mut s) = Session::launch(mode, start) else { return };
    s.send(Key::F7);
    s.wait_marker_before_a_ends(label, mode, "a-ready", Duration::from_secs(10));

    s.send(Key::OtherWindow);
    s.send(Key::LetterZ);

    let a = s.wait_kv("a-result", Duration::from_secs(10));
    let b = s.wait_kv("b-result", Duration::from_secs(10));
    if mode == "browser-event" {
        assert_eq!(s.wait_file("second-load", Duration::from_secs(5)), "ordered", "{label}: overlapping event hooks");
    }
    s.send(Key::F8);
    let sync = s.wait_kv("sync-done", Duration::from_secs(10));
    s.shutdown();

    let (a_seq, b_seq) = (kv_u64(&a, "a_seq"), kv_u64(&b, "b_seq"));
    assert_eq!(kv_str(&a, "outcome"), "finished", "{label}/{mode}: A must finish\nA={a:?}\nB={b:?}");
    assert_eq!(kv_str(&a, "error"), "none", "{label}/{mode}: unexpected error\nA={a:?}");
    assert!(kv_u64(&a, "chunks") >= 1 && kv_u64(&a, "iters") > 0, "{label}/{mode}: A must run work\nA={a:?}");
    assert_eq!(kv_str(&a, "dyn_intact"), "t", "{label}/{mode}: A dynamic binding corrupted\nA={a:?}");
    assert_eq!(kv_str(&a, "buf_a_ok"), "t", "{label}/{mode}: buffer A not intact\nA={a:?}");
    assert_eq!(kv_str(&a, "selected_buf_in_a"), "*resp-A*", "{label}/{mode}: A resumed in wrong window\nA={a:?}");
    assert_eq!(kv_str(&b, "b_text"), "z", "{label}/{mode}: B did not receive letter\nB={b:?}");
    assert_eq!(kv_str(&b, "selected_buf_at_b_edit"), "*resp-B*", "{label}/{mode}: B not selected\nB={b:?}");
    assert_eq!(kv_str(&b, "dyn_at_b_edit"), "outer", "{label}/{mode}: A dynamic binding leaked into B\nB={b:?}");
    assert_eq!(kv_str(&b, "a_finished_at_b_edit"), "nil", "{label}/{mode}: B edited only AFTER A finished\nA={a:?}\nB={b:?}");
    assert!(b_seq < a_seq, "{label}/{mode}: expected b_seq ({b_seq}) < a_seq ({a_seq})\nA={a:?}\nB={b:?}");
    assert_eq!(kv_str(&a, "b_text_at_a_end"), "z", "{label}/{mode}: A missed B's edit\nA={a:?}\nB={b:?}");
    assert_eq!(kv_str(&sync, "selected_buf"), "*resp-B*", "{label}/{mode}: user selection not preserved\nSYNC={sync:?}");
    assert_eq!(kv_str(&sync, "dyn_after"), "outer", "{label}/{mode}: dynamic binding not unwound\nSYNC={sync:?}");
    assert_eq!(kv_str(&sync, "quit_flag"), "nil", "{label}/{mode}: stale quit-flag\nSYNC={sync:?}");
    assert_eq!(kv_u64(&sync, "quit_error_count"), 0, "{label}/{mode}: unexpected quit\nSYNC={sync:?}");
    assert_eq!(kv_str(&sync, "a_text"), "A-init|A-begin|A-end|", "{label}/{mode}: buffer A mismatch\nSYNC={sync:?}");
    assert_eq!(kv_str(&sync, "b_text"), "z", "{label}/{mode}: buffer B mismatch\nSYNC={sync:?}");
}

const GXX_INCLUDE: &str = "/romacs-test/ffap/include/c++/14";

/// A private `g++` that records each run, then waits for the driver's gate
/// (bounded) before printing `g++ -v` style output on stderr like GCC does.
fn write_gxx_probe(root: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).expect("probe bin dir");
    let script = format!(
        r#"#!/bin/sh
cd "$ROMACS_RESP_DIR" || exit 2
printf '%s\n' "$*" >> probe-runs
: > probe-started
n=0
while [ ! -e gate ]; do
  n=$((n + 1))
  [ "$n" -gt 800 ] && exit 3
  sleep 0.05
done
printf 'Using built-in specs.\nConfigured with: ../configure --prefix=/usr --with-gxx-include-dir={GXX_INCLUDE} --enable-languages=c,c++\nThread model: posix\ngcc version 14.2.1 (GCC)\n' >&2
exit 0
"#
    );
    let gxx = bin.join("g++");
    std::fs::write(&gxx, script).expect("write g++ probe");
    std::fs::set_permissions(&gxx, std::fs::Permissions::from_mode(0o755)).expect("chmod g++ probe");
    bin
}

/// `(require 'ffap)` blocks in its `ffap-c++-path` defvar on `g++ -v`; an edit
/// typed in B must paint before the driver lets the probe answer.
fn run_ffap_case(label: &str, start: fn(&Path) -> Option<(DisplaySession, Keys)>) {
    let Some(mut s) = Session::launch("ffap-order", start) else { return };
    let gxx = s.root.join("bin/g++");
    s.send(Key::F7);
    s.wait_marker_before_a_ends(label, "ffap-order", "probe-started", Duration::from_secs(15));
    assert_eq!(Path::new(&s.wait_file("ffap-pre", Duration::from_secs(5))), gxx);

    s.send(Key::OtherWindow);
    s.send(Key::Text("bpaint"));
    assert!(s.wait_scene_paint("bpaint", Duration::from_secs(10)) > 0);
    let b = s.wait_kv("b-result", Duration::from_secs(5));
    let runs = s.root.join("probe-runs");
    assert!(!s.root.join("a-result").exists(), "{label}: A ended before the gate opened");
    assert!(!s.root.join("ffap-post").exists(), "{label}: ffap loaded before the gate opened");
    assert_eq!(std::fs::read_to_string(&runs).expect("probe runs"), "-v\n", "{label}: probe not waiting at the gate");
    std::fs::write(s.root.join("gate"), "").expect("open gate");

    let a = s.wait_kv("a-result", Duration::from_secs(15));
    let post = s.wait_kv("ffap-post", Duration::from_secs(5));
    s.send(Key::F8);
    let sync = s.wait_kv("sync-done", Duration::from_secs(10));
    s.shutdown();

    assert_eq!(std::fs::read_to_string(&runs).expect("probe runs"), "-v\n", "{label}: g++ probe must run exactly once");
    check("ffap-post", &post, &[("feature", "t"), ("loads", "1"), ("include_dir", GXX_INCLUDE), ("c_path_tail", "t")]);
    check("A", &a, &[("outcome", "finished"), ("error", "none"), ("dyn_intact", "t"), ("buf_a_ok", "t"),
                      ("selected_buf_in_a", "*resp-A*"), ("b_text_at_a_end", "bpaint")]);
    check("B", &b, &[("selected_buf_at_b_edit", "*resp-B*"), ("a_finished_at_b_edit", "nil"), ("dyn_at_b_edit", "outer")]);
    assert!(kv_u64(&b, "b_seq") < kv_u64(&a, "a_seq"), "{label}: B edit must precede A's end\nA={a:?}\nB={b:?}");
    check("sync", &sync, &[("selected_buf", "*resp-B*"), ("dyn_after", "outer"), ("quit_flag", "nil"),
                          ("quit_error_count", "0"), ("processes", "0"),
                          ("a_text", "A-init|A-begin|A-end|"), ("b_text", "bpaint")]);
}

fn process_gone(pid: &str) -> bool {
    !Path::new("/proc").join(pid).exists()
}

/// A user process filter runs in the background, after the F7 command that
/// made its process has returned, and blocks in `call-process` on an external
/// command. Keys typed in the selected buffer B must paint, and a timer must
/// run, before the driver opens the gate; then the filter ends and the exit
/// sentinel runs once, after it, with no process left behind.
fn run_filter_case(label: &str, start: fn(&Path) -> Option<(DisplaySession, Keys)>) {
    let Some(mut s) = Session::launch("filter-order", start) else { return };
    s.send(Key::F7);
    let f7 = s.wait_kv("f7-returned", Duration::from_secs(10));
    check("f7", &f7, &[("processes", "1")]);
    assert!(!s.root.join("filter-start").exists(), "{label}: filter ran before the driver let the process write");

    s.send(Key::OtherWindow);
    s.wait_file("b-selected", Duration::from_secs(10));
    std::fs::write(s.root.join("emit"), "").expect("let the process write");
    let start_rec = s.wait_kv("filter-start", Duration::from_secs(10));
    s.wait_file("gate-started", Duration::from_secs(10));

    s.send(Key::Text("bpaint"));
    assert!(s.wait_scene_paint("bpaint", Duration::from_secs(10)) > 0);
    let b = s.wait_kv("b-result", Duration::from_secs(5));
    let tick = s.wait_kv("timer-during-block", Duration::from_secs(10));
    assert!(!s.root.join("filter-end").exists(), "{label}: filter ended before the gate opened");
    assert!(!s.root.join("sentinel").exists(), "{label}: sentinel ran while the filter was blocked");
    let runs = s.root.join("gate-runs");
    assert_eq!(std::fs::read_to_string(&runs).expect("gate runs"), "run\n", "{label}: gated command not waiting");
    let gate_pid = s.wait_file("gate-pid", Duration::from_secs(5)).trim().to_owned();
    std::fs::write(s.root.join("gate"), "").expect("open gate");

    let end = s.wait_kv("filter-end", Duration::from_secs(15));
    let sentinel = s.wait_kv("sentinel", Duration::from_secs(10));
    s.send(Key::F8);
    let sync = s.wait_kv("sync-done", Duration::from_secs(10));
    // Before shutdown: an unreaped child keeps its /proc entry until the editor exits.
    for pid in [kv_str(&f7, "pid"), gate_pid.as_str()] {
        assert!(pid.parse::<u32>().is_ok_and(|n| n > 0), "{label}: bad pid {pid:?}");
        assert!(process_gone(pid), "{label}: process {pid} left behind");
    }
    s.shutdown();

    check("filter-start", &start_rec, &[("calls", "1"), ("chunk", "hello|"), ("in_command", "nil"),
                                        ("f7_returned", "t"), ("selected_buf", "*resp-B*")]);
    check("filter-end", &end, &[("status", "0"), ("output", "gated|"), ("dyn", "in-filter"),
                                ("b_text", "bpaint"), ("selected_buf", "*resp-B*")]);
    assert!(kv_u64(&end, "ticks") >= 1, "{label}: no timer ran while the filter was blocked\nEND={end:?}");
    check("B", &b, &[("selected_buf_at_b_edit", "*resp-B*"), ("a_finished_at_b_edit", "nil"), ("dyn_at_b_edit", "outer")]);
    check("sentinel", &sentinel, &[("count", "1"), ("event", "finished|"), ("status", "exit"), ("exit", "0"),
                                   ("live", "nil"), ("filter_finished", "t"), ("filter_blocked", "nil")]);
    let order = [("f7", kv_u64(&f7, "seq")), ("filter-start", kv_u64(&start_rec, "seq")),
                 ("B edit", kv_u64(&b, "b_seq")), ("filter-end", kv_u64(&end, "seq")),
                 ("sentinel", kv_u64(&sentinel, "seq"))];
    assert!(order.windows(2).all(|w| w[0].1 < w[1].1), "{label}: events out of order: {order:?}");
    let tick_seq = kv_u64(&tick, "seq");
    assert!(order[1].1 < tick_seq && tick_seq < order[3].1, "{label}: timer did not run while blocked: {tick:?} {order:?}");
    check("sync", &sync, &[("selected_buf", "*resp-B*"), ("dyn_after", "outer"), ("quit_flag", "nil"),
                          ("quit_error_count", "0"), ("processes", "0"), ("filter_calls", "1"),
                          ("sentinel_count", "1"), ("filter_timer_live", "nil"),
                          ("a_text", "A-init|"), ("b_text", "bpaint")]);
    assert_eq!(std::fs::read_to_string(&runs).expect("gate runs"), "run\n", "{label}: gated command must run exactly once");
}

fn run_coop_quit_case(label: &str, start: fn(&Path) -> Option<(DisplaySession, Keys)>) {
    let Some(mut s) = Session::launch("coop-quit", start) else { return };
    s.send(Key::F7);
    s.wait_marker_before_a_ends(label, "coop-quit", "a-ready", Duration::from_secs(10));

    s.send(Key::CtrlG);
    let a = s.wait_kv("a-result", Duration::from_secs(10));
    s.wait_file("quit-reported", Duration::from_secs(10));

    s.send(Key::LetterZ);
    s.send(Key::F8);
    let sync = s.wait_kv("sync-done", Duration::from_secs(10));
    s.shutdown();

    assert_eq!(kv_str(&a, "outcome"), "quit", "{label}/coop-quit: A must quit cleanly\nA={a:?}\nSYNC={sync:?}");
    assert_eq!(kv_str(&a, "error"), "none", "{label}/coop-quit: unexpected error\nA={a:?}");
    assert_eq!(kv_str(&a, "cleanup_ran"), "t", "{label}/coop-quit: unwind-protect cleanup did not run\nA={a:?}");
    assert_eq!(kv_str(&a, "dyn_in_cleanup"), "in-a", "{label}/coop-quit: dynamic binding lost before cleanup\nA={a:?}");
    assert_eq!(kv_str(&a, "buf_in_cleanup"), "*resp-A*", "{label}/coop-quit: cleanup ran in wrong buffer\nA={a:?}");
    assert!(kv_u64(&a, "chunks") >= 1 && kv_u64(&a, "iters") > 0, "{label}/coop-quit: A must yield before quit\nA={a:?}");
    assert_eq!(kv_str(&sync, "selected_buf"), "*resp-A*", "{label}/coop-quit: selection left A\nSYNC={sync:?}");
    assert_eq!(kv_str(&sync, "dyn_after"), "outer", "{label}/coop-quit: dynamic binding leaked after quit\nSYNC={sync:?}");
    assert_eq!(kv_str(&sync, "quit_flag"), "nil", "{label}/coop-quit: stale quit-flag left set\nSYNC={sync:?}");
    assert_eq!(kv_u64(&sync, "quit_error_count"), 1, "{label}/coop-quit: expected exact-once quit\nSYNC={sync:?}");
    assert_eq!(kv_str(&sync, "a_text"), "A-init|A-begin|A-cleanup|z", "{label}/coop-quit: cleanup/post-quit edit mismatch\nSYNC={sync:?}");
    assert_eq!(kv_str(&sync, "b_text"), "", "{label}/coop-quit: buffer B modified unexpectedly\nSYNC={sync:?}");
}

fn run_resumed_cpu_quit_case(label: &str, start: fn(&Path) -> Option<(DisplaySession, Keys)>) {
    let Some(mut s) = Session::launch("resumed-cpu-quit", start) else { return };
    s.send(Key::F7);
    s.wait_marker_before_a_ends(label, "resumed-cpu-quit", "a-sleeping", Duration::from_secs(10));

    s.send(Key::OtherWindow);
    s.wait_file("b-selected", Duration::from_secs(10));
    s.wait_marker_before_a_ends(label, "resumed-cpu-quit", "a-resumed-cpu", Duration::from_secs(10));

    s.send(Key::CtrlG);
    let a = s.wait_kv("a-result", Duration::from_secs(12));
    s.send(Key::F8);
    let sync = s.wait_kv("sync-done", Duration::from_secs(10));
    let b_quit = std::fs::read_to_string(s.root.join("b-quit")).ok().map(|raw| parse_kv(&raw));
    s.shutdown();

    assert_eq!(kv_str(&a, "b_selected_seen"), "t", "{label}: A missed B selection before resuming\nA={a:?}\nSYNC={sync:?}");
    assert_eq!(kv_str(&a, "outcome"), "finished", "{label}: C-g aborted resumed A instead of targeting B\nA={a:?}\nB_QUIT={b_quit:?}\nSYNC={sync:?}");
    assert_eq!(kv_str(&a, "error"), "none", "{label}: unexpected error\nA={a:?}");
    assert!(kv_u64(&a, "chunks") >= 2 && kv_u64(&a, "iters") > 0, "{label}: A must yield repeatedly after nonyielding CPU stretch\nA={a:?}");
    assert_eq!(kv_str(&a, "dyn_intact"), "t", "{label}: A dynamic binding corrupted\nA={a:?}");
    assert_eq!(kv_str(&a, "buf_a_ok"), "t", "{label}: buffer A not intact\nA={a:?}");
    assert_eq!(kv_str(&a, "selected_buf_in_a"), "*resp-A*", "{label}: A resumed in wrong window\nA={a:?}");
    assert_eq!(kv_str(&sync, "selected_buf"), "*resp-B*", "{label}: selection left B\nSYNC={sync:?}");
    assert_eq!(kv_str(&sync, "dyn_after"), "outer", "{label}: dynamic binding not unwound\nSYNC={sync:?}");
    assert_eq!(kv_str(&sync, "a_text"), "A-init|A-begin|A-end|", "{label}: buffer A altered after A ended\nSYNC={sync:?}");
    assert_eq!(kv_str(&sync, "b_text"), "", "{label}: buffer B modified unexpectedly\nSYNC={sync:?}");
    assert_eq!(kv_u64(&sync, "b_kq_pre_count"), 1, "{label}: expected exact-once keyboard-quit in B\nB_QUIT={b_quit:?}\nSYNC={sync:?}");
    assert_eq!(kv_u64(&sync, "b_quit_count"), 1, "{label}: expected exact-once quit error in B\nB_QUIT={b_quit:?}\nSYNC={sync:?}");
    assert_eq!(kv_u64(&sync, "quit_error_count"), 1, "{label}: leaked extra quit outside B\nB_QUIT={b_quit:?}\nSYNC={sync:?}");
    assert_eq!(kv_str(&sync, "quit_flag"), "nil", "{label}: stale quit-flag left set\nSYNC={sync:?}");
    let b_quit = b_quit.unwrap_or_else(|| panic!("{label}: missing b-quit marker\nA={a:?}\nSYNC={sync:?}"));
    assert_eq!(kv_str(&b_quit, "selected_buf"), "*resp-B*", "{label}: b-quit recorded wrong buffer\nB_QUIT={b_quit:?}");
    assert_eq!(kv_str(&b_quit, "a_finished_at_b_quit"), "nil", "{label}: B quit ran only after A finished\nA={a:?}\nB_QUIT={b_quit:?}");
    assert!(kv_u64(&b_quit, "b_quit_seq") < kv_u64(&a, "a_seq"), "{label}: expected b_quit_seq < a_seq\nA={a:?}\nB_QUIT={b_quit:?}");
}

const EVAL_EXPR: &str = "(let ((n 0)) (dotimes (i 1200000000) (setq n (1+ n))) n)";

type Record = BTreeMap<String, String>;

fn check(name: &str, record: &Record, fields: &[(&str, &str)]) {
    for &(key, expected) in fields {
        assert_eq!(kv_str(record, key), expected, "{name}: {key} in {record:?}");
    }
}

struct Journey {
    session: Session,
    seq: u64,
    eval: bool,
}

impl Journey {
    /// Each marker comes from a distinct hook in the editor. Check ordering
    /// inside the VM as well as waiting for the marker before the next key.
    fn step(&mut self, keys: &[Key], name: &str, expected: &[(&str, &str)]) -> Record {
        for &key in keys {
            self.session.send(key);
        }
        let record = self.session.wait_kv(name, Duration::from_secs(10));
        let seq = kv_u64(&record, "seq");
        assert!(self.seq < seq, "{name} out of order after #{}: {record:?}", self.seq);
        self.seq = seq;
        check(name, &record, &[("a_finished", "nil")]);
        if self.eval {
            check(name, &record, &[("values", "nil")]);
        }
        check(name, &record, expected);
        record
    }

    fn start(&mut self) {
        if self.eval {
            self.step(&[Key::EvalExpression], "eval-minibuf", &[]);
            self.step(&[Key::MetaP], "eval-recalled", &[("command", "previous-history-element"), ("expr", EVAL_EXPR)]);
            self.step(&[Key::Return], "a-ready", &[("one_win", "t"), ("expr", EVAL_EXPR)]);
        } else {
            self.step(&[Key::F7], "a-ready", &[("one_win", "t")]);
        }
    }

    fn visit(&mut self, target: &Path) {
        self.step(&[Key::FindFile], "journey-minibuf", &[]);
        self.step(&[Key::Text("jour")], "journey-prefix", &[]);
        let tab = self.step(&[Key::Tab], "journey-tab", &[]);
        assert!(matches!(kv_str(&tab, "command"), "romacs-complete-insert" | "minibuffer-complete" | "icomplete-force-complete"), "{tab:?}");
        assert!(kv_str(&tab, "text").ends_with("journey-target.txt"), "{tab:?}");
        let pane = [("one_win", "t"), ("same_win", "t"), ("dyn", "outer")];
        let opened = self.step(&[Key::Return], "journey-opened", &pane);
        check("open", &opened, &[("command", "find-file"), ("initial", "orig-line|")]);
        self.step(&[Key::Text("edited-")], "journey-edited", &pane);
        assert!(self.session.wait_scene_paint("edited-orig-line", Duration::from_secs(10)) > 0);
        let saved = self.step(&[Key::SaveBuffer], "journey-saved", &pane);
        check("save", &saved, &[("command", "save-buffer"), ("modified", "nil"), ("disk", "edited-orig-line|")]);
        assert_eq!(std::fs::read_to_string(target).expect("saved file"), "edited-orig-line\n");
        self.step(&[], "journey-timer", &[("in_file", "t")]);
        self.step(&[Key::SwitchBuffer], "journey-switch-minibuf", &[]);
        self.step(&[Key::Text("resp")], "journey-switch-prefix", &[]);
        let returned = self.step(&[Key::Tab, Key::Return], "journey-returned", &pane);
        let before = if self.eval { "A-init|" } else { "A-init|A-begin|" };
        check("return", &returned, &[("command", "switch-to-buffer"), ("selected_buf", "*resp-A*"), ("text", before)]);
        if self.eval {
            check("return", &returned, &[("worker_busy", "t")]);
        }
    }

    fn finish(&mut self, cancel: bool) {
        let s = &mut self.session;
        if cancel {
            s.send(Key::CtrlG);
        }
        let a = s.wait_kv("a-result", Duration::from_secs(30));
        assert!(self.seq < kv_u64(&a, "a_seq"), "A finished before return #{}: {a:?}", self.seq);
        check("A", &a, &[("outcome", if cancel { "quit" } else { "finished" }), ("b_selected_seen", "t"),
                          ("selected_buf_in_a", "*resp-A*"), ("dyn_intact", "t"), ("buf_a_ok", "t")]);
        let result = if cancel { "nil" } else { "(1200000000)" };
        if self.eval {
            check("A", &a, &[("eval_cmd", "eval-expression"), ("values_after", result)]);
            if cancel {
                s.send(Key::LetterZ);
            }
            let worker = s.wait_kv("worker-done", Duration::from_secs(6));
            check("worker", &worker, &[("pending", "0"), ("state", if cancel { "error" } else { "done" })]);
            if cancel {
                check("worker", &worker, &[("condition", "quit")]);
            }
        } else {
            check("A", &a, &[("error", "none")]);
        }
        s.send(Key::F8);
        let sync = s.wait_kv("sync-done", Duration::from_secs(10));
        let text = if cancel { "A-init|z" } else if self.eval { "A-init|" } else { "A-init|A-begin|A-end|" };
        check("sync", &sync, &[("selected_buf", "*resp-A*"), ("same_win", "t"), ("one_win", "t"),
                              ("dyn_after", "outer"), ("quit_flag", "nil"), ("a_text", text),
                              ("quit_error_count", if cancel { "1" } else { "0" }),
                              ("journey_file_modified", "nil"), ("journey_file_text", "edited-orig-line|")]);
        if self.eval {
            check("sync", &sync, &[("values_after", result)]);
        }
        s.shutdown();
    }
}

fn run_journey_case(mode: &str, start: fn(&Path) -> Option<(DisplaySession, Keys)>) {
    let Some(session) = Session::launch(mode, start) else { return };
    let target = session.root.join("journey/journey-target.txt");
    assert_eq!(std::fs::read_to_string(&target).expect("initial file"), "orig-line\n");
    let mut journey = Journey { session, seq: 0, eval: mode.starts_with("journey-eval") };
    journey.start();
    journey.visit(&target);
    journey.finish(mode == "journey-eval-quit");
    assert_eq!(std::fs::read_to_string(target).expect("final file"), "edited-orig-line\n");
}

#[test]
fn wayland_io_control_edits_b_before_a_ends() {
    run_order_case("wayland", "io-order", start_wayland);
}

#[test]
fn wayland_browser_call_allows_editing_b_before_a_ends() {
    run_order_case("wayland", "browser-call", start_wayland);
}

#[test]
fn wayland_browser_load_allows_editing_b_before_a_ends() {
    run_order_case("wayland", "browser-load", start_wayland);
}

#[test]
fn wayland_browser_event_allows_editing_b_without_reordering_loads() {
    run_order_case("wayland", "browser-event", start_wayland);
}

#[test]
fn wayland_worker_await_allows_editing_b_before_a_ends() {
    run_order_case("wayland", "worker-order", start_wayland);
}

#[test]
fn wayland_coop_yield_allows_editing_b_before_a_ends() {
    run_order_case("wayland", "coop-order", start_wayland);
}

#[test]
fn wayland_coop_yield_quit_unwinds_and_cleans_up_a() {
    run_coop_quit_case("wayland", start_wayland);
}

#[test]
fn wayland_resumed_cpu_quit_targets_b_and_spares_a() {
    run_resumed_cpu_quit_case("wayland", start_wayland);
}

#[test]
fn wayland_ffap_gxx_probe_paints_b_before_gate() {
    run_ffap_case("wayland", start_wayland);
}

#[test]
fn x11_ffap_gxx_probe_paints_b_before_gate() {
    run_ffap_case("x11", start_x11);
}

#[test]
fn wayland_blocked_user_filter_paints_b_then_sentinel_once() {
    run_filter_case("wayland", start_wayland);
}

#[test]
fn x11_blocked_user_filter_paints_b_then_sentinel_once() {
    run_filter_case("x11", start_x11);
}

#[test]
fn x11_io_control_edits_b_before_a_ends() {
    run_order_case("x11", "io-order", start_x11);
}

#[test]
fn x11_browser_call_allows_editing_b_before_a_ends() {
    run_order_case("x11", "browser-call", start_x11);
}

#[test]
fn x11_browser_load_allows_editing_b_before_a_ends() {
    run_order_case("x11", "browser-load", start_x11);
}

#[test]
fn x11_browser_event_allows_editing_b_without_reordering_loads() {
    run_order_case("x11", "browser-event", start_x11);
}

#[test]
fn x11_worker_await_allows_editing_b_before_a_ends() {
    run_order_case("x11", "worker-order", start_x11);
}

#[test]
fn x11_coop_yield_allows_editing_b_before_a_ends() {
    run_order_case("x11", "coop-order", start_x11);
}

#[test]
fn x11_coop_yield_quit_unwinds_and_cleans_up_a() {
    run_coop_quit_case("x11", start_x11);
}

#[test]
fn x11_resumed_cpu_quit_targets_b_and_spares_a() {
    run_resumed_cpu_quit_case("x11", start_x11);
}

#[test]
fn wayland_journey_sleep_find_edit_save_return_while_a_busy() {
    run_journey_case("journey-sleep", start_wayland);
}

#[test]
fn wayland_journey_eval_find_edit_save_return_while_a_busy() {
    run_journey_case("journey-eval", start_wayland);
}

#[test]
fn wayland_journey_eval_quit_after_return() {
    run_journey_case("journey-eval-quit", start_wayland);
}

#[test]
fn x11_journey_sleep_find_edit_save_return_while_a_busy() {
    run_journey_case("journey-sleep", start_x11);
}

#[test]
fn x11_journey_eval_find_edit_save_return_while_a_busy() {
    run_journey_case("journey-eval", start_x11);
}

#[test]
fn x11_journey_eval_quit_after_return() {
    run_journey_case("journey-eval-quit", start_x11);
}

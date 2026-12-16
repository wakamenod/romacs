use romacs_vm::{
    KITTY_DISAMBIGUATE, KITTY_REPORT_ALL_KEYS, TerminalAttachStatus, TerminalBatch,
    TerminalCursorShape, TerminalHost, TerminalInputState, TerminalPublication, TerminalStyleRun,
};
use romacs_vm_gui::{host_wait, terminal::service::Service};
use std::time::{Duration, Instant};

struct View {
    text: String,
    state: TerminalInputState,
    last_batch: Option<TerminalBatch>,
    revision: u64,
    styles: Vec<TerminalStyleRun>,
    default_colors: [Option<[u8; 3]>; 2],
    palette: romacs_vm::TerminalPalette,
    cursor_byte: usize,
    screen_start_byte: usize,
    /// Each hyperlink published, with the text it covered then.
    links: Vec<(String, String)>,
    notifications: Vec<romacs_vm::TerminalNotification>,
    completions: Vec<Option<i32>>,
}

impl View {
    fn new() -> Self {
        Self {
            text: String::new(),
            state: TerminalInputState::default(),
            last_batch: None,
            revision: 0,
            styles: Vec::new(),
            default_colors: [None; 2],
            palette: std::sync::Arc::from([]),
            cursor_byte: 0,
            screen_start_byte: 0,
            links: Vec::new(),
            notifications: Vec::new(),
            completions: Vec::new(),
        }
    }

    fn pump(&mut self, service: &mut Service, id: u64) -> bool {
        service.changed_sessions();
        let mut got = false;
        while let Ok(pub_item) = service.publication(id) {
            match pub_item {
                TerminalPublication::Delta(batch) => {
                    service.published(id, batch.revision, true).unwrap();
                    self.revision = batch.revision;
                    self.notifications.extend(batch.sideband.notifications.iter().cloned());
                    self.completions.extend(batch.sideband.completions.iter().copied());
                    if let Some(grid) = batch.grids.iter().find(|g| g.alternate_screen == batch.alternate_screen) {
                        let text = service.projected_text(id).unwrap();
                        for run in &grid.links {
                            self.links.push((run.uri.to_string(), text[run.bytes.clone()].to_owned()));
                        }
                    }
                    self.default_colors = batch.default_colors;
                    self.palette = batch.palette.clone();
                    if let Some(grid) = batch.grids.iter().find(|g| g.alternate_screen == batch.alternate_screen) {
                        self.cursor_byte = grid.cursor_byte;
                        self.screen_start_byte = grid.screen_start_byte;
                        if batch.base == 0 {
                            self.styles.clone_from(&grid.styles);
                        } else if !grid.styles.is_empty() {
                            self.styles.extend(grid.styles.iter().cloned());
                        }
                    }
                    self.last_batch = Some(*batch);
                    got = true;
                }
                TerminalPublication::Disconnected => {
                    got = true;
                    break;
                }
                TerminalPublication::Pending => break,
            }
        }
        self.state = service.input_state(id).unwrap();
        self.text = service.projected_text(id).unwrap();
        got
    }
}

/// TEXT with each run of spaces made one: BSD's od pads its columns wider
/// than GNU's.
fn single_spaced(text: &str) -> String {
    text.split(' ').filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Whether the shell's directory CWD is DIR.
#[cfg(target_os = "linux")]
fn same_directory(cwd: Option<&str>, dir: &str) -> bool { cwd == Some(dir) }

/// Whether the shell's directory CWD is DIR, as the kernel names it:
/// macOS's /tmp is a link to /private/tmp.
#[cfg(target_os = "macos")]
fn same_directory(cwd: Option<&str>, dir: &str) -> bool {
    cwd.and_then(|cwd| std::fs::canonicalize(cwd).ok()).is_some_and(|cwd| std::fs::canonicalize(dir).is_ok_and(|dir| dir == cwd))
}

fn wait(service: &mut Service, id: u64, view: &mut View, predicate: impl Fn(&View) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        view.pump(service, id);
        if predicate(view) {
            return;
        }
        assert!(Instant::now() < deadline, "PTY timeout: text={:?} state={:?}", view.text, view.state);
        let _ = service.ready().recv_timeout(Duration::from_millis(15));
    }
}

#[test]
fn real_shell_cwd_dimensions_resize_interrupt_and_final_drain() {
    let mut service = Service::new();
    let id = service.create("/bin/sh", "/", 40, 8).unwrap();
    let mut view = View::new();
    service.send(id, b"stty -echo; printf 'READY\\n'; pwd; stty size\n").unwrap();
    wait(&mut service, id, &mut view, |v| v.text.contains("8 40") && v.text.contains("READY\n/\n"));
    assert!(view.state.running);
    let initial_rev = view.revision;

    service.resize(id, 52, 11).unwrap();
    service.send(id, b"stty size; printf '\\033[?1h\\033[?2004h'; printf 'MODES\\n'\n").unwrap();
    wait(&mut service, id, &mut view, |v| {
        v.text.contains("11 52") && v.state.application_cursor && v.state.bracketed_paste
    });
    assert!(view.revision > initial_rev);

    service.send(id, b"sleep 30\n").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    service.send(id, &[3]).unwrap();
    service
        .send(id, b"printf 'INTERRUPTED\\n'; printf 'e\\314\\201X\\n'; printf 'LAST-OUTPUT\\n'; exit\n")
        .unwrap();
    wait(&mut service, id, &mut view, |v| !v.state.running);
    assert!(view.text.contains("INTERRUPTED"), "{}", view.text);
    assert!(view.text.contains("e\u{301}X"), "{}", view.text);
    assert!(view.text.contains("LAST-OUTPUT"), "{}", view.text);
    assert!(view.text.is_char_boundary(view.cursor_byte));
    assert!(view.text.is_char_boundary(view.screen_start_byte));
    assert!(service.send(id, b"x").is_err());
    service.close(id).unwrap();
    assert!(service.publication(id).is_err());
}

#[test]
fn native_readiness_delivers_final_output_without_timer_polling() {
    let mut service = Service::new();
    let ready = service.ready();
    let id = service.create("/bin/sh", "/", 80, 8).unwrap();
    service.send(id, b"stty -echo; printf 'EVENT_READY\\n'; read answer; printf 'EVENT_FINAL\\n'; exit\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut view = View::new();
    let mut resumed = false;
    loop {
        ready
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("NATIVE_OUTPUT_MUST_WAKE_WAITER");
        view.pump(&mut service, id);
        if !resumed && view.text.contains("EVENT_READY\n") {
            service.send(id, b"go\n").unwrap();
            resumed = true;
        }
        if !view.state.running {
            assert!(resumed);
            assert!(view.text.contains("EVENT_FINAL\n"), "EXIT_WAKE_MUST_INCLUDE_DRAINED_OUTPUT");
            break;
        }
    }
    service.close(id).unwrap();
}

#[test]
fn closing_the_last_real_terminal_returns_editor_waits_to_idle() {
    let service = Service::new();
    let ready = service.ready();
    let mut vm = romacs_vm::Vm::new();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.set_terminal_host(Some(Box::new(service))).unwrap();
    vm.eval_source("(set-buffer (get-buffer-create \"closing-terminal\")) (setq closing-id (romacs--term-create \"/bin/sh\" \"/\" 80 8))").unwrap();
    vm.poll_terminal_output().unwrap();
    vm.eval_source("(romacs--term-close closing-id)").unwrap();
    let (_keys, input) = crossbeam_channel::bounded(1);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        assert!(Instant::now() < deadline, "LAST_TERMINAL_CLOSE_MUST_RETURN_TO_IDLE");
        assert!(!vm.poll_terminal_output().unwrap());
        match host_wait::wait(&input, &ready, Some(Duration::from_millis(50)), &[]) {
            host_wait::Wake::Native => {}
            host_wait::Wake::Timeout => break,
            _ => panic!("no keyboard or close event was sent"),
        }
    }
    assert!(!vm.has_terminals());
    assert!(ready.is_empty());
}

fn face_at(view: &romacs_layout_input::WindowSnapshot, byte: usize) -> &romacs_layout_input::Face {
    let run = view.text.face_runs.iter().find(|run| run.bytes.contains(&byte)).unwrap();
    &view.faces[run.face.0 as usize]
}

#[test]
fn native_shell_colors_and_typography_reach_buffer_faces() {
    let mut vm = romacs_vm::Vm::new();
    vm.set_frame_geometry(1000, 600, 20, 10).unwrap();
    vm.set_terminal_host(Some(Box::new(Service::new()))).unwrap();
    vm.eval_source("(setq color-buffer (get-buffer-create \"terminal-colors\")) (set-buffer color-buffer) (set-window-buffer (selected-window) color-buffer) (setq color-id (romacs--term-create \"/bin/sh\" \"/\" 100 12))").unwrap();
    vm.terminal_send(
        1,
        b"stty -echo; printf '\\033[2J\\033[H\\033[31mRED\\033[0m \\033[1;3;4:3;9;58;2;255;0;0mRICH\\033[0m \\033[38;2;12;34;56mTRUE\\033[48;2;65;43;21mBG\\033[0m RESET\\nCOLOR_DONE\\n'; read repaint; printf '\\033[H\\033[32mRED\\033[0m\\033[3;1H'; read stop\n",
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let initial = loop {
        vm.poll_terminal_output().unwrap();
        let frame = vm.frame_snapshot(1000, 600).unwrap();
        let view = frame.windows.into_iter().next().unwrap().snapshot;
        if view.text.utf8.contains("RED RICH TRUEBG RESET\nCOLOR_DONE\n") {
            break view;
        }
        assert!(Instant::now() < deadline, "shell color fixture did not reach output");
        std::thread::sleep(Duration::from_millis(5));
    };
    let red = initial.text.utf8.rfind("RED RICH").unwrap();
    assert_eq!(face_at(&initial, red).foreground, [172, 66, 66]);
    let rich = face_at(&initial, red + 4);
    assert_eq!(rich.weight, 700, "SGR_BOLD");
    assert!(rich.italic, "SGR_ITALIC");
    assert_eq!(rich.decor.underline.map(|u| (u.style, u.color)), Some((3, Some([255, 0, 0]))), "SGR_UNDERCURL_AND_COLOR");
    assert!(rich.decor.strike.is_some(), "SGR_STRIKEOUT");
    assert_eq!(face_at(&initial, red + 9).foreground, [12, 34, 56]);
    assert_eq!(face_at(&initial, red + 13).background, [65, 43, 21]);
    assert_eq!(face_at(&initial, red + 16).foreground, initial.faces[0].foreground);

    let retained = initial.clone();
    vm.terminal_send(1, b"go\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let changed = loop {
        vm.poll_terminal_output().unwrap();
        let frame = vm.frame_snapshot(1000, 600).unwrap();
        let view = frame.windows.into_iter().next().unwrap().snapshot;
        if face_at(&view, red).foreground == [144, 169, 89] {
            break view;
        }
        assert!(Instant::now() < deadline, "STYLE_ONLY_UPDATE_MUST_REPAINT");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(changed.text.utf8, initial.text.utf8, "COLOR_UPDATE_DOES_NOT_EDIT_TRANSCRIPT");
    assert_eq!(initial, retained, "OLD_FRAME_VALUES_STAY_IMMUTABLE");
    vm.eval_source("(romacs--term-close color-id)").unwrap();
}

#[test]
fn protocol_reports_cursor_shape_title_cwd_bell_and_osc52() {
    let mut service = Service::new();
    let id = service.create("/bin/sh", "/", 80, 8).unwrap();
    let mut view = View::new();
    // OSC 2 title, DECSCUSR 6 (steady bar), OSC 52 clipboard ("hello" = aGVsbG8=), BEL, cd /tmp
    service
        .send(
            id,
            b"stty -echo; cd /tmp; printf '\\033]2;romacs-v3\\007\\033[6 q\\033]52;c;aGVsbG8=\\007\\007V3_DONE\\n'; sleep 5\n",
        )
        .unwrap();
    let mut saw_clip = None;
    let mut saw_bell = 0;
    let mut saw_title = None;
    let mut saw_cwd = None;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if view.pump(&mut service, id)
            && let Some(batch) = &view.last_batch
        {
            if batch.clipboard.is_some() {
                saw_clip = batch.clipboard.clone();
            }
            if batch.bell > saw_bell {
                saw_bell = batch.bell;
            }
            if batch.title.is_some() {
                saw_title = batch.title.clone();
            }
            if same_directory(batch.cwd.as_deref(), "/tmp") {
                saw_cwd = batch.cwd.clone();
            }
        }
        if view.text.contains("V3_DONE")
            && view.state.cursor_shape == TerminalCursorShape::Beam
            && saw_title.as_deref() == Some("romacs-v3")
            && same_directory(saw_cwd.as_deref(), "/tmp")
            && saw_clip.as_deref() == Some("hello")
            && saw_bell >= 1
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "metadata timeout: text={:?} cursor={:?} title={saw_title:?} cwd={saw_cwd:?} clip={saw_clip:?} bell={saw_bell}",
            view.text,
            view.state.cursor_shape
        );
        let _ = service.ready().recv_timeout(Duration::from_millis(15));
    }
    service.close(id).unwrap();
}

#[test]
fn real_raw_input_and_bounded_close() {
    let mut service = Service::new();
    let id = service.create("/bin/sh", "/", 32, 5).unwrap();
    let mut view = View::new();
    service
        .send(id, b"stty raw -echo; printf 'RAW_READY\\r\\n'; dd bs=1 count=3 2>/dev/null | od -An -tx1; stty sane; exit\n")
        .unwrap();
    wait(&mut service, id, &mut view, |v| v.text.contains("RAW_READY\n"));
    service.send(id, &[0, 3, 255]).unwrap();
    wait(&mut service, id, &mut view, |v| !v.state.running);
    assert!(single_spaced(&view.text).contains("00 03 ff"), "{}", view.text);
    service.close(id).unwrap();

    let id = service.create("/bin/sh", "/", 32, 5).unwrap();
    let mut view = View::new();
    service.send(id, b"stty -echo; trap '' HUP; printf 'CLOSE_READY:%s\\n' \"$$\"\n").unwrap();
    wait(&mut service, id, &mut view, |v| v.text.lines().any(|l| l.starts_with("CLOSE_READY:")));
    let pid: u32 = view
        .text
        .lines()
        .find_map(|l| l.strip_prefix("CLOSE_READY:"))
        .unwrap()
        .parse()
        .unwrap();
    let start = Instant::now();
    service.close(id).unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    // A null signal reaches a process until it is reaped, a zombie too.
    let shell = rustix::process::Pid::from_raw(pid.try_into().unwrap()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while rustix::process::test_kill_process(shell).is_ok() {
        assert!(Instant::now() < deadline, "closed shell {pid} was not reaped");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(service.close(id).is_err());
}

#[test]
fn rejects_invalid_dimensions_and_unknown_sessions() {
    let mut service = Service::new();
    assert!(service.create("/bin/sh", "/", 0, 0).is_err());
    assert!(service.create("/bin/sh", "/", 1, 4).is_err());
    assert!(service.publication(0).is_err());
    assert!(service.send(0, b"").is_err());
    assert!(service.resize(0, 20, 4).is_err());
    assert!(service.close(0).is_err());
}

#[test]
fn real_queries_reply_without_term_callback_deadlock() {
    let mut service = Service::new();
    let id = service.create("/bin/sh", "/", 40, 8).unwrap();
    let mut view = View::new();
    service.send(id, b"stty raw -echo; printf 'QUERY_READY\\r\\n'; printf '\\033[18t'; dd bs=1 count=9 2>/dev/null | od -An -tx1; printf '\\033]4;1;rgb:12/34/56\\007\\033]4;1;?\\007'; dd bs=1 count=25 2>/dev/null | od -An -tx1; stty sane; exit\n").unwrap();
    wait(&mut service, id, &mut view, |v| !v.state.running);
    assert!(single_spaced(&view.text).contains("1b 5b 38 3b 38 3b 34 30 74"), "{}", view.text);
    assert!(single_spaced(&view.text).contains("1b 5d 34 3b 31 3b 72 67 62 3a 31 32 31 32 2f 33"), "{}", view.text);
    assert!(single_spaced(&view.text).contains("34 33 34 2f 35 36 35 36 07"), "{}", view.text);
    service.close(id).unwrap();
}

#[test]
fn resize_after_final_output_is_a_safe_noop() {
    let mut service = Service::new();
    let id = service.create("/bin/sh", "/", 40, 8).unwrap();
    let mut view = View::new();
    service.send(id, b"printf 'FINAL_BEFORE_RESIZE\\n'; exit\n").unwrap();
    wait(&mut service, id, &mut view, |v| !v.state.running);
    let final_text = view.text.clone();
    assert!(final_text.contains("FINAL_BEFORE_RESIZE"));
    assert!(service.resize(id, 60, 12).is_ok());
    assert_eq!(service.projected_text(id).unwrap(), final_text);
    service.close(id).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn confirmed_close_hangs_up_shell_background_jobs() {
    struct Background(u32);
    fn running(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| s.rsplit_once(')').map(|(_, tail)| tail.trim().starts_with('Z')))
            .is_some_and(|zombie| !zombie)
    }
    impl Drop for Background {
        fn drop(&mut self) {
            if running(self.0) {
                let _ = std::process::Command::new("kill").args(["-KILL", &self.0.to_string()]).status();
            }
        }
    }
    let mut service = Service::new();
    let id = service.create("/bin/sh", "/", 80, 8).unwrap();
    let mut view = View::new();
    service.send(id, b"stty -echo; sleep 7777 & printf '\\nBG_PID:%s\\n' \"$!\"\n").unwrap();
    wait(&mut service, id, &mut view, |v| v.text.lines().any(|l| l.starts_with("BG_PID:")));
    let pid = view.text.lines().find_map(|l| l.strip_prefix("BG_PID:")).unwrap().parse().unwrap();
    let job = Background(pid);
    // Close once the job is `sleep`: before its exec, the forked shell's SIGHUP handler can lose the hangup.
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|comm| comm.trim() != "sleep") {
        assert!(Instant::now() < deadline, "BACKGROUND_JOB_NEVER_EXECED");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(running(job.0));
    let pidfd = rustix::process::pidfd_open(
        rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap(),
        rustix::process::PidfdFlags::empty(),
    )
    .expect("BACKGROUND_JOB_PIDFD");
    service.close(id).unwrap();
    let mut ready = [rustix::event::PollFd::new(&pidfd, rustix::event::PollFlags::IN)];
    let deadline = Instant::now() + Duration::from_secs(30);
    let woken = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let left = rustix::event::Timespec {
            tv_sec: i64::try_from(left.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(left.subsec_nanos()),
        };
        match rustix::event::poll(&mut ready, Some(&left)) {
            Err(rustix::io::Errno::INTR) => {}
            woken => break woken.expect("BACKGROUND_JOB_POLL"),
        }
    };
    assert!(woken == 1 && !running(job.0));
}

#[test]
fn empty_shell_selects_the_configured_user_shell() {
    let expected = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into());
    let mut service = Service::new();
    let id = service.create("", "/", 120, 8).unwrap();
    let mut view = View::new();
    service.send(id, b"printf 'SELECTED-SHELL:%s\\n' \"$0\"\n").unwrap();
    wait(&mut service, id, &mut view, |v| v.text.lines().any(|l| l == format!("SELECTED-SHELL:{expected}")));
    assert!(view.state.running);
    service.close(id).unwrap();
}

#[test]
fn terminal_tab_cells_and_soft_wrap_project_cleanly() {
    let mut service = Service::new();
    let id = service.create("/bin/sh", "/", 40, 8).unwrap();
    let mut view = View::new();
    service.send(id, b"stty -echo; printf '\\033[2J\\033[Ha\\tb\\nTAB_CELL_DONE\\n'\n").unwrap();
    wait(&mut service, id, &mut view, |v| v.text.contains("TAB_CELL_DONE\n"));
    assert!(!view.text.chars().any(|c| c.is_control() && c != '\n'));
    assert!(view.text.contains("a       b\nTAB_CELL_DONE\n"));
    service.close(id).unwrap();

    let id = service.create("/bin/sh", "/", 8, 4).unwrap();
    let mut view = View::new();
    service
        .send(id, "stty -echo; printf '\\033[2J\\033[Habc界éXYZ\\r\\nHARD\\033[4;7H'; sleep 30\n".as_bytes())
        .unwrap();
    wait(&mut service, id, &mut view, |v| {
        v.text.get(v.screen_start_byte..).is_some_and(|s| s.starts_with("abc界éXYZ\nHARD\n")) && v.cursor_byte >= 10
    });
    assert!(!view.text.contains("abc界é\nXYZ"));
    assert_eq!(view.text[view.cursor_byte..].chars().next(), None);
    assert!(view.text.ends_with("\n      "));
    service.close(id).unwrap();
}

#[test]
fn a_helper_runs_its_shell_on_the_pty_its_spawner_made() {
    use romacs_keeper::spawn::{self, End, Spec};
    use std::os::fd::OwnedFd;
    let host = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("romacs-vm-gui");
    let spec = Spec {
        argv: vec![host.to_str().unwrap().as_bytes().to_vec(), b"--terminal-helper".to_vec(), b"/bin/sh".to_vec()],
        env: vec![b"PATH=/usr/bin:/bin".to_vec()],
        cwd: b"/".to_vec(),
        umask: 0o022,
        fds: vec![(0, End::Null), (1, End::Null), (2, End::Null), (3, End::Socket), (4, End::Pty)],
        ..Spec::default()
    };
    let mut child = spawn::spawn(&spec).unwrap();
    let (control, master): (OwnedFd, OwnedFd) = (child.fds.remove(0), child.fds.remove(0));
    let kept = master.try_clone().unwrap();
    let mut service = Service::new();
    let id = service.adopt(control, Some(master), 60, 6).unwrap();
    let mut view = View::new();
    service.send(id, b"tty; echo TTY-DONE\n").unwrap();
    wait(&mut service, id, &mut view, |v| v.text.lines().any(|l| l == "TTY-DONE"));
    let name = rustix::pty::ptsname(&kept, Vec::new()).unwrap();
    assert!(view.text.lines().any(|l| l.as_bytes() == name.to_bytes()), "shell on wrong pty:\n{}", view.text);
    service.close(id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !spawn::wait(&child.pidfd).is_some_and(spawn::Status::ended) {
        assert!(Instant::now() < deadline, "the helper did not end at its close");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn an_attach_paints_the_screen_before_it_has_the_history() {
    use romacs_keeper::spawn::{self, End, Spec};
    let host = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("romacs-vm-gui");
    let spec = Spec {
        argv: vec![host.to_str().unwrap().as_bytes().to_vec(), b"--terminal-helper".to_vec(), b"/bin/sh".to_vec()],
        env: vec![b"PATH=/usr/bin:/bin".to_vec()],
        cwd: b"/".to_vec(),
        umask: 0o022,
        fds: vec![(0, End::Null), (1, End::Null), (2, End::Null), (3, End::Socket)],
        ..Spec::default()
    };
    let mut child = spawn::spawn(&spec).unwrap();
    let control = child.fds.remove(0);
    let mut first = Service::new();
    let one = first.adopt(control.try_clone().unwrap(), None, 60, 6).unwrap();
    let mut v1 = View::new();
    first.send(one, b"seq 1 3000; echo FILLED\n").unwrap();
    wait(&mut first, one, &mut v1, |v| {
        v.text.lines().count() >= 3000 && v.text.contains("\nFILLED\n") && v.text.lines().last().is_some_and(|l| l.ends_with("$ "))
    });
    let before = v1.text.clone();

    let mut second = Service::new();
    let two = second.adopt(control, None, 60, 6).unwrap();
    let mut v2 = View::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let painted = loop {
        let _ = second.ready().recv_timeout(Duration::from_millis(5));
        v2.pump(&mut second, two);
        if v2.text.contains("FILLED") {
            break v2.text.lines().count();
        }
        assert!(Instant::now() < deadline, "the screen never came");
    };
    assert!(painted <= 6, "first paint carried {painted} lines");
    wait(&mut second, two, &mut v2, |v| {
        v.text.lines().count() >= 3000 && v.text.contains("\nFILLED\n") && v.text.lines().last().is_some_and(|l| l.ends_with("$ "))
    });
    assert_eq!(v2.text, before);
    second.close(two).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !spawn::wait(&child.pidfd).is_some_and(spawn::Status::ended) {
        assert!(Instant::now() < deadline, "the helper did not end at its close");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The session never blocks on its helper from the evaluator thread: socket
/// reads occur only inside the background `handshake` and `read_loop`.
#[test]
fn the_session_never_asks_its_helper_and_waits() {
    let source = include_str!("../src/terminal/service.rs");
    assert_eq!(source.matches("channel::receive(").count(), 2, "a new read of a helper's socket");
    assert_eq!(source.matches("set_read_timeout(").count(), 2, "a new bounded wait on a helper");
    let handshake = source.find("fn handshake(").unwrap();
    let read_loop = source.find("fn read_loop(").unwrap();
    let attach = source.find("fn attach(").unwrap();
    assert!(handshake < attach && read_loop < attach);
    for (at, _) in source.match_indices("channel::receive(") {
        assert!(at > handshake && at < attach, "helper socket read outside handshake/read_loop");
    }
}

#[test]
fn real_pty_negotiates_kitty_keyboard_and_survives_stack_eviction() {
    let mut service = Service::new();
    let session = service.create("/bin/sh", "/tmp", 80, 24).unwrap();
    let mut view = View::new();
    wait(&mut service, session, &mut view, |v| !v.text.is_empty());
    // 1. On a fresh terminal (empty stack), CSI = 1 u + CSI ? u must report active flag 1 (not 0).
    // 2. Push 4100 entries (past KEYBOARD_MODE_STACK_MAX_DEPTH = 4096) to exercise real eviction,
    //    then request all 5 Kitty flags (31) and query active flags; only implemented flags (9) are granted.
    let script = concat!(
        "stty -echo raw; ",
        "printf '\\033[=1u\\033[?u'; ",
        "awk 'BEGIN{for(i=0;i<4100;i++)printf \"\\033[>1u\"}'; ",
        "printf '\\033[>31u\\033[?u'; ",
        "dd bs=1 count=21 2>/dev/null | od -An -tx1 | tr -d ' \\n'; ",
        "printf '\\nKITTY-%s\\n' DONE\n"
    );
    service.send(session, script.as_bytes()).unwrap();
    let expected_flags = KITTY_DISAMBIGUATE | KITTY_REPORT_ALL_KEYS;
    wait(&mut service, session, &mut view, |v| v.state.kitty_flags == expected_flags);
    assert_eq!(view.state.attach_state, TerminalAttachStatus::Connected);
    assert_eq!(view.state.kitty_flags, expected_flags, "only implemented Kitty flags may be negotiated");
    // Encode escape and backtab via the real VM encoder using the negotiated flags.
    let mut vm = romacs_vm::Vm::new();
    let encode = |vm: &mut romacs_vm::Vm, sym: &str| -> Vec<u8> {
        let len: usize = vm
            .eval_source(&format!("(length (romacs--term-encode-event '{sym} nil {}))", view.state.kitty_flags))
            .unwrap()
            .display()
            .unwrap()
            .parse()
            .unwrap();
        (0..len).map(|i| {
            vm.eval_source(&format!("(aref (romacs--term-encode-event '{sym} nil {}) {i})", view.state.kitty_flags))
                .unwrap()
                .display()
                .unwrap()
                .parse::<u8>()
                .unwrap()
        }).collect()
    };
    let mut encoded = encode(&mut vm, "escape");
    encoded.extend(encode(&mut vm, "backtab"));
    assert_eq!(encoded, b"\x1b[27u\x1b[9;2u");
    // Replies: CSI = 1 u -> `\x1b[?1u` (5 bytes), CSI > 31 u -> `\x1b[?9u` (5 bytes),
    // plus escape (5 bytes) + backtab (6 bytes) = 21 bytes.
    service.send(session, &encoded).unwrap();
    wait(&mut service, session, &mut view, |v| v.text.contains("KITTY-DONE"));
    assert!(view.text.contains("1b5b3f3175"), "CSI = 1 u + CSI ? u must reply CSI ? 1 u: {:?}", view.text);
    assert!(view.text.contains("1b5b3f3975"), "helper must reply CSI ? 9 u (masked): {:?}", view.text);
    assert!(view.text.contains("1b5b323775"), "VM-encoded Kitty escape did not reach PTY: {:?}", view.text);
    assert!(view.text.contains("1b5b393b3275"), "VM-encoded Kitty backtab did not reach PTY: {:?}", view.text);
    service.close(session).unwrap();
}

#[test]
fn failed_handshake_reports_failed_attach_state_and_error() {
    use std::os::unix::net::UnixStream;
    let (ours, theirs) = UnixStream::pair().unwrap();
    drop(theirs);
    let mut service = Service::new();
    let session = service.adopt(ours.into(), None, 80, 24).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let state = service.input_state(session).unwrap();
        if state.attach_state == TerminalAttachStatus::Failed {
            assert!(!state.running);
            let err = service.attach_error(session).expect("attach error recorded");
            assert!(!err.is_empty(), "expected non-empty handshake error");
            break;
        }
        assert!(Instant::now() < deadline, "handshake failure not observed: {state:?}");
        let _ = service.ready().recv_timeout(Duration::from_millis(20));
    }
    service.close(session).unwrap();
}

#[test]
fn stale_screen_generation_input_is_dropped_by_helper() {
    let mut service = Service::new();
    let session = service.create("/bin/sh", "/tmp", 80, 24).unwrap();
    let mut view = View::new();
    wait(&mut service, session, &mut view, |v| !v.text.is_empty());
    let initial_gen = view.state.screen_gen;
    // A rapid double-switch (normal -> alt -> normal) must still advance screen_gen by 2.
    service.send(session, b"printf '\\033[?1049h\\033[?1049lBACK-%s\\n' NORMAL\n").unwrap();
    wait(&mut service, session, &mut view, |v| v.text.contains("BACK-NORMAL"));
    assert!(!view.state.alternate_screen);
    assert!(
        view.state.screen_gen >= initial_gen + 2,
        "double switch must advance screen_gen by 2 (got {} from {initial_gen})",
        view.state.screen_gen
    );
    assert!(!service.send_on_screen(session, false, initial_gen, b"STALE\n").unwrap());
    assert!(service.send_on_screen(session, false, view.state.screen_gen, b"printf 'OK-%s\\n' GEN\n").unwrap());
    wait(&mut service, session, &mut view, |v| v.text.contains("OK-GEN"));
    service.close(session).unwrap();
}

#[test]
fn direct_helper_pty_writer_drops_stale_input_gen_bypassing_service() {
    use romacs_keeper::spawn::{self, End, Spec};
    use romacs_record::{Decoder, Hello, channel, record};
    use romacs_vm_gui::terminal::proto;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::net::UnixStream;

    let binary = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("romacs-vm-gui");
    let spec = Spec {
        argv: vec![
            binary.as_os_str().as_bytes().to_vec(),
            b"--terminal-helper".to_vec(),
            b"/bin/sh".to_vec(),
        ],
        env: vec![b"PATH=/usr/bin:/bin".to_vec()],
        cwd: b"/tmp".to_vec(),
        umask: 0o022,
        setsid: true,
        fds: vec![(0, End::Null), (1, End::Null), (2, End::Null), (3, End::Socket)],
        ..Spec::default()
    };
    let mut child = spawn::spawn(&spec).unwrap();
    let our_ctrl = UnixStream::from(child.fds.remove(0));

    let (mut talk, helper_end) = UnixStream::pair().unwrap();
    channel::send_all(&our_ctrl, b"c", &[helper_end.as_fd()]).unwrap();
    #[cfg(target_os = "linux")]
    drop(helper_end);

    let send_rec = |stream: &mut UnixStream, kind: u16, payload: &[u8]| {
        let mut buf = Vec::new();
        record::encode(0, proto::CLASS, kind, payload, &mut buf);
        stream.write_all(&buf).unwrap();
    };
    let mut wire = Vec::new();
    Hello { epoch: 0, pid: std::process::id(), classes: vec![proto::session_class()] }
        .record()
        .encode_into(&mut wire);
    talk.write_all(&wire).unwrap();
    talk.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

    let mut decoder = Decoder::default();
    let mut buf = [0u8; 8192];
    let mut read_next = |stream: &UnixStream, decoder: &mut Decoder| -> record::Record {
        loop {
            if let Some(rec) = decoder.pop().unwrap() {
                return rec;
            }
            let n = channel::receive(stream, &mut buf, &mut Vec::new()).unwrap();
            assert!(n > 0, "helper closed unexpectedly");
            decoder.push(&buf[..n]);
        }
    };
    let hello = read_next(&talk, &mut decoder);
    assert!(Hello::read(&hello).is_ok());
    // Kept until the helper answers, as the service keeps it: macOS can
    // flush a socket closed in flight.
    #[cfg(target_os = "macos")]
    drop(helper_end);

    // OPEN 80x24.
    let mut open = Vec::new();
    open.extend_from_slice(&80u16.to_le_bytes());
    open.extend_from_slice(&24u16.to_le_bytes());
    send_rec(&mut talk, proto::kind::OPEN, &open);

    // Switch into alternate screen and wait for helper DAMAGE with screen_gen >= 1.
    send_rec(&mut talk, proto::kind::INPUT, b"printf '\\033[?1049h'\n");
    let mut current_gen = 0u64;
    let mut parts = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let rec = read_next(&talk, &mut decoder);
        if rec.kind == proto::kind::PART {
            parts.extend_from_slice(&rec.payload);
        } else if rec.kind == proto::kind::DAMAGE {
            parts.extend_from_slice(&rec.payload);
            let mut incoming = proto::Incoming::start(&std::mem::take(&mut parts)).unwrap();
            loop {
                let next = read_next(&talk, &mut decoder);
                if next.kind == proto::kind::ROWS {
                    incoming.push(&next.payload).unwrap();
                } else if next.kind == proto::kind::COMMIT {
                    break;
                }
            }
            let damage = incoming.finish().unwrap();
            send_rec(&mut talk, proto::kind::ACK, &damage.state.revision.to_le_bytes());
            if damage.state.screen_gen >= 1 {
                current_gen = damage.state.screen_gen;
                break;
            }
        }
    }
    assert!(current_gen >= 1, "expected alternate screen_gen >= 1");

    // Send raw INPUT_GEN with stale gen 0 directly to helper (bypassing Service),
    // followed by fresh gen `current_gen`.
    let mut stale = Vec::new();
    stale.extend_from_slice(&0u64.to_le_bytes());
    stale.extend_from_slice(b"printf 'STALE-%s\\n' LEAKED\n");
    send_rec(&mut talk, proto::kind::INPUT_GEN, &stale);

    let mut fresh = Vec::new();
    fresh.extend_from_slice(&current_gen.to_le_bytes());
    fresh.extend_from_slice(b"printf 'FRESH-%s\\n' ARRIVED\n");
    send_rec(&mut talk, proto::kind::INPUT_GEN, &fresh);

    let mut seen = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let rec = read_next(&talk, &mut decoder);
        if rec.kind == proto::kind::PART {
            parts.extend_from_slice(&rec.payload);
        } else if rec.kind == proto::kind::DAMAGE {
            parts.extend_from_slice(&rec.payload);
            let mut incoming = proto::Incoming::start(&std::mem::take(&mut parts)).unwrap();
            loop {
                let next = read_next(&talk, &mut decoder);
                if next.kind == proto::kind::ROWS {
                    incoming.push(&next.payload).unwrap();
                } else if next.kind == proto::kind::COMMIT {
                    break;
                }
            }
            let damage = incoming.finish().unwrap();
            for grid in &damage.grids {
                for (_, row) in &grid.rows {
                    for cell in row {
                        seen.push(cell.c);
                    }
                    seen.push('\n');
                }
            }
            send_rec(&mut talk, proto::kind::ACK, &damage.state.revision.to_le_bytes());
            if seen.contains("FRESH-ARRIVED") {
                break;
            }
        }
    }
    assert!(seen.contains("FRESH-ARRIVED"), "fresh INPUT_GEN did not reach PTY: {seen:?}");
    assert!(!seen.contains("STALE-LEAKED"), "stale INPUT_GEN leaked through helper PTY writer: {seen:?}");

    send_rec(&mut talk, proto::kind::CLOSE, &[]);
    let _ = spawn::signal(&child.pidfd, Some(child.pid), libc::SIGTERM);
}

#[test]
fn shell_integration_sideband_reaches_the_session() {
    let mut service = Service::new();
    let id = service.create("/bin/sh", "/", 60, 20).unwrap();
    let mut view = View::new();
    service.send(id, b"stty -echo; printf 'TP=%s\\n' \"$TERM_PROGRAM\"\n").unwrap();
    wait(&mut service, id, &mut view, |v| v.text.contains("TP=romacs"));
    service
        .send(id, concat!(
            "printf '\\033]133;A\\007P> \\033]133;B\\007cmd\\n\\033]133;C\\007OUT1\\nOUT2\\n\\033]133;D;3\\007",
            "\\033]133;A\\007\\033]133;C\\007X\\n\\033]133;D;5\\007'; ",
            "printf '\\033]7;file://otherhost/srv/x%%20y\\007'; ",
            "printf '\\033]8;;https://example.org/\\007LINK\\033]8;;\\007\\n'; ",
            "printf '\\033]7501;state=working;msg=hi;progress=40\\033\\\\'; ",
            "printf '\\033]9;4;1;50\\007\\033]9;agent: done\\007'; ",
            "printf '\\033]7577;token=wrong;cmd=rm\\007'; ",
            "printf '\\033]7577;token=%s;cmd=vim%%20notes\\007' \"$OSC7577_TOKEN\"; ",
            "printf 'END\\n'\n",
        ).as_bytes())
        .unwrap();
    wait(&mut service, id, &mut view, |v| {
        v.text.contains("END") && v.last_batch.as_ref().is_some_and(|b| b.sideband.resume.is_some())
    });
    let batch = view.last_batch.clone().unwrap();
    let side = &batch.sideband;
    assert_eq!((batch.cwd.as_deref(), side.cwd_host.as_deref()), (Some("/srv/x y"), Some("otherhost")));
    let status = side.status.clone().unwrap();
    assert_eq!((status.state.name(), status.message.as_deref(), status.progress), ("working", Some("hi"), Some(40)));
    assert_eq!(side.progress.map(|p| (p.state.name(), p.percent)), Some(("normal", Some(50))));
    assert_eq!(side.resume.as_ref().and_then(|r| r.command.as_deref()), Some("vim notes"));
    assert_eq!(view.completions, [Some(3), Some(5)], "both commands of one write, in order");
    assert_eq!(view.notifications, [romacs_vm::TerminalNotification { title: "agent".into(), body: Some("done".into()) }]);
    assert!(view.links.contains(&("https://example.org/".into(), "LINK".into())), "{:?}", view.links);
    let command = side.commands.iter().find(|c| c.exit == Some(3)).copied().unwrap();
    let (prompt, input, output, done) =
        (command.prompt.unwrap(), command.input.unwrap(), command.output.unwrap(), command.done.unwrap());
    assert_eq!(&view.text[prompt..input], "P> ");
    assert_eq!(&view.text[output..done], "OUT1\nOUT2\n");
    // A status change alone, on a still screen, is published too.
    service.send(id, b"printf '\\033]7501;state=blocked\\033\\\\'; sleep 3\n").unwrap();
    let asked = Instant::now();
    wait(&mut service, id, &mut view, |v| {
        v.last_batch.as_ref().and_then(|b| b.sideband.status.as_ref()).is_some_and(|s| s.state.name() == "blocked")
    });
    assert!(asked.elapsed() < Duration::from_secs(2), "status took {:?}", asked.elapsed());
    service.close(id).unwrap();
}

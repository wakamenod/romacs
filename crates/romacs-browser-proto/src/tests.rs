use super::*;

fn viewport() -> Viewport { Viewport { width: 1280, height: 720, scale: 1.5 } }

#[test]
fn every_request_reads_back() {
    let requests = [
        Request::Open { page: 1, url: "https://example.org/".into(), viewport: viewport(), hidden: true, load: 1 },
        Request::Navigate { page: 2, url: "about:blank".into(), load: 2 },
        Request::Go { page: 3, go: Go::Reload, load: 3 },
        Request::Resize { page: 4, viewport: viewport() },
        Request::Hidden { page: 5, hidden: false },
        Request::Focus { page: 6, focused: true },
        Request::Call { page: 7, request: 9, method: "Runtime.evaluate".into(), params: r#"{"expression":"1"}"#.into() },
        Request::Close { page: 8 },
        Request::Shutdown,
        Request::PopupIds { base: 3 << 32 },
        Request::Ime { page: 1, ime: Ime::Compose { text: "にほんご".into(), start: 4, end: 4 } },
        Request::Ime { page: 1, ime: Ime::Commit { text: "日本語".into() } },
        Request::Ime { page: 1, ime: Ime::Finish },
        Request::Ime { page: 1, ime: Ime::Cancel },
        Request::Display { render_node: 0xe280, formats: vec![(0x3432_5241, 0), (0x3432_5258, 0x0200_0000_1876_7b03)] },
        Request::Key { page: 9, key: 0x41, mods: modifier::SHIFT | modifier::CONTROL, text: String::new(), commands: vec![] },
        Request::Key { page: 9, key: 0x41, mods: modifier::CONTROL, text: String::new(), commands: vec!["moveToBeginningOfLine".into()] },
        Request::Key { page: 9, key: 0, mods: 0, text: "λ".into(), commands: vec![] },
        Request::Text { page: 10, text: "naïve 🙂".into() },
        Request::Mouse { page: 11, action: Mouse::Move, x: -3, y: 40, mods: 0 },
        Request::Mouse { page: 11, action: Mouse::Down { button: Button::Left, clicks: 2 }, x: 5, y: 6, mods: modifier::SHIFT },
        Request::Mouse { page: 11, action: Mouse::Up { button: Button::Right, clicks: 1 }, x: 5, y: 6, mods: 0 },
        Request::Mouse { page: 11, action: Mouse::Wheel { dx: 0, dy: -120 }, x: 1, y: 2, mods: modifier::CONTROL },
        Request::Mouse { page: 11, action: Mouse::Leave, x: 0, y: 0, mods: 0 },
        Request::PromptReply { prompt: 3, ok: true, values: vec!["ann".into(), "s3cr3t λ".into()] },
        Request::PromptReply { prompt: 4, ok: false, values: vec![] },
        Request::Download { download: 7, action: DownloadAction::Cancel },
        Request::Download { download: 7, action: DownloadAction::Resume },
    ];
    for request in requests {
        let (kind, payload) = request.encode();
        assert_eq!(Request::decode(kind, &payload), Ok(Some(request)));
    }
}

#[test]
fn every_push_reads_back() {
    let state = PageState { url: "https://example.org/".into(), title: "Example".into(), loading: true, progress: 0.5, can_go_back: true, can_go_forward: false, editable_focus: true };
    let pushes = [
        Push::Ready { cef: "158.0.6".into(), chromium: "158.0.8127.89".into(), api: 15100 },
        Push::State { page: 1, state },
        Push::Event { page: 1, event: PageEvent::LoadFinished, status: 200, load: 4 },
        Push::Reply { request: 4, ok: false, result: "no such node".into() },
        Push::Closed { page: 1, itself: false },
        Push::Closed { page: 2, itself: true },
        Push::Prompt { page: 1, prompt: 2, ask: Ask::Script { dialog: Dialog::Prompt, origin: "file://".into(), message: "Name?".into(), default: "λ".into() } },
        Push::Prompt { page: 1, prompt: 3, ask: Ask::Unload { message: String::new(), reload: true } },
        Push::Prompt { page: 1, prompt: 4, ask: Ask::File { mode: FileMode::OpenMultiple, title: String::new(), default: "/tmp".into(), accept: vec![".png".into(), "image/*".into()] } },
        Push::Prompt { page: 1, prompt: 5, ask: Ask::Permission { origin: "https://a.example".into(), permissions: vec!["camera".into(), "microphone".into()] } },
        Push::Prompt { page: 1, prompt: 6, ask: Ask::Auth { origin: "http://h/".into(), host: "h".into(), port: 8080, realm: "r".into(), scheme: "basic".into(), proxy: false } },
        Push::Prompt { page: 1, prompt: 7, ask: Ask::Download { download: 9, url: "http://h/f.zip".into(), name: "f.zip".into(), mime: "application/zip".into(), total: -1 } },
        Push::PromptGone { page: 1, prompt: 7 },
        Push::Download { page: 1, download: Download { id: 9, url: "http://h/f.zip".into(), path: "/tmp/f.zip".into(), received: 10, total: 20, speed: 5, status: DownloadStatus::Progress } },
        Push::PopupOpened { opener: 1, page: POPUP_BASE + 1, url: "https://id.example/auth?λ".into(), disposition: PopupDisposition::Popup },
        Push::PopupOpened { opener: POPUP_BASE + 1, page: POPUP_BASE + 2, url: String::new(), disposition: PopupDisposition::ForegroundTab },
        Push::PopupOpened { opener: 2, page: POPUP_BASE + 3, url: "about:blank".into(), disposition: PopupDisposition::BackgroundTab },
        Push::PopupOpened { opener: 2, page: POPUP_BASE + 4, url: "x".into(), disposition: PopupDisposition::NewWindow },
        Push::ImeBounds { page: 1, bounds: Some(ime::Bounds { x: -3, y: 40, width: 2, height: 24 }) },
        Push::ImeBounds { page: 1, bounds: None },
    ];
    for push in pushes {
        let (kind, payload) = push.encode();
        assert_eq!(Push::decode(kind, &payload), Ok(Some(push)));
    }
}

#[test]
fn a_popup_of_an_unknown_disposition_is_skipped() {
    let (kind, mut payload) = Push::PopupOpened { opener: 1, page: POPUP_BASE, url: "u".into(), disposition: PopupDisposition::Popup }.encode();
    if let Some(last) = payload.last_mut() { *last = 9; }
    assert_eq!(Push::decode(kind, &payload), Ok(None));
    assert_eq!(Push::decode(kind, &payload[..payload.len() - 1]), Err(Error::Truncated));
}

#[test]
fn an_unknown_kind_is_skipped_and_a_short_one_is_an_error() {
    assert_eq!(Request::decode(99, &[]), Ok(None));
    assert_eq!(Push::decode(99, &[]), Ok(None));
    let (kind, payload) = Request::Navigate { page: 2, url: "about:blank".into(), load: 2 }.encode();
    assert_eq!(Request::decode(kind, &payload[..payload.len() - 1]), Err(Error::Truncated));
}

#[test]
fn a_paint_reads_back_and_refuses_too_many_planes() {
    let paint = frame::Paint {
        page: 3,
        seq: 41,
        width: 1920,
        height: 1080,
        format: 0x3432_5241,
        modifier: 0x0200_0000_1234_5678,
        planes: vec![frame::Plane { stride: 7680, offset: 0, size: 8_294_400 }, frame::Plane { stride: 256, offset: 8_294_400, size: 65_536 }],
    };
    assert_eq!(frame::Paint::decode(&paint.encode()), Ok(paint.clone()));
    let mut bytes = paint.encode();
    bytes[36] = 5;
    assert_eq!(frame::Paint::decode(&bytes), Err(Error::Truncated));
    assert_eq!(frame::read_ack(&frame::ack(3, 41)), Ok((3, 41)));
}

fn a_paint() -> frame::Paint {
    frame::Paint { page: 3, seq: 9, width: 120, height: 80, format: 0x3432_5241, modifier: 0, planes: vec![frame::Plane { stride: 480, offset: 0, size: 38_400 }] }
}

#[test]
fn a_popup_paint_and_a_hide_read_back() {
    for (x, y) in [(10, 20), (-5, -7), (i32::MIN, i32::MAX)] {
        let popup = frame::PopupPaint { x, y, paint: a_paint() };
        assert_eq!(frame::PopupPaint::decode(&popup.encode()), Ok(popup));
    }
    let bytes = frame::PopupPaint { x: 1, y: 2, paint: a_paint() }.encode();
    assert_eq!(frame::PopupPaint::decode(&bytes[..bytes.len() - 1]), Err(Error::Truncated));
    assert_eq!(frame::PopupPaint::decode(&bytes[..6]), Err(Error::Truncated));
    assert_eq!(frame::read_hide(&frame::hide(77)), Ok(77));
    assert_eq!(frame::read_hide(&[1, 2]), Err(Error::Truncated));
    let before = romacs_record::ClassRange::new(crate::FRAME_CLASS, crate::FRAME_NAME, 4..=4);
    assert!(romacs_record::hello::agree(&crate::frame_class(), &[before]).version().is_err(), "a reader before the popup records refuses this frame socket");
}

#[test]
fn a_popup_is_clipped_to_its_view() {
    let clip = |origin, popup| frame::clip(origin, popup, (800, 600));
    let whole = frame::Clip { source: (0, 0), target: (100, 50), size: (200, 300) };
    assert_eq!(clip((100, 50), (200, 300)), Some(whole), "inside: all of it");
    assert_eq!(clip((-30, -10), (200, 300)), Some(frame::Clip { source: (30, 10), target: (0, 0), size: (170, 290) }), "above and left");
    assert_eq!(clip((700, 500), (200, 300)), Some(frame::Clip { source: (0, 0), target: (700, 500), size: (100, 100) }), "past right and bottom");
    assert_eq!(clip((-10, -10), (2000, 2000)), Some(frame::Clip { source: (10, 10), target: (0, 0), size: (800, 600) }), "larger than the view");
    assert_eq!(clip((800, 0), (10, 10)), None, "just right of the view");
    assert_eq!(clip((0, -10), (10, 10)), None, "just above the view");
    assert_eq!(clip((5, 5), (0, 10)), None, "empty");
    assert_eq!(clip((i32::MAX, i32::MAX), (u32::MAX, u32::MAX)), None, "far off");
    assert_eq!(clip((i32::MIN, i32::MIN), (u32::MAX, u32::MAX)), Some(frame::Clip { source: (1 << 31, 1 << 31), target: (0, 0), size: (800, 600) }));
}

// These lay out Linux runtimes (`libcef.so`); `macos_stage` macOS's.
#[cfg(not(target_os = "macos"))]
mod stage {
    use crate::stage::{HELPER, Runtime, find, stage};
    use std::path::Path;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("romacs-browser-stage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn both_layouts_are_found_and_others_skipped() {
        let root = scratch("find");
        let (flat, split, empty) = (root.join("flat"), root.join("split"), root.join("empty"));
        touch(&flat.join("libcef.so"));
        touch(&flat.join("icudtl.dat"));
        touch(&split.join("Release/libcef.so"));
        touch(&split.join("Resources/icudtl.dat"));
        std::fs::create_dir_all(&empty).unwrap();
        let found = find(&[empty, flat.clone(), split.clone(), root.join("missing")]);
        assert_eq!(found, vec![Runtime::Flat(flat), Runtime::Split { release: split.join("Release"), resources: split.join("Resources") }]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_split_runtime_stages_flat_beside_a_copy_of_the_helper() {
        let root = scratch("stage");
        let split = root.join("cef");
        touch(&split.join("Release/libcef.so"));
        touch(&split.join("Release/v8_context_snapshot.bin"));
        touch(&split.join("Resources/icudtl.dat"));
        touch(&split.join("Resources/locales/en-US.pak"));
        let helper = root.join("bin").join(HELPER);
        touch(&helper);
        let runtime = Runtime::at(&split).unwrap();
        let staged = stage(&runtime, &helper, &root.join("stage")).unwrap();
        for name in ["libcef.so", "v8_context_snapshot.bin", "icudtl.dat", "locales"] {
            assert!(staged.join(name).symlink_metadata().unwrap().file_type().is_symlink(), "{name} is a symlink");
        }
        let copied = staged.join(HELPER).symlink_metadata().unwrap();
        assert!(copied.file_type().is_file(), "the helper is a copy, not a link");
        assert_eq!(stage(&runtime, &helper, &root.join("stage")).unwrap(), staged, "a second call reuses it");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_runtime_that_gains_a_file_is_staged_again() {
        let root = scratch("upgrade");
        let flat = root.join("cef");
        touch(&flat.join("libcef.so"));
        touch(&flat.join("icudtl.dat"));
        let helper = root.join("bin").join(HELPER);
        touch(&helper);
        let runtime = Runtime::at(&flat).unwrap();
        let before = stage(&runtime, &helper, &root.join("stage")).unwrap();
        touch(&flat.join("chrome_100_percent.pak"));
        let after = stage(&runtime, &helper, &root.join("stage")).unwrap();
        assert_ne!(after, before, "the new file gets a new stage");
        assert!(after.join("chrome_100_percent.pak").symlink_metadata().is_ok(), "and is linked in it");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_dangling_release_link_shadows_a_resource_of_its_name() {
        let root = scratch("dangling");
        let split = root.join("cef");
        touch(&split.join("Release/libcef.so"));
        touch(&split.join("Resources/icudtl.dat"));
        touch(&split.join("Resources/extra.pak"));
        std::os::unix::fs::symlink(root.join("nowhere"), split.join("Release/extra.pak")).unwrap();
        let helper = root.join("bin").join(HELPER);
        touch(&helper);
        let staged = stage(&Runtime::at(&split).unwrap(), &helper, &root.join("stage")).unwrap();
        assert_eq!(std::fs::read_link(staged.join("extra.pak")).unwrap(), split.join("Release/extra.pak"));
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_prompts_text_is_bounded_at_a_character() {
    let long = "é".repeat(prompt::MAX_TEXT);
    let cut = prompt::bounded(&long);
    assert!(cut.len() <= prompt::MAX_TEXT && cut.chars().all(|c| c == 'é'));
    assert_eq!(prompt::bounded("short"), "short");
}

#[test]
fn character_offsets_become_utf16_units() {
    assert_eq!(ime::utf16_range("日本語", 1, 3), (1, 3));
    assert_eq!(ime::utf16_range("a😀b", 2, 3), (3, 4));
    assert_eq!(ime::utf16_range("ab", 5, 9), (2, 2));
}

#[test]
fn a_shared_memory_view_and_popup_read_back() {
    use romacs_record::surface::{PixelFormat, ShmPaint};
    let paint = ShmPaint { producer: 3, seq: 9, region: 1, offset: 64, width: 10, height: 4, stride: 40, format: PixelFormat::Bgra8Srgb };
    let view = shm::ShmView { x: 5, y: 6, view: (15, 10), starts: false, paint };
    assert_eq!(shm::ShmView::decode(&view.encode()), Ok(view));
    assert_eq!(shm::ShmView::decode(&shm::ShmView { starts: true, ..view }.encode()), Ok(shm::ShmView { starts: true, ..view }));
    assert!(view.inside() && !view.whole());
    assert!(!shm::ShmView { x: 6, ..view }.inside(), "a rectangle past the view's edge");
    assert!(shm::ShmView { x: 0, y: 0, view: (10, 4), starts: false, paint }.whole());
    assert!(shm::ShmView { x: 0, y: 0, view: (10, 9), starts: true, paint }.begins(), "the first band of a whole view");
    assert!(!shm::ShmView { x: 0, y: 0, view: (10, 9), starts: false, paint }.begins(), "a rectangle at the top");
    assert!(!shm::ShmView { x: 0, y: 4, view: (10, 9), starts: true, paint }.begins(), "a later band");
    let popup = shm::ShmPopup { x: -2, y: 7, paint };
    assert_eq!(shm::ShmPopup::decode(&popup.encode()), Ok(popup));
    assert_eq!(shm::read_whole(&shm::whole(3)), Ok(3));
}

#[test]
fn damage_is_the_bounding_box_clipped_to_the_view() {
    assert_eq!(shm::damage(&[], (100, 50)), Some((0, 0, 100, 50)), "no rect: the whole view");
    assert_eq!(shm::damage(&[(10, 5, 4, 4), (30, 20, 10, 2)], (100, 50)), Some((10, 5, 30, 17)));
    assert_eq!(shm::damage(&[(-5, -5, 10, 10), (95, 45, 10, 10)], (100, 50)), Some((0, 0, 100, 50)));
    assert_eq!(shm::damage(&[(10, 10, 2, 2), (500, 10, 5, 5)], (100, 50)), Some((10, 10, 2, 2)), "a rect outside adds nothing");
    assert_eq!(shm::damage(&[(500, 500, 5, 5)], (100, 50)), None);
}

#[cfg(target_os = "macos")]
#[test]
fn a_bundle_finds_its_helper_app_and_framework() {
    use std::path::Path;
    let program = Path::new("/s/romacs-browser.app/Contents/MacOS/romacs-browser");
    let helper = stage::subprocess_program(program);
    assert_eq!(helper, Path::new("/s/romacs-browser.app/Contents/Frameworks/romacs-browser Helper.app/Contents/MacOS/romacs-browser Helper"));
    let frameworks = Path::new("/s/romacs-browser.app/Contents/Frameworks");
    assert_eq!(normal(&stage::frameworks(program, false)), frameworks);
    assert_eq!(normal(&stage::frameworks(&helper, true)), frameworks);
    assert!(stage::info_plist("x", "org.example.x").contains("<key>LSUIElement</key><true/>"));
}

#[cfg(target_os = "macos")]
/// PATH with each `..` taking the name before it.
fn normal(path: &std::path::Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => { out.pop(); }
            part => out.push(part),
        }
    }
    out
}

#[cfg(target_os = "macos")]
mod macos_stage {
    use crate::stage::{self, FRAMEWORK, HELPER, Runtime, find};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("romacs-browser-stage-macos-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A distribution under ROOT, as CEF's lays it out, and a helper.
    fn distribution(root: &Path) -> (Runtime, PathBuf) {
        let framework = root.join("cef/Release").join(FRAMEWORK);
        for file in ["Chromium Embedded Framework", "Resources/icudtl.dat", "Resources/Info.plist", "Resources/resources.pak"] {
            touch(&framework.join(file));
        }
        touch(&root.join("bin").join(HELPER));
        (Runtime::at(&root.join("cef")).unwrap(), root.join("bin").join(HELPER))
    }

    #[test]
    fn a_distribution_stages_as_a_bundle_with_the_framework_copied_whole() {
        let root = scratch("bundle");
        let (runtime, helper) = distribution(&root);
        let release = root.join("cef/Release");
        assert_eq!(find(&[root.join("nothing"), root.join("cef")]), vec![Runtime::Flat(release)], "a distribution's Release/");
        let staged = stage::stage(&runtime, &helper, &root.join("stage")).unwrap();
        let program = stage::program(&staged);
        assert!(program.symlink_metadata().unwrap().file_type().is_file(), "the browser program is a copy");
        assert!(stage::subprocess_program(&program).is_file(), "and so is its helper app's");
        let framework = staged.join("romacs-browser.app/Contents/Frameworks").join(FRAMEWORK);
        assert!(framework.symlink_metadata().unwrap().is_dir(), "the framework is a copy, inside the bundle");
        assert_eq!(std::fs::read(framework.join("Resources/icudtl.dat")).unwrap(), b"x");
        assert!(staged.join("romacs-browser.app/Contents/Info.plist").is_file());
        assert_eq!(stage::lock_path(&program), staged.join(".lock"));
        assert_eq!(stage::stage(&runtime, &helper, &root.join("stage")).unwrap(), staged, "reused");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A stage the system's cleaner thinned is left where it is, as a
    /// helper may run from it, and a whole one is made beside it.
    #[test]
    fn a_thinned_stage_is_left_and_another_made() {
        let root = scratch("thinned");
        let (runtime, helper) = distribution(&root);
        let staged = stage::stage(&runtime, &helper, &root.join("stage")).unwrap();
        let pak = staged.join("romacs-browser.app/Contents/Frameworks").join(FRAMEWORK).join("Resources/resources.pak");
        std::fs::remove_file(&pak).unwrap();
        let again = stage::stage(&runtime, &helper, &root.join("stage")).unwrap();
        assert_ne!(again, staged, "a new stage");
        assert!(stage::program(&staged).is_file(), "the thinned one is left");
        assert!(again.join("romacs-browser.app/Contents/Frameworks").join(FRAMEWORK).join("Resources/resources.pak").is_file());
        std::fs::write(stage::program(&again), b"longer").unwrap();
        assert_ne!(stage::stage(&runtime, &helper, &root.join("stage")).unwrap(), again, "a program of another size thins it too");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A framework rebuilt in place, its directory's entries unchanged,
    /// gets a stage of its own.
    #[test]
    fn a_framework_upgraded_in_place_is_staged_again() {
        let root = scratch("upgraded");
        let (runtime, helper) = distribution(&root);
        let before = stage::stage(&runtime, &helper, &root.join("stage")).unwrap();
        let plist = root.join("cef/Release").join(FRAMEWORK).join("Resources/Info.plist");
        std::fs::write(&plist, b"<string>161.0</string>").unwrap();
        let after = stage::stage(&runtime, &helper, &root.join("stage")).unwrap();
        assert_ne!(after, before);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Staging removes a stage no helper holds once it has been idle, and
    /// a partial one; a stage a helper holds stays.
    #[test]
    fn stages_no_helper_uses_are_pruned() {
        let root = scratch("pruned");
        let (runtime, helper) = distribution(&root);
        let stages = root.join("stage");
        let [idle, held, fresh] = ["0123456789abcdef", "0123456789abcdee", "0123456789abcded"].map(|name| stages.join(name));
        let long_ago = SystemTime::now() - Duration::from_hours(2);
        for dir in [&idle, &held, &fresh] {
            touch(&dir.join(".lock"));
        }
        for dir in [&idle, &held] {
            std::fs::File::options().write(true).open(dir.join(".lock")).unwrap().set_modified(long_ago).unwrap();
        }
        let holder = std::fs::File::open(held.join(".lock")).unwrap();
        holder.lock_shared().unwrap();
        touch(&stages.join(".partial-1/file"));
        touch(&stages.join("not-a-stage/file"));
        let picked = stage::stage(&runtime, &helper, &stages).unwrap();
        assert!(picked.is_dir());
        assert!(!idle.exists(), "an idle stage no helper holds is removed");
        assert!(held.exists(), "a held one stays");
        assert!(fresh.exists(), "one picked lately stays");
        assert!(!stages.join(".partial-1").exists(), "a partial one is removed");
        assert!(stages.join("not-a-stage").exists(), "what is not a stage stays");
        drop(holder);
        std::fs::remove_dir_all(root).unwrap();
    }
}

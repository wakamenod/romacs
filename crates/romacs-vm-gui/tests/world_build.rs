//! `--world-build`: the worlds a live `--loadup` launch and a `--batch`
//! session would boot from, made usable with no window, so the user's first
//! launch and first batch session restore; a second call finds them and
//! builds nothing. Before `--batch`, it prepares the batch world alone, as
//! an installer does beside the executable (src/batch.rs). The batch world
//! is the GUI's companion: one the installation serves is not built again,
//! and one that cannot be built is a warning, not a failed build.
// Linux's: world images are written from the world arena, which macOS does not have (src/world/arena.rs).
#![cfg(target_os = "linux")]

fn build(home: &std::path::Path) -> (bool, String) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_romacs-vm-gui"))
        .args(["--loadup", "--world-build"]).env("HOME", home).env("XDG_CACHE_HOME", home.join("cache"))
        .env_remove("WAYLAND_DISPLAY").env_remove("DISPLAY").output().unwrap();
    (output.status.success(), String::from_utf8_lossy(&output.stderr).into_owned())
}

#[test]
fn world_build_prepares_the_store_once_and_needs_no_display() {
    let home = std::env::temp_dir().join(format!("romacs-world-build-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let (ok, said) = build(&home);
    assert!(ok && said.contains(r#""mode":"prepared""#) && said.contains(r#""launch":"batch""#), "{said}");
    let store = home.join("cache/romacs/worlds");
    let worlds: Vec<_> = std::fs::read_dir(&store).unwrap().map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "rwi")).collect();
    assert_eq!(worlds.len(), 2, "{worlds:?}");
    assert!(worlds.iter().all(|w| w.with_extension("json").is_file()));
    let images: Vec<_> = worlds.iter().map(|w| std::fs::metadata(w).unwrap().modified().unwrap()).collect();
    let (ok, said) = build(&home);
    assert!(ok && said.contains(r#""mode":"prepared""#), "{said}");
    let again: Vec<_> = worlds.iter().map(|w| std::fs::metadata(w).unwrap().modified().unwrap()).collect();
    assert_eq!(again, images, "a world was built again");
    // The batch world gone and its last build failed just now, so none is
    // due yet (`World::retry_in`): the GUI's world stands, the batch world
    // is a warning.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    for manifest in worlds.iter().map(|w| w.with_extension("json")) {
        if std::fs::read_to_string(&manifest).unwrap().contains("launch batch") {
            std::fs::remove_file(manifest.with_extension("rwi")).unwrap();
            std::fs::remove_file(&manifest).unwrap();
            std::fs::write(manifest.with_extension("failed"), format!(r#"{{"kind":"transient","error":"test","attempts":1,"at":{now}}}"#)).unwrap();
        }
    }
    let (ok, said) = build(&home);
    assert!(ok && said.contains(r#""event":"batch-world","ok":false"#), "{said}");
    let _ = std::fs::remove_dir_all(&home);
}

/// A GUI world's key and records come from what a session reads, not from
/// the environment `--world-build` ran in: one prepared with a launch
/// font, SHELL and the runtime tree named outright restores for a session
/// started with none of them, or naming the tree through a symlink
/// (`--world-census` restores it read only). It ends at GNU's dump point,
/// as the batch world does: no record names the builder's HOME or binds its
/// personal environment, and a session under another HOME, XDG directories
/// and window geometry restores the same world. The build says its key and
/// recipe.
#[test]
fn a_gui_world_serves_a_session_however_it_was_started() {
    use std::os::unix::fs::PermissionsExt;
    let home = std::env::temp_dir().join(format!("romacs-world-started-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let store = home.join("worlds");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
    // The tree this executable finds where it was built, named as that finds it.
    let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(std::path::Path::parent).unwrap();
    let command = |args: &[&str]| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_romacs-vm-gui"));
        // A world binds the login name its chain reads (VM2-BATCH2), from
        // LOGNAME or else USER: both are given, so the test does not depend
        // on which the host sets.
        command.arg("--loadup").arg("--world-store").arg(&store).args(args).env("HOME", &home)
            .env("USER", "builder").env("LOGNAME", "builder")
            .env("XDG_CACHE_HOME", home.join("cache")).env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data")).env_remove("ROMACS_WORLD").env_remove("ROMACS_LISP_DIR")
            .env_remove("WAYLAND_DISPLAY").env_remove("DISPLAY");
        command
    };
    let output = command(&["--world-build"]).env("ROMACS_GUI_FONT", "Monospace").env("ROMACS_GUI_FONT_SIZE", "15")
        .env("SHELL", "/bin/sh").env("ROMACS_RUNTIME_ROOT", tree).output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    let prepared = said.lines().filter_map(|line| line.strip_prefix("romacs-world: "))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| event["mode"] == "prepared" && event["recipe"][0] == "consumer romacs-vm-gui");
    let prepared = prepared.unwrap_or_else(|| panic!("no prepared GUI world: {said}"));
    assert!(prepared["key"].as_str().is_some_and(|key| key.len() == 64), "{prepared}");
    assert_eq!(prepared["lisp_errors"], serde_json::json!([]), "the tree's Romacs Lisp failed in the build: {prepared}");
    assert!(!prepared["recipe"].to_string().contains("Monospace"), "the launch font keys the world: {prepared}");
    let session = |args: &[&str]| command(args).env_remove("ROMACS_GUI_FONT").env_remove("ROMACS_GUI_FONT_SIZE")
        .env_remove("SHELL").env_remove("ROMACS_RUNTIME_ROOT").output().unwrap();
    let restored = session(&["--world-census"]);
    assert!(restored.status.success(), "the world does not serve a session started without them: {}",
            String::from_utf8_lossy(&restored.stderr));
    // The same tree named through a symlink, as a launcher's `current' link names it.
    let link = home.join("current");
    std::os::unix::fs::symlink(tree, &link).unwrap();
    let linked = command(&["--world-census"]).env("ROMACS_RUNTIME_ROOT", &link).output().unwrap();
    assert!(linked.status.success(), "the world does not serve a session naming its tree through a link: {}",
            String::from_utf8_lossy(&linked.stderr));
    let manifest = store.join(format!("{}.json", prepared["key"].as_str().unwrap()));
    let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    // The login name stays bound, as the batch world's does; the rest of the
    // builder's environment does not.
    let personal = |name: &str| ["HOME", "LANG", "LANGUAGE", "SHELL"].contains(&name) || name.starts_with("LC_") || name.starts_with("XDG_");
    for record in manifest["records"].as_array().unwrap() {
        let text = record.to_string();
        // The store's own pinned directory is under this test's HOME.
        let named = text.replace(store.to_str().unwrap(), "STORE");
        assert!(!named.contains(home.to_str().unwrap()), "a record names the builder's HOME: {text}");
        assert!(record["kind"] != "env" || !record["name"].as_str().is_some_and(personal), "a record binds the builder's environment: {text}");
    }
    let other = home.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let elsewhere = session(&["--world-census", "--geometry", "900x700"]);
    assert!(elsewhere.status.success(), "another geometry missed the world: {}", String::from_utf8_lossy(&elsewhere.stderr));
    let elsewhere = command(&["--world-census", "--geometry", "900x700"]).env("HOME", &other)
        .env("XDG_CONFIG_HOME", other.join("config")).env("XDG_DATA_HOME", other.join("data")).output().unwrap();
    assert!(elsewhere.status.success(), "another HOME missed the world: {}", String::from_utf8_lossy(&elsewhere.stderr));
    let _ = std::fs::remove_dir_all(&home);
}

/// A `--batch' session's world holds the stock theme the chain enables
/// (lisp/ui/romacs-theme.el `romacs-theme-start'): the session that prepares
/// it and one restored from it both start in `default'. The first says why
/// it booted from source under ROMACS_DIAGNOSTICS=1; the second says nothing.
#[test]
fn a_batch_world_starts_in_the_stock_theme() {
    use std::os::unix::fs::PermissionsExt;
    let home = std::env::temp_dir().join(format!("romacs-world-theme-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let store = home.join("worlds");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
    let session = |diagnostics: &str| {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_romacs-vm-gui"))
            .arg("--world-store").arg(&store)
            .args(["--batch", "--eval", "(princ (format \"THEMES %S\" custom-enabled-themes))"])
            .env("HOME", &home).env("XDG_CACHE_HOME", home.join("cache")).env("ROMACS_DIAGNOSTICS", diagnostics)
            .env_remove("WAYLAND_DISPLAY").env_remove("DISPLAY").output().unwrap();
        (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
    };
    // Booting from source while the world is built says why, when asked.
    let (said, err) = session("1");
    assert!(said.contains("THEMES (default)") && err.contains(r#""mode":"source""#) && err.contains(r#""reason""#), "{said}\n{err}");
    let image = || std::fs::read_dir(&store).unwrap().filter_map(Result::ok).any(|e| e.path().extension().is_some_and(|x| x == "rwi"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while !image() && std::time::Instant::now() < deadline { std::thread::sleep(std::time::Duration::from_millis(500)); }
    assert!(image(), "no batch world was built in {}", store.display());
    // Restored, and as quiet as GNU's batch by default.
    let (said, err) = session("");
    assert!(said.contains("THEMES (default)") && !err.contains("romacs-world"), "{said}\n{err}");
    let _ = std::fs::remove_dir_all(&home);
}

/// What a batch session answers about its HOME, user, locale and the
/// variables startup computes from them.
const STARTUP_STATE: &str = "(prin1 (list user-emacs-directory current-language-environment locale-coding-system
  (user-login-name) (getenv \"HOME\") project-list-file shell-file-name
  (mapcar (lambda (v) (cons v (and (boundp v) (symbol-value v)))) romacs-loadup-delayed-init-variables)))";

/// Every file under DIR, with its length and modification time.
fn files(dir: &std::path::Path) -> Vec<(std::path::PathBuf, u64, std::time::SystemTime)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
        let meta = entry.metadata().unwrap();
        if meta.is_dir() { found.extend(files(&entry.path())) } else { found.push((entry.path(), meta.len(), meta.modified().unwrap())) }
    }
    found.sort();
    found
}

/// An installation's batch world (`--world-build --batch` into
/// `EXECUTABLE.worlds`), built under one HOME, user directory and locale,
/// serves a session under another as a boot from source there answers:
/// it holds no record of the builder's HOME, XDG directories, user name or
/// locale, the session only reads its store, and makes none of its own.
#[test]
fn an_installed_batch_world_serves_any_home() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("installed-world-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (bin, a, b) = (root.join("bin"), root.join("home-a"), root.join("home-b"));
    for dir in [&bin, &a, &b] { std::fs::create_dir_all(dir).unwrap(); }
    // An installation as tools/package-release lays one out: PREFIX/bin/
    // holds the executable, and PREFIX/share/romacs the runtime tree it
    // finds there (host::runtime_root), here this checkout's.
    let exe = bin.join("romacs-vm-gui");
    std::fs::hard_link(env!("CARGO_BIN_EXE_romacs-vm-gui"), &exe)
        .or_else(|_| std::fs::copy(env!("CARGO_BIN_EXE_romacs-vm-gui"), &exe).map(drop)).unwrap();
    std::fs::create_dir_all(root.join("share")).unwrap();
    std::os::unix::fs::symlink(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."), root.join("share/romacs")).unwrap();
    let installed = bin.join("romacs-vm-gui.worlds");
    let command = |home: &std::path::Path, lang: &str| {
        let mut command = std::process::Command::new(&exe);
        // A world binds the login name its chain reads (VM2-BATCH2): both
        // homes give the same, so the test does not pass by inheritance.
        // SHELL is each process's, as GNU's init_callproc reads it.
        command.current_dir(home).env("HOME", home).env("LANG", lang).env("XDG_CACHE_HOME", home.join("cache"))
            .env("USER", "builder").env("LOGNAME", "builder").env("NAME", "A Builder").env("SHELL", "/bin/sh")
            .env_remove("XDG_CONFIG_HOME").env_remove("LC_ALL").env_remove("LC_CTYPE")
            .env_remove("LC_MESSAGES").env_remove("LANGUAGE").env_remove("ROMACS_WORLD")
            // The tree the installation finds, not one the environment names.
            .env_remove("ROMACS_RUNTIME_ROOT").env_remove("ROMACS_LISP_DIR")
            .env_remove("WAYLAND_DISPLAY").env_remove("DISPLAY");
        command
    };
    let output = command(&a, "en_US.UTF-8").env("XDG_CONFIG_HOME", a.join("config"))
        .arg("--world-store").arg(&installed).args(["--world-build", "--batch"]).output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && said.contains(r#""launch":"batch""#), "{said}");
    let manifests: Vec<_> = files(&installed).into_iter().map(|(path, ..)| path)
        .filter(|path| path.extension().is_some_and(|x| x == "json")).collect();
    assert_eq!(manifests.len(), 1, "{manifests:?}");
    let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifests[0]).unwrap()).unwrap();
    let personal = |name: &str| ["HOME", "USER", "LANG", "LANGUAGE", "SHELL"].contains(&name) || name.starts_with("LC_") || name.starts_with("XDG_");
    for record in manifest["records"].as_array().unwrap() {
        let text = record.to_string();
        assert!(!text.contains(a.to_str().unwrap()), "a record names the builder's HOME: {text}");
        assert!(record["kind"] != "env" || !record["name"].as_str().is_some_and(personal), "a record binds the builder's environment: {text}");
    }
    let before = files(&installed);
    let session = |world: bool| {
        let mut command = command(&b, "C.UTF-8");
        command.env("ROMACS_DIAGNOSTICS", "1").env("SHELL", "/bin/bash").args(["-Q", "--batch", "--eval", STARTUP_STATE]);
        if !world { command.env("ROMACS_WORLD", "off"); }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
    };
    let (restored, said) = session(true);
    assert!(said.contains(r#""installed":true"#), "the installed world was not restored: {said}");
    let (source, _) = session(false);
    assert!(restored.contains(b.to_str().unwrap()) && restored.contains("\"/bin/bash\""), "{restored}");
    assert_eq!(restored, source);
    assert_eq!(files(&installed), before, "the session wrote in the installation's store");
    let made = b.join("cache/romacs/worlds");
    assert!(!made.exists(), "the session made a store: {:?}", files(&b.join("cache")));
    // `--world-build` for this executable builds the GUI's world and finds
    // the installation's batch world: no second one.
    let c = root.join("home-c");
    std::fs::create_dir_all(&c).unwrap();
    let output = command(&c, "C.UTF-8").args(["--loadup", "--world-build"]).output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && said.contains(r#""skipped""#) && !said.contains(r#""launch":"batch""#), "{said}");
    let built: Vec<_> = files(&c.join("cache/romacs/worlds")).into_iter().filter(|(path, ..)| path.extension().is_some_and(|x| x == "rwi")).collect();
    assert_eq!(built.len(), 1, "{built:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// An installation's GUI world (`--world-build` into `EXECUTABLE.worlds`,
/// as an installer runs it) serves a launch under any HOME: the launch finds
/// it beside the executable before any store of the user's, restores it
/// read only without asking its records again (a recorded fact that now
/// differs, here an unset variable now set, is not looked at), writes
/// nothing there and makes no store of its own. The build fills the
/// store's digest cache, which a launch only reads.
#[test]
fn an_installed_gui_world_serves_any_home_without_asking_its_records() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("installed-gui-world-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (bin, a, b) = (root.join("bin"), root.join("home-a"), root.join("home-b"));
    for dir in [&bin, &a, &b] { std::fs::create_dir_all(dir).unwrap(); }
    let exe = bin.join("romacs-vm-gui");
    std::fs::hard_link(env!("CARGO_BIN_EXE_romacs-vm-gui"), &exe)
        .or_else(|_| std::fs::copy(env!("CARGO_BIN_EXE_romacs-vm-gui"), &exe).map(drop)).unwrap();
    std::fs::create_dir_all(root.join("share")).unwrap();
    std::os::unix::fs::symlink(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."), root.join("share/romacs")).unwrap();
    let installed = bin.join("romacs-vm-gui.worlds");
    let command = |home: &std::path::Path| {
        let mut command = std::process::Command::new(&exe);
        command.current_dir(home).env("HOME", home).env("XDG_CACHE_HOME", home.join("cache"))
            .env("XDG_CONFIG_HOME", home.join("config")).env("USER", "builder").env("LOGNAME", "builder")
            .env_remove("ROMACS_WORLD").env_remove("ROMACS_RUNTIME_ROOT").env_remove("ROMACS_LISP_DIR")
            .env_remove("EMACS_TEST_DIRECTORY").env_remove("WAYLAND_DISPLAY").env_remove("DISPLAY");
        command
    };
    let output = command(&a).arg("--loadup").arg("--world-store").arg(&installed).arg("--world-build").output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && said.contains(r#""mode":"prepared""#), "{said}");
    assert!(std::fs::read_dir(installed.join("ids")).unwrap().next().is_some(), "the build left the digest cache empty");
    let before = files(&installed);
    let census = command(&b).env("EMACS_TEST_DIRECTORY", "/elsewhere").args(["--loadup", "--world-census"]).output().unwrap();
    assert!(census.status.success(), "the installed world did not serve: {}", String::from_utf8_lossy(&census.stderr));
    assert_eq!(files(&installed), before, "a launch wrote to the installation's store");
    assert!(!b.join("cache/romacs/worlds").exists(), "a launch made a store of its own");
    // The installer asks every record again before it keeps a world: a
    // recorded fact that changed builds the batch world anew, as the GUI's.
    let again = command(&a).env("EMACS_TEST_DIRECTORY", "/elsewhere").arg("--loadup").arg("--world-store").arg(&installed)
        .arg("--world-build").output().unwrap();
    let said = String::from_utf8_lossy(&again.stderr);
    let batch_prepared = said.lines().filter_map(|line| line.strip_prefix("romacs-world: "))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .any(|event| event["launch"] == "batch" && event["mode"] == "prepared");
    assert!(again.status.success() && batch_prepared && !said.contains("skipped"), "{said}");
    // An installation's store without this launch's world: the census, as a
    // launch, goes on to the user's store.
    let c = root.join("home-c");
    let user = c.join("cache/romacs/worlds");
    std::fs::create_dir_all(&user).unwrap();
    std::fs::set_permissions(&user, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let built = command(&c).arg("--loadup").arg("--world-store").arg(&user).arg("--world-build").output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    for entry in std::fs::read_dir(&installed).unwrap().map(Result::unwrap) {
        if entry.path().extension().is_some_and(|x| x == "json") { std::fs::remove_file(entry.path()).unwrap(); }
    }
    let census = command(&c).args(["--loadup", "--world-census"]).output().unwrap();
    assert!(census.status.success(), "the user's world did not serve: {}", String::from_utf8_lossy(&census.stderr));
    let _ = std::fs::remove_dir_all(&root);
}

/// A world built over a tree whose Romacs Lisp signals is built, and its
/// preparation says each error with its file and line (`lisp_errors`), for
/// an installer to refuse.
#[test]
fn a_world_built_over_broken_lisp_says_which_file_and_line() {
    let home = std::env::temp_dir().join(format!("romacs-world-lisp-errors-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let tree = home.join("tree");
    std::fs::create_dir_all(&tree).unwrap();
    let checkout = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    for dir in ["lisp", "etc"] {
        let linked = std::process::Command::new("cp").arg("-as").arg(checkout.join(dir)).arg(tree.join(dir)).status().unwrap();
        assert!(linked.success(), "a tree of links to the checkout's {dir}");
    }
    let popup = tree.join("lisp/ui/romacs-popup.el");
    let text = std::fs::read_to_string(&popup).unwrap();
    std::fs::remove_file(&popup).unwrap();
    std::fs::write(&popup, format!("{text}\n(error \"broken on purpose\")\n")).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_romacs-vm-gui"))
        .args(["--loadup", "--world-store"]).arg(home.join("worlds")).arg("--world-build")
        .env("HOME", &home).env("XDG_CACHE_HOME", home.join("cache")).env("ROMACS_RUNTIME_ROOT", &tree)
        .env_remove("ROMACS_WORLD").env_remove("ROMACS_LISP_DIR").env_remove("WAYLAND_DISPLAY").env_remove("DISPLAY")
        .output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    let prepared = said.lines().filter_map(|line| line.strip_prefix("romacs-world: "))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| event["mode"] == "prepared" && event["recipe"][0] == "consumer romacs-vm-gui");
    let prepared = prepared.unwrap_or_else(|| panic!("no prepared GUI world: {said}"));
    let errors = prepared["lisp_errors"].as_array().unwrap_or_else(|| panic!("{prepared}"));
    assert_eq!(errors.len(), 1, "{prepared}");
    let named = tree.canonicalize().unwrap().join("lisp/ui/romacs-popup.el");
    assert_eq!(errors[0]["file"], named.to_string_lossy().as_ref(), "{prepared}");
    assert!(errors[0]["line"].as_u64().is_some_and(|line| line > 1), "{prepared}");
    let _ = std::fs::remove_dir_all(&home);
}

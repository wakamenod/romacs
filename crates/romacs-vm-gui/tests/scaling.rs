//! The batch scaling probes (harness/scaling/probes.el, run by
//! harness/scaling_live.py) against this build: every subsystem probe's
//! empirical exponent, its work at K*N against its work at N in fresh
//! sessions, within its budget, or reported as known, ticketed debt. A
//! per-item derivation over a growing collection fails here, with the
//! probe and its exponent, instead of surfacing as a slow session. The
//! harness's pure parts (exponents, verdicts, overrides) run first.
use std::path::Path;
use std::process::Command;

// Linux's: the harness bounds each session under prlimit(1), util-linux's, which macOS lacks.
#[cfg(target_os = "linux")]
#[test]
fn scaling_harness_verdicts() {
    let output = Command::new("python3")
        .args(["-m", "unittest", "-v", "test_scaling_live"])
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("harness"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && !stderr.contains("skipped"), "SCALING_VERDICTS: {stderr}");
}

// Linux's: the harness bounds each session under prlimit(1), util-linux's, which macOS lacks.
#[cfg(target_os = "linux")]
#[test]
fn batch_probes_scale_within_their_budgets() {
    let out = std::env::temp_dir().join(format!("romacs-scaling-{}", std::process::id()));
    let output = Command::new("python3")
        .arg("-B")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("harness/scaling_live.py"))
        .args(["--binary", env!("CARGO_BIN_EXE_romacs-vm-gui"), "--mode", "batch", "--output"])
        .arg(&out)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(out.join("home"));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("PASS in"),
        "SCALING_PROBES (report in {}):\n{stdout}{}", out.display(), String::from_utf8_lossy(&output.stderr));
    let _ = std::fs::remove_dir_all(&out);
}

/// A GUI probe whose setup signals ends its session at once, exit 1 with
/// the error written where the count would go, rather than the timer that
/// ran it logging the error and the session waiting for the harness's
/// time-out. The setup's idle timer fires through `timer-event-handler`,
/// which logs and swallows a timer's error.
#[test]
fn a_gui_probe_error_ends_its_session_at_once() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("scaling-error-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("probes")).unwrap();
    std::fs::write(dir.join("probes/broken.el"), "(scaling-probe broken :gui t :n 1 :setup (error \"Setup broke at %s\" n) :body nil)\n").unwrap();
    let out = dir.join("out.json");
    let form = format!("(let ((scaling--probe-directory {:?})) (timer-event-handler (scaling-gui-start 'broken 3 {:?})))",
                       dir.join("probes"), out);
    let output = Command::new(env!("CARGO_BIN_EXE_romacs-vm-gui"))
        .arg("-Q").arg("--batch")
        .arg("-l").arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("harness/scaling/probes.el"))
        .args(["--eval", &form, "--eval", "(princ \"SURVIVED\")"])
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .output()
        .unwrap();
    let written = std::fs::read_to_string(&out).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!((output.status.code(), written.as_str()), (Some(1), r#"{"error":"Setup broke at 3"}"#),
        "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

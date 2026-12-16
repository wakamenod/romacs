//! A function loaded from a compiled-Lisp artifact, end to end (romacs#364):
//! a batch session over a fresh store compiles the library it requires, the
//! next takes that artifact and compiles nothing, and in each the function
//! is a compiled closure to the predicates, `cl-typep', cl-generic's
//! dispatch, `cl-prin1', `describe-function' and `disassemble'. With
//! compiled Lisp off, the same function is interpreted.
// Linux's: world images are written from the world arena, which macOS does not have (src/world/arena.rs).
#![cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::process::Command;

const LIBRARY: &str = ";;; -*- lexical-binding: t -*-
(defun hk-f (n) (let ((s 0)) (dotimes (_ n) (setq s (1+ s))) s))
(provide 'hk)
";

/// What a session writes, after requiring the library, to the file named
/// result in its HOME: its stats' :taken and :compiled, then what the
/// function is to each reader.
const FORM: &str = r#"(let ((result
       (condition-case err
           (progn
             (require 'hk)
             (cl-defgeneric hk-kind (f))
             (cl-defmethod hk-kind ((_ compiled-function)) 'compiled)
             (cl-defmethod hk-kind ((_ interpreted-function)) 'interpreted)
             (cl-defgeneric hk-closure (f))
             (cl-defmethod hk-closure ((_ closure)) 'closure)
             (let ((f (symbol-function 'hk-f)) (s (romacs-compiled-lisp-stats)))
               (list (plist-get s :taken) (plist-get s :compiled)
                     (hk-f 3) (type-of f) (compiled-function-p f) (closurep f)
                     (byte-code-function-p f) (interpreted-function-p f)
                     (cl-typep f 'compiled-function) (hk-kind f) (hk-closure f)
                     (cl-prin1-to-string f)
                     (progn (describe-function 'hk-f)
                            (with-current-buffer (help-buffer)
                              (and (string-search "compiled-closure" (buffer-string)) t)))
                     (condition-case e
                         (with-temp-buffer (disassemble f (current-buffer))
                           (and (string-search "no byte code" (buffer-string)) t))
                       (error (car e))))))
         (error (list 'error err)))))
  (with-temp-file (expand-file-name "result" (getenv "HOME"))
    (prin1 result (current-buffer))))"#;

/// What a function from an artifact is, after :taken and :compiled: GNU's
/// readers see compiled code that is not byte code.
const COMPILED: &str = r##"3 compiled-closure t t nil nil t compiled closure "#<compiled-closure>" t t"##;

/// A fresh directory for one test's sessions and store, removed on drop.
struct Root(PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("romacs-compiled-predicates-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("lib")).unwrap();
        std::fs::write(root.join("lib/hk.el"), LIBRARY).unwrap();
        // Beside an `.elc', GNU would load compiled code, so Romacs does.
        std::fs::write(root.join("lib/hk.elc"), "").unwrap();
        Self(root)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A batch session in the fresh HOME ROOT/NAME over ROOT's store, compiled
/// Lisp ON or off: (TAKEN COMPILED REST), REST what it wrote after them.
fn session(root: &Path, name: &str, on: bool) -> (u64, u64, String) {
    let home = root.join(name);
    for dir in ["config", "cache", "tmp"] {
        std::fs::create_dir_all(home.join(dir)).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_romacs-vm-gui"))
        .args(["-Q", "--batch", "-L"]).arg(root.join("lib")).args(["--eval", FORM])
        .env_clear().env("PATH", "/usr/bin:/bin").env("HOME", &home).env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_CACHE_HOME", home.join("cache")).env("TMPDIR", home.join("tmp")).env("LANG", "C.UTF-8")
        .env("ROMACS_COMPILED_LISP", if on { "on" } else { "off" }).env("ROMACS_COMPILED_LISP_STORE", root.join("store"))
        .envs(["ROMACS_RUNTIME_ROOT", "ROMACS_LISP_DIR", "LD_LIBRARY_PATH"].iter()
              .filter_map(|name| Some((name, std::env::var_os(name)?))))
        .output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{name}: {stderr}");
    let written = std::fs::read_to_string(home.join("result")).unwrap_or_else(|e| panic!("{name}: no result ({e}): {stderr}"));
    let fields: Vec<&str> = written.trim().trim_start_matches('(').trim_end_matches(')').splitn(3, ' ').collect();
    let [taken, compiled, rest] = fields.as_slice() else { panic!("{name}: {written}\n{stderr}") };
    let count = |field: &str| field.parse::<u64>().unwrap_or_else(|_| panic!("{name}: {written}\n{stderr}"));
    (count(taken), count(compiled), (*rest).to_owned())
}

#[test]
fn a_function_from_an_artifact_is_a_compiled_closure() {
    let root = Root::new("on");
    let (_, compiled, cold) = session(&root.0, "cold", true);
    assert!(compiled >= 1, "the first session compiled nothing: {cold}");
    assert_eq!(cold, COMPILED, "the session that compiled it");
    let (taken, compiled, warm) = session(&root.0, "warm", true);
    assert_eq!((taken >= 1, compiled), (true, 0), "the second session took no artifact or compiled again: {warm}");
    assert_eq!(warm, COMPILED, "the session that took its artifact");
    let (taken, compiled, off) = session(&root.0, "off", false);
    assert_eq!((taken, compiled), (0, 0), "compiled Lisp off: {off}");
    // How it prints and what help says of it are the interpreter's.
    assert!(off.starts_with("3 interpreted-function nil t nil t nil interpreted closure "), "compiled Lisp off: {off}");
}

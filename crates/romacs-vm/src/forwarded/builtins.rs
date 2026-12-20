//! Variables with native storage, in the order that assigns each forwarded place.
//! Both tables use the same declaration and initial value types.

/// GNU `enum Lisp_Fwd_Predicate`, checked by `store_symval_forwarding` for a
/// non-nil value stored into a per-buffer variable. Only the predicates of
/// variables Romacs defines are present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Predicate {
    Integerp,
    Stringp,
    Symbolp,
    /// `FWDPRED_Qfraction`: a number in `fraction`'s `range` (0.0 . 1.0).
    Fraction,
    /// `FWDPRED_Qvertical_scroll_bar`, `FWDPRED_Qoverwrite_mode`: one of the
    /// `choice` list `syms_of_buffer` puts on the predicate symbol.
    Choice(&'static [&'static str]),
}

/// A C initial value. Heap shapes are built fresh on first access.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Init {
    Nil,
    True,
    Fixnum(i64),
    Symbol(&'static str),
    Str(&'static str),
    /// `make_float` (X).
    Float(f64),
    /// `build_string` (getenv (NAME) ?: FALLBACK), read at startup: in every
    /// process, so a world holds none (`Vm::reseed_environment_variables`).
    Getenv(&'static str, &'static str),
    SystemName,
    SourceDirectory,
    /// A proper list of the given elements.
    List(&'static [Init]),
    /// `make_nil_vector` (N).
    NilVector(usize),
    /// A vector of the given elements.
    Vector(&'static [Init]),
    /// Every `DEFVAR_BOOL`'s symbol (lread.c `defvar_bool`).
    BooleanVars,
    /// `init_editfns`: uname's release.
    OsRelease,
    /// sysconf (`_SC_ARG_MAX`) / 4 (callproc.c:2249).
    CommandLineMax,
    /// A file name under `host::runtime_root` (GNU's installation-relative
    /// directories). The flag adds a
    /// final slash, as file-name-as-directory does.
    RuntimeFile(&'static str, bool),
    /// `init_cmdargs`: the running executable's file name (true) or its
    /// directory, with a final slash (false).
    Invocation(bool),
    /// `init_editfns`: user-login-name, user-real-login-name or user-full-name.
    UserIdentity(&'static str),
    Cons(&'static Init, &'static Init),
    /// `Fmake_char_table` (PURPOSE, INIT), then these range writes.
    CharTable(&'static CharTableInit),
    /// `make_float` of the seconds every collection so far took.
    GcElapsed,
}

#[derive(Debug)]
pub(crate) struct CharTableInit {
    pub purpose: Option<&'static str>,
    /// The extra slots' values, as many as PURPOSE's char-table-extra-slots
    /// (realized with the symbol, `initialize_case_table_slot`).
    pub extras: &'static [Init],
    pub init: Init,
    pub ranges: &'static [(u32, u32, Init)],
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Kind {
    /// `DEFVAR_LISP`.
    Lisp(Init),
    /// `DEFVAR_BOOL`.
    Bool(bool),
    /// `DEFVAR_INT` uses an `intmax_t` in GNU. These slots take fixnums.
    Int(i64),
    /// `DEFVAR_PER_BUFFER`. The buffer may inherit the default unless
    /// `per_buffer::ALWAYS_LOCAL` marks this place as local in every buffer.
    PerBuffer { default: Init, predicate: Option<Predicate> },
    /// A context cell of each input stream (`Fwd::Stream`), nil in a new
    /// stream, of the class GNU defines it in.
    Stream(StreamClass),
}

/// The GNU class of an input stream's context cell, which decides the
/// operations its watchers see (command-loop DESIGN §2.1, pinned probe):
/// `set-default` reports `set` once, or twice for a C global; an unbind
/// reports `set` (KBOARD), `set` then `unlet` (a C global) or `unlet` (a
/// Lisp variable).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamClass {
    /// `DEFVAR_KBOARD`.
    Kboard,
    /// `DEFVAR_LISP`.
    Global,
    /// A Lisp `defvar`.
    Lisp,
}

pub(crate) struct CVariable {
    pub name: &'static str,
    /// GNU 32.0.50 source of the DEFVAR (provenance; checked by the tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub gnu: &'static str,
    pub kind: Kind,
}

/// Built-ins reached by the bootstrap, runtime and packages. Images
/// store the index within each kind, so declaration order matters.
pub(crate) static C_VARIABLES: &[CVariable] = &[
    // The collector's pacing reads both (`Vm::collection_due`), scaling the
    // percentage internally. The threshold starts at 128 MiB, not GNU's
    // 800000: a floor that bounds the garbage between collections whatever
    // the heap's size (ledger/divergences VM2-GC-PACING).
    CVariable { name: "gc-cons-percentage", gnu: "alloc.c:7448", kind: Kind::Lisp(Init::Float(0.1)) },
    CVariable { name: "gc-cons-threshold", gnu: "alloc.c:7434", kind: Kind::Int(128 << 20) },
    // benchmark.el's `benchmark-run' reads both around its body.
    CVariable { name: "gc-elapsed", gnu: "alloc.c:7536", kind: Kind::Lisp(Init::GcElapsed) },
    CVariable { name: "gcs-done", gnu: "alloc.c:7539", kind: Kind::Int(0) },
    // cl-generic's dispatcher compiler checks whether GNU is being dumped.
    CVariable { name: "purify-flag", gnu: "alloc.c:7487", kind: Kind::Lisp(Init::Nil) },
    // GNU warning text expands command keys while compiling obsolete method calls.
    CVariable { name: "overriding-local-map", gnu: "keyboard.c:14137", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "tab-width", gnu: "buffer.c:5284", kind: Kind::PerBuffer { default: Init::Fixnum(8), predicate: Some(Predicate::Integerp) } },
    CVariable { name: "noninteractive", gnu: "emacs.c:3534", kind: Kind::Bool(false) },
    CVariable { name: "auto-window-vscroll", gnu: "window.c:9296", kind: Kind::Bool(true) },
    CVariable { name: "inhibit-point-motion-hooks", gnu: "textprop.c:2412", kind: Kind::Lisp(Init::True) },
    CVariable { name: "inhibit-modification-hooks", gnu: "insdel.c:2575", kind: Kind::Bool(false) },
    CVariable { name: "overriding-plist-environment", gnu: "fns.c:6809", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "selective-display", gnu: "buffer.c:5475", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    // No Lisp sets its default; gnosis's dashboard and source choices set it.
    CVariable { name: "header-line-format", gnu: "buffer.c:5158", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "inhibit-field-text-motion", gnu: "editfns.c:4830", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "buffer-invisibility-spec", gnu: "buffer.c:5849", kind: Kind::PerBuffer { default: Init::True, predicate: None } },
    CVariable { name: "overlay-arrow-variable-list", gnu: "xdisp.c:38716", kind: Kind::Lisp(Init::List(&[Init::Symbol("overlay-arrow-position")])) },
    CVariable { name: "frame-internal-parameters", gnu: "frame.c:7764", kind: Kind::Lisp(Init::List(&[Init::Symbol("undeleted"), Init::Symbol("cloned-from"), Init::Symbol("frame-id"), Init::Symbol("name"), Init::Symbol("parent-id"), Init::Symbol("window-id")])) },
    CVariable { name: "minor-mode-map-alist", gnu: "keymap.c:3366", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "max-lisp-eval-depth", gnu: "eval.c:4424", kind: Kind::Int(1600) },
    CVariable { name: "lisp-eval-depth-reserve", gnu: "eval.c:4434", kind: Kind::Int(200) },
    CVariable { name: "current-time-list", gnu: "timefns.c:2110", kind: Kind::Bool(false) },
    // Chain: subr.el form 303 (line 3929) `read-char-from-minibuffer-map'.
    // keymap.c:3364 initialises it with Fmake_sparse_keymap (Qnil).
    CVariable { name: "minibuffer-local-map", gnu: "keymap.c:3362", kind: Kind::Lisp(Init::List(&[Init::Symbol("keymap")])) },
    // Census (first failure of a file at 6eb76ddc, WARM and COLD counts):
    // 19/19 files.
    CVariable { name: "system-type", gnu: "emacs.c:3500", kind: Kind::Lisp(Init::Symbol(super::build_system::SYSTEM_TYPE)) },
    CVariable { name: "system-name", gnu: "editfns.c:4858", kind: Kind::Lisp(Init::SystemName) },
    // GNU expands "../" against the build-time PATH_DUMPLOADSEARCH's first
    // entry (the source lisp directory). Preserve that build source root,
    // not the runtime working directory or the oracle's separate checkout.
    CVariable { name: "source-directory", gnu: "lread.c:5724", kind: Kind::Lisp(Init::SourceDirectory) },
    // 3/3 files; dispnew.c initialises it to nil.
    CVariable { name: "standard-display-table", gnu: "dispnew.c:7560", kind: Kind::Lisp(Init::Nil) },
    // 2/1 files. emacs.c:3611 uses the version of the pinned GNU build.
    CVariable { name: "emacs-version", gnu: "emacs.c:3604", kind: Kind::Lisp(Init::Str("32.0.50")) },
    // 1/0 files; keyboard.c:13955 XSETINT (Vhelp_char, Ctl ('H')).
    CVariable { name: "help-char", gnu: "keyboard.c:13951", kind: Kind::Lisp(Init::Fixnum(8)) },
    // 1/0 files; window.c: list1 (Fcons (Qclone_of, Qt)).
    CVariable { name: "window-persistent-parameters", gnu: "window.c:9550", kind: Kind::Lisp(Init::List(&[Init::Cons(&Init::Symbol("clone-of"), &Init::True)])) },
    // 0/1 files; window.c initialises it to nil.
    CVariable { name: "scroll-preserve-screen-position", gnu: "window.c:9304", kind: Kind::Lisp(Init::Nil) },
    // GNU window.el's split-window (window.el:5755-5756, 5843) reads these
    // three window.c variables on every split (prims/window.rs). C values:
    // window.c:9548 Qwindow_size, :9510 nil, :9584 false.
    CVariable { name: "window-combination-limit", gnu: "window.c:9512", kind: Kind::Lisp(Init::Symbol("window-size")) },
    CVariable { name: "window-combination-resize", gnu: "window.c:9491", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "window-resize-pixelwise", gnu: "window.c:9575", kind: Kind::Bool(false) },
    // Variable harness (R216 task 2). locate-library (subr.el:3440)
    // reaches both lists through get-load-suffixes (lread.c:961).
    // GNU 32.0.50 was built with modules, so .so leads the search.
    // These are the C defaults before jka-cmpr-hook.el adds .gz.
    CVariable { name: "load-suffixes", gnu: "lread.c:5580", kind: Kind::Lisp(Init::List(&[Init::Str(".so"), Init::Str(".elc"), Init::Str(".el")])) },
    CVariable { name: "load-file-rep-suffixes", gnu: "lread.c:5616", kind: Kind::Lisp(Init::List(&[Init::Str("")])) },
    // Romacs loads no native modules, so nil, as GNU built without them.
    CVariable { name: "module-file-suffix", gnu: "lread.c:5595", kind: Kind::Lisp(Init::Nil) },
    // In the warm census pcase.el form 12 (line 173) read after-load-alist
    // and form 52 (line 1190) bound current-load-list.
    // The loader binds current-load-list for each file and publishes
    // the completed entry in load-history. See VM2-LOADHIST1.
    CVariable { name: "after-load-alist", gnu: "lread.c:5637", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "current-load-list", gnu: "lread.c:5693", kind: Kind::Lisp(Init::Nil) },
    // `load' binds these as a `let' does, so their watchers see GNU's
    // forwarded restore: `set', then `unlet'.
    CVariable { name: "load-file-name", gnu: "lread.c:5672", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "load-true-file-name", gnu: "lread.c:5680", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "load-in-progress", gnu: "lread.c:5633", kind: Kind::Bool(false) },
    // eval-buffer and eval-region in lisp/vm/prelude.el bind eval-buffer-list
    // for the backtrace and update load-history (VM2-LOADHIST1).
    CVariable { name: "load-history", gnu: "lread.c:5652", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "eval-buffer-list", gnu: "lread.c:5771", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "enable-recursive-minibuffers", gnu: "minibuf.c:2603", kind: Kind::Bool(false) },
    // read-from-minibuffer / read-string (prims/minibuf.rs):
    // the C variables read_minibuf and its command loop read. All nil/false
    // in C except history-add-new-input (minibuf.c:2594) and the prompt
    // properties (minibuf.c:2697, list2 (Qread_only, Qt); GNU's faces.el:2914
    // appends `face minibuffer-prompt' from Lisp).
    CVariable { name: "unread-command-events", gnu: "keyboard.c:13776", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "executing-kbd-macro", gnu: "macros.c:435", kind: Kind::Lisp(Init::Nil) },
    // The command loop's Lisp half (lisp/vm/keyboard.el) advances it per
    // event read from the macro (keyboard.c read_char).
    CVariable { name: "executing-kbd-macro-index", gnu: "macros.c:439", kind: Kind::Int(0) },
    // Counted by the same Lisp half; repeat.el compares num-input-keys.
    CVariable { name: "num-input-keys", gnu: "keyboard.c:13920", kind: Kind::Int(0) },
    CVariable { name: "num-nonmacro-input-events", gnu: "keyboard.c:13926", kind: Kind::Int(0) },
    CVariable { name: "inhibit-interaction", gnu: "minibuf.c:2708", kind: Kind::Bool(false) },
    CVariable { name: "minibuffer-allow-text-properties", gnu: "minibuf.c:2684", kind: Kind::Bool(false) },
    CVariable { name: "minibuffer-prompt-properties", gnu: "minibuf.c:2693", kind: Kind::Lisp(Init::List(&[Init::Symbol("read-only"), Init::True])) },
    CVariable { name: "history-add-new-input", gnu: "minibuf.c:2589", kind: Kind::Lisp(Init::True) },
    CVariable { name: "minibuffer-setup-hook", gnu: "minibuf.c:2564", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "debug-on-error", gnu: "eval.c:4485", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "debugger-stack-frame-as-list", gnu: "eval.c:4529", kind: Kind::Bool(false) },
    // Its writes arm the call boundary's next-call hook (`Vm::debug_hooks_changed`).
    CVariable { name: "debug-on-next-call", gnu: "eval.c:4515", kind: Kind::Bool(false) },
    CVariable { name: "signal-hook-function", gnu: "eval.c:4487", kind: Kind::Lisp(Init::Nil) },
    // Variable harness (R216 task 2): a DEFVAR_INT that subr.el reads.
    CVariable { name: "undo-limit", gnu: "undo.c:437", kind: Kind::Int(160_000) },
    CVariable { name: "undo-outer-limit", gnu: "undo.c:459", kind: Kind::Lisp(Init::Fixnum(24_000_000)) },
    CVariable { name: "undo-outer-limit-function", gnu: "undo.c:476", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "undo-strong-limit", gnu: "undo.c:447", kind: Kind::Int(240_000) },
    // Variable harness (R216 task 2) and ledger/divergences VM2-VARALIAS1: the
    // per-buffer kind. buffer.c:4898 default 70, predicate Qintegerp.
    CVariable { name: "major-mode", gnu: "buffer.c:5242", kind: Kind::PerBuffer { default: Init::Symbol("fundamental-mode"), predicate: Some(Predicate::Symbolp) } },
    // Automatically local in every buffer, unibyte ones included: url-http
    // sets its connection buffers' own (url-http.el:1393).
    CVariable { name: "mode-line-format", gnu: "buffer.c:5168", kind: Kind::PerBuffer { default: Init::Str("%-"), predicate: None } },
    // Its default is nil; a new buffer's is "Fundamental" (per_buffer_initial).
    CVariable { name: "mode-name", gnu: "buffer.c:5255", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "fill-column", gnu: "buffer.c:5259", kind: Kind::PerBuffer { default: Init::Fixnum(70), predicate: Some(Predicate::Integerp) } },
    // Chain: compile.el's easy-mmode docstrings fill through back-to-indentation.
    CVariable { name: "left-margin", gnu: "buffer.c:5279", kind: Kind::PerBuffer { default: Init::Fixnum(0), predicate: Some(Predicate::Integerp) } },
    // Chain: cus-start.el (preloaded) signals for a missing built-in.
    CVariable { name: "abbrev-mode", gnu: "buffer.c:5265", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    // self-insert-command (lisp/vm/prelude.el) reads both.
    CVariable { name: "auto-fill-function", gnu: "buffer.c:5433", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    // simple.el's delete-backward-char and self-insert paths read it.
    CVariable { name: "overwrite-mode", gnu: "buffer.c:5492", kind: Kind::PerBuffer { default: Init::Nil, predicate: Some(Predicate::Choice(&["nil", "overwrite-mode-textual", "overwrite-mode-binary"])) } },
    CVariable { name: "ctl-arrow", gnu: "buffer.c:5294", kind: Kind::PerBuffer { default: Init::True, predicate: None } },
    // char-width and string-width read it (indent.c buffer_display_table).
    CVariable { name: "buffer-display-table", gnu: "buffer.c:5502", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "bidi-paragraph-direction", gnu: "buffer.c:5383", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "bidi-display-reordering", gnu: "buffer.c:5332", kind: Kind::PerBuffer { default: Init::True, predicate: None } },
    CVariable { name: "bidi-paragraph-start-re", gnu: "buffer.c:5340", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "bidi-paragraph-separate-re", gnu: "buffer.c:5362", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "word-wrap", gnu: "buffer.c:5408", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "selective-display-ellipses", gnu: "buffer.c:5487", kind: Kind::PerBuffer { default: Init::True, predicate: None } },
    CVariable { name: "indicate-empty-lines", gnu: "buffer.c:5612", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "indicate-buffer-boundaries", gnu: "buffer.c:5619", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "fringe-indicator-alist", gnu: "buffer.c:5644", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "fringe-cursor-alist", gnu: "buffer.c:5663", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "scroll-up-aggressively", gnu: "buffer.c:5678", kind: Kind::PerBuffer { default: Init::Nil, predicate: Some(Predicate::Fraction) } },
    CVariable { name: "scroll-down-aggressively", gnu: "buffer.c:5691", kind: Kind::PerBuffer { default: Init::Nil, predicate: Some(Predicate::Fraction) } },
    // The rest of buffer.c's DEFVAR_PER_BUFFERs, so every one exists with
    // its default, predicate and local-if-set flag (init_buffer_once).
    CVariable { name: "tab-line-format", gnu: "buffer.c:5151", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "local-abbrev-table", gnu: "buffer.c:5262", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "cache-long-scans", gnu: "buffer.c:5798", kind: Kind::PerBuffer { default: Init::True, predicate: None } },
    CVariable { name: "left-margin-width", gnu: "buffer.c:5539", kind: Kind::PerBuffer { default: Init::Fixnum(0), predicate: Some(Predicate::Integerp) } },
    CVariable { name: "right-margin-width", gnu: "buffer.c:5547", kind: Kind::PerBuffer { default: Init::Fixnum(0), predicate: Some(Predicate::Integerp) } },
    CVariable { name: "left-fringe-width", gnu: "buffer.c:5555", kind: Kind::PerBuffer { default: Init::Nil, predicate: Some(Predicate::Integerp) } },
    CVariable { name: "right-fringe-width", gnu: "buffer.c:5564", kind: Kind::PerBuffer { default: Init::Nil, predicate: Some(Predicate::Integerp) } },
    CVariable { name: "fringes-outside-margins", gnu: "buffer.c:5573", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "scroll-bar-width", gnu: "buffer.c:5581", kind: Kind::PerBuffer { default: Init::Nil, predicate: Some(Predicate::Integerp) } },
    CVariable { name: "scroll-bar-height", gnu: "buffer.c:5586", kind: Kind::PerBuffer { default: Init::Nil, predicate: Some(Predicate::Integerp) } },
    CVariable { name: "vertical-scroll-bar", gnu: "buffer.c:5591", kind: Kind::PerBuffer { default: Init::True, predicate: Some(Predicate::Choice(&["nil", "t", "left", "right"])) } },
    CVariable { name: "horizontal-scroll-bar", gnu: "buffer.c:5601", kind: Kind::PerBuffer { default: Init::True, predicate: None } },
    CVariable { name: "text-conversion-style", gnu: "buffer.c:5951", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    // Always local (PER_BUFFER_IDX -1): files.el's backup and save, window
    // display bookkeeping (ibuffer reads the time), scroll commands.
    CVariable { name: "buffer-backed-up", gnu: "buffer.c:5461", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "point-before-scroll", gnu: "buffer.c:5834", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "buffer-auto-save-file-format", gnu: "buffer.c:5842", kind: Kind::PerBuffer { default: Init::True, predicate: None } },
    CVariable { name: "buffer-display-count", gnu: "buffer.c:5863", kind: Kind::PerBuffer { default: Init::Fixnum(0), predicate: Some(Predicate::Integerp) } },
    CVariable { name: "buffer-display-time", gnu: "buffer.c:5868", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "cursor-type", gnu: "buffer.c:5905", kind: Kind::PerBuffer { default: Init::True, predicate: None } },
    CVariable { name: "line-spacing", gnu: "buffer.c:5928", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "cursor-in-non-selected-windows", gnu: "buffer.c:5939", kind: Kind::PerBuffer { default: Init::True, predicate: None } },
    // insert-file-contents / write-region (prims/fileio.rs): the per-buffer
    // C variables those DEFUNs read or set. Their other C variables are
    // plain specials (`Vm::declare_fileio_specials`) so they stay
    // localizable, as add-hook LOCAL needs for the change hooks.
    CVariable { name: "write-region-inhibit-fsync", gnu: "fileio.c:6971", kind: Kind::Bool(true) },
    // Always local and permanent (PER_BUFFER_IDX -1); a new buffer copies
    // the current buffer's (buffer.c:1093 reset_buffer), the first one gets
    // the process directory (buffer.c:4969 init_buffer).
    CVariable { name: "default-directory", gnu: "buffer.c:5426", kind: Kind::PerBuffer { default: Init::Nil, predicate: Some(Predicate::Stringp) } },
    CVariable { name: "buffer-file-name", gnu: "buffer.c:5441", kind: Kind::PerBuffer { default: Init::Nil, predicate: Some(Predicate::Stringp) } },
    CVariable { name: "buffer-file-truename", gnu: "buffer.c:5446", kind: Kind::PerBuffer { default: Init::Nil, predicate: Some(Predicate::Stringp) } },
    CVariable { name: "buffer-read-only", gnu: "buffer.c:5458", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "buffer-file-format", gnu: "buffer.c:5837", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    // define-minor-mode records a buffer's enabled minor modes here, and
    // command-completion-default-include-p reads them; nil in a new buffer.
    CVariable { name: "local-minor-modes", gnu: "buffer.c:5249", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    // Local only when set; permanent (buffer.c:4811 buffer_permanent_local_flags).
    CVariable { name: "buffer-file-coding-system", gnu: "buffer.c:5314", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    CVariable { name: "mark-active", gnu: "buffer.c:5795", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    // Text edits record undo entries here (undo.c); t disables recording.
    CVariable { name: "buffer-undo-list", gnu: "buffer.c:5743", kind: Kind::PerBuffer { default: Init::Nil, predicate: None } },
    // rename-buffer renames a non-visiting buffer's auto-save file.
    CVariable { name: "buffer-auto-save-file-name", gnu: "buffer.c:5452", kind: Kind::PerBuffer { default: Init::Nil, predicate: Some(Predicate::Stringp) } },
    // auto-save reads and resets it; files.el and gnosis read it.
    CVariable { name: "buffer-saved-size", gnu: "buffer.c:5465", kind: Kind::PerBuffer { default: Init::Fixnum(0), predicate: Some(Predicate::Integerp) } },
    // HOST(delayed-variable): declares the variable; reads no slot
    CVariable { name: "transient-mark-mode", gnu: "buffer.c:5875", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "mark-even-if-inactive", gnu: "callint.c:898", kind: Kind::Lisp(Init::True) },
    // Heap-valued C variables materialize lazily on first read.
    // VM2-TLS1: TLS is rustls's, not a libgnutls's.
    CVariable { name: "libgnutls-version", gnu: "gnutls.c:3021", kind: Kind::Lisp(Init::Fixnum(-1)) },
    CVariable { name: "gnutls-log-level", gnu: "gnutls.c:3015", kind: Kind::Lisp(Init::Fixnum(0)) },
    CVariable { name: "latin-extra-code-table", gnu: "coding.c:12140", kind: Kind::Lisp(Init::NilVector(256)) },
    CVariable { name: "user-full-name", gnu: "editfns.c:4862", kind: Kind::Lisp(Init::UserIdentity("user-full-name")) },
    CVariable { name: "user-login-name", gnu: "editfns.c:4865", kind: Kind::Lisp(Init::UserIdentity("user-login-name")) },
    CVariable { name: "user-real-login-name", gnu: "editfns.c:4869", kind: Kind::Lisp(Init::UserIdentity("user-real-login-name")) },
    CVariable { name: "data-directory", gnu: "callproc.c:2119", kind: Kind::Lisp(Init::RuntimeFile("etc", true)) },
    // GNU's is its libexec directory (init_callproc_1); the helper programs
    // Romacs runs live beside its own executable (VM2-EXECDIR1).
    CVariable { name: "exec-directory", gnu: "callproc.c:2114", kind: Kind::Lisp(Init::Invocation(false)) },
    // GNU's build-time PATH_INFO; Romacs's is under its runtime root.
    CVariable { name: "configure-info-directory", gnu: "callproc.c:2127", kind: Kind::Lisp(Init::RuntimeFile("info", false)) },
    CVariable { name: "invocation-name", gnu: "emacs.c:3556", kind: Kind::Lisp(Init::Invocation(true)) },
    CVariable { name: "invocation-directory", gnu: "emacs.c:3560", kind: Kind::Lisp(Init::Invocation(false)) },
    CVariable { name: "doc-directory", gnu: "callproc.c:2123", kind: Kind::Lisp(Init::RuntimeFile("etc", true)) },
    CVariable { name: "internal-doc-file-name", gnu: "doc.c:691", kind: Kind::Lisp(Init::Str("DOC")) },
    // The C files the DOC file lists, by which help-fns.el's
    // `help-C-file-name' knows a DEFUN's file: Romacs builds none.
    CVariable { name: "build-files", gnu: "doc.c:695", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "eol-mnemonic-undecided", gnu: "coding.c:12106", kind: Kind::Lisp(Init::Str(":")) },
    CVariable { name: "eol-mnemonic-unix", gnu: "coding.c:12091", kind: Kind::Lisp(Init::Str(":")) },
    CVariable { name: "overlay-arrow-string", gnu: "xdisp.c:38711", kind: Kind::Lisp(Init::Str("=>")) },
    CVariable { name: "yes-or-no-prompt", gnu: "fns.c:6874", kind: Kind::Lisp(Init::Str("(yes or no) ")) },
    // Read when a profiler log is made (`profiler.rs').
    CVariable { name: "profiler-max-stack-depth", gnu: "profiler.c:708", kind: Kind::Int(16) },
    CVariable { name: "profiler-log-size", gnu: "profiler.c:711", kind: Kind::Int(10000) },
    // The chain sets this one as loadup.el does (romacs-loadup-bootstrap.el);
    // Romacs's loader does the conversion itself (VM2-DEFVAR-INERT).
    CVariable { name: "load-source-file-function", gnu: "lread.c:5706", kind: Kind::Lisp(Init::Nil) },
    // Doc strings stay in the forms Romacs reads: nothing to force.
    CVariable { name: "load-force-doc-strings", gnu: "lread.c:5719", kind: Kind::Bool(false) },
    // Filled as the chain ends (romacs-loadup-bootstrap.el); apropos.el reads it.
    CVariable { name: "preloaded-file-list", gnu: "lread.c:5731", kind: Kind::Lisp(Init::Nil) },
    // byte-opt.el: variables only nil or t, every DEFVAR_BOOL Romacs has.
    CVariable { name: "byte-boolean-vars", gnu: "lread.c:5735", kind: Kind::Lisp(Init::BooleanVars) },
    CVariable { name: "inhibit-load-charset-map", gnu: "charset.c:2422", kind: Kind::Bool(false) },
    // The chain sets it as loadup.el does; Romacs's `eval' prunes a closure's
    // captures as it compiles, so nothing calls it (VM2-DEFVAR-INERT).
    CVariable { name: "internal-make-interpreted-closure-function", gnu: "eval.c:4599", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "emacs-copyright", gnu: "emacs.c:3600", kind: Kind::Lisp(Init::Str("Copyright (C) 2026 Free Software Foundation, Inc.")) },
    // GNU's configure writes this; Romacs has no such build, as
    // `system-configuration-options'.
    CVariable { name: "system-configuration-features", gnu: "emacs.c:3525", kind: Kind::Lisp(Init::Str("")) },
    CVariable { name: "operating-system-release", gnu: "editfns.c:4872", kind: Kind::Lisp(Init::OsRelease) },
    CVariable { name: "command-line-max-length", gnu: "callproc.c:2240", kind: Kind::Lisp(Init::CommandLineMax) },
    CVariable { name: "dynamic-library-alist", gnu: "emacs.c:3620", kind: Kind::Lisp(Init::Nil) },
    // startup.el spells the key out; Romacs never signals it (VM2-DEFVAR-INERT).
    CVariable { name: "memory-signal-data", gnu: "alloc.c:7504", kind: Kind::Lisp(Init::List(&[Init::Symbol("error"), Init::Str("Memory exhausted--use M-x save-some-buffers then exit and restart Emacs")])) },
    // No toolkit: scroll-bar.el and version.el take nil as GNU's no-toolkit build.
    CVariable { name: "x-toolkit-scroll-bars", gnu: "pgtkterm.c:7527", kind: Kind::Lisp(Init::Nil) },
    // Declared for the Lisp that reads them; Romacs's font stack keeps its own
    // tables and logs nothing (VM2-DEFVAR-INERT).  faces.el reads the three
    // tables; each entry is GNU's [NUMERIC NAME ALIAS...].
    CVariable { name: "font-weight-table", gnu: "font.c:5982", kind: Kind::Lisp(Init::Vector(FONT_WEIGHT_TABLE)) },
    CVariable { name: "font-slant-table", gnu: "font.c:5991", kind: Kind::Lisp(Init::Vector(FONT_SLANT_TABLE)) },
    CVariable { name: "font-width-table", gnu: "font.c:5998", kind: Kind::Lisp(Init::Vector(FONT_WIDTH_TABLE)) },
    // t suppresses logging (font.c:6090); EMACS_FONT_LOG asks for a log
    // Romacs does not keep.
    CVariable { name: "font-log", gnu: "font.c:6012", kind: Kind::Lisp(Init::True) },
    CVariable { name: "inhibit-compacting-font-caches", gnu: "font.c:6019", kind: Kind::Bool(false) },
    CVariable { name: "face-ignored-fonts", gnu: "xfaces.c:7702", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "fontset-alias-alist", gnu: "fontset.c:2231", kind: Kind::Lisp(Init::List(&[Init::Cons(&Init::Str("-*-*-*-*-*-*-*-*-*-*-*-*-fontset-default"), &Init::Str("fontset-default"))])) },
    // Set per process by the batch startup, nil in a window session, as
    // frame.el leaves it (romacs-loadup-bootstrap.el, romacs-gui-loadup.el).
    CVariable { name: "terminal-frame", gnu: "frame.c:7477", kind: Kind::Lisp(Init::Nil) },
    // `mouse-position' and `mouse-pixel-position' call it (prelude.el).
    CVariable { name: "mouse-position-function", gnu: "frame.c:7480", kind: Kind::Lisp(Init::Nil) },
    // The window host sends every wheel event (VM2-DEFVAR-INERT).
    CVariable { name: "mwheel-coalesce-scroll-events", gnu: "keyboard.c:14439", kind: Kind::Bool(true) },
    // After the chain: loadup.el sets GNU's C `true' to nil as it ends.
    CVariable { name: "redisplay--inhibit-bidi", gnu: "xdisp.c:39445", kind: Kind::Bool(false) },
    // Romacs has no tool bar (VM2-DEFVAR-INERT).
    CVariable { name: "tool-bar-button-margin", gnu: "xdisp.c:38980", kind: Kind::Lisp(Init::Fixnum(4)) },
    CVariable { name: "tool-bar-max-label-size", gnu: "xdisp.c:39005", kind: Kind::Int(14) },
    // tty-colors.el fills it.
    CVariable { name: "tty-defined-color-alist", gnu: "xfaces.c:7687", kind: Kind::Lisp(Init::Nil) },
    // Wayland does not say when a window is minimised, so only the
    // window title is used, never the icon format.
    CVariable { name: "multiple-frames", gnu: "xdisp.c:38825", kind: Kind::Bool(false) },
    CVariable { name: "frame-title-format", gnu: "xdisp.c:38831", kind: Kind::Lisp(Init::List(TITLE_FORMAT)) },
    CVariable { name: "icon-title-format", gnu: "xdisp.c:38839", kind: Kind::Lisp(Init::List(TITLE_FORMAT)) },
    // `forward-word' reads it (prims/word_motion.rs); subword-mode sets it.
    CVariable { name: "find-word-boundary-function-table", gnu: "syntax.c:3798", kind: Kind::Lisp(Init::CharTable(&CharTableInit { purpose: None, extras: &[], init: Init::Nil, ranges: &[] })) },
    // No shipped Lisp sets it (VM2-DEFVAR-INERT).
    CVariable { name: "buffer-access-fontify-functions", gnu: "editfns.c:4834", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "symbols-with-pos-enabled", gnu: "data.c:4386", kind: Kind::Bool(false) }, // read on `eq''s miss (symbols/with_pos.rs)
    CVariable { name: "disable-point-adjustment", gnu: "keyboard.c:14289", kind: Kind::Lisp(Init::Nil) },
    CVariable { name: "global-disable-point-adjustment", gnu: "keyboard.c:14301", kind: Kind::Lisp(Init::Nil) },
    // Set A (command-loop DESIGN §2.1): keep the input stream's context
    // cells last so no other variable's place moves.
    CVariable { name: "this-command", gnu: "keyboard.c:13832", kind: Kind::Stream(StreamClass::Global) },
    CVariable { name: "real-this-command", gnu: "keyboard.c:13838", kind: Kind::Stream(StreamClass::Global) },
    CVariable { name: "this-original-command", gnu: "keyboard.c:13857", kind: Kind::Stream(StreamClass::Global) },
    CVariable { name: "last-command", gnu: "keyboard.c:13805", kind: Kind::Stream(StreamClass::Kboard) },
    CVariable { name: "real-last-command", gnu: "keyboard.c:13822", kind: Kind::Stream(StreamClass::Kboard) },
    CVariable { name: "last-repeatable-command", gnu: "keyboard.c:13826", kind: Kind::Stream(StreamClass::Kboard) },
    CVariable { name: "prefix-arg", gnu: "callint.c:861", kind: Kind::Stream(StreamClass::Kboard) },
    CVariable { name: "current-prefix-arg", gnu: "callint.c:876", kind: Kind::Stream(StreamClass::Global) },
    CVariable { name: "last-prefix-arg", gnu: "callint.c:872", kind: Kind::Stream(StreamClass::Kboard) },
    CVariable { name: "last-command-event", gnu: "keyboard.c:13763", kind: Kind::Stream(StreamClass::Global) },
    // GNU's is a Lisp defvar (simple.el:4116): divergence D008.
    CVariable { name: "undo-auto--this-command-amalgamating", gnu: "simple.el:4116", kind: Kind::Stream(StreamClass::Lisp) },
];

/// xdisp.c:38853's shape, in Romacs's name (VM2-TITLE):
/// (multiple-frames "%b" ("" "%b - Romacs at " system-name)).
static TITLE_FORMAT: &[Init] = &[
    Init::Symbol("multiple-frames"), Init::Str("%b"),
    Init::List(&[Init::Str(""), Init::Str("%b - Romacs at "), Init::Symbol("system-name")]),
];

const fn font_entry(entry: &'static [Init]) -> Init { Init::Vector(entry) }
static FONT_WEIGHT_TABLE: &[Init] = &[
    font_entry(&[Init::Fixnum(0), Init::Symbol("thin")]),
    font_entry(&[Init::Fixnum(40), Init::Symbol("ultra-light"), Init::Symbol("ultralight"), Init::Symbol("extra-light"), Init::Symbol("extralight")]),
    font_entry(&[Init::Fixnum(50), Init::Symbol("light")]),
    font_entry(&[Init::Fixnum(55), Init::Symbol("semi-light"), Init::Symbol("semilight"), Init::Symbol("demilight")]),
    font_entry(&[Init::Fixnum(80), Init::Symbol("regular"), Init::Symbol("normal"), Init::Symbol("unspecified"), Init::Symbol("book")]),
    font_entry(&[Init::Fixnum(100), Init::Symbol("medium")]),
    font_entry(&[Init::Fixnum(180), Init::Symbol("semi-bold"), Init::Symbol("semibold"), Init::Symbol("demibold"), Init::Symbol("demi-bold"), Init::Symbol("demi")]),
    font_entry(&[Init::Fixnum(200), Init::Symbol("bold")]),
    font_entry(&[Init::Fixnum(205), Init::Symbol("extra-bold"), Init::Symbol("extrabold"), Init::Symbol("ultra-bold"), Init::Symbol("ultrabold")]),
    font_entry(&[Init::Fixnum(210), Init::Symbol("black"), Init::Symbol("heavy")]),
    font_entry(&[Init::Fixnum(250), Init::Symbol("ultra-heavy"), Init::Symbol("ultraheavy")]),
];
static FONT_SLANT_TABLE: &[Init] = &[
    font_entry(&[Init::Fixnum(0), Init::Symbol("reverse-oblique"), Init::Symbol("ro")]),
    font_entry(&[Init::Fixnum(10), Init::Symbol("reverse-italic"), Init::Symbol("ri")]),
    font_entry(&[Init::Fixnum(100), Init::Symbol("normal"), Init::Symbol("r"), Init::Symbol("unspecified")]),
    font_entry(&[Init::Fixnum(200), Init::Symbol("italic"), Init::Symbol("i"), Init::Symbol("ot")]),
    font_entry(&[Init::Fixnum(210), Init::Symbol("oblique"), Init::Symbol("o")]),
];
static FONT_WIDTH_TABLE: &[Init] = &[
    font_entry(&[Init::Fixnum(50), Init::Symbol("ultra-condensed"), Init::Symbol("ultracondensed")]),
    font_entry(&[Init::Fixnum(63), Init::Symbol("extra-condensed"), Init::Symbol("extracondensed")]),
    font_entry(&[Init::Fixnum(75), Init::Symbol("condensed"), Init::Symbol("compressed"), Init::Symbol("narrow")]),
    font_entry(&[Init::Fixnum(87), Init::Symbol("semi-condensed"), Init::Symbol("semicondensed"), Init::Symbol("demicondensed")]),
    font_entry(&[Init::Fixnum(100), Init::Symbol("normal"), Init::Symbol("medium"), Init::Symbol("regular"), Init::Symbol("unspecified")]),
    font_entry(&[Init::Fixnum(113), Init::Symbol("semi-expanded"), Init::Symbol("semiexpanded"), Init::Symbol("demiexpanded")]),
    font_entry(&[Init::Fixnum(125), Init::Symbol("expanded")]),
    font_entry(&[Init::Fixnum(150), Init::Symbol("extra-expanded"), Init::Symbol("extraexpanded")]),
    font_entry(&[Init::Fixnum(200), Init::Symbol("ultra-expanded"), Init::Symbol("ultraexpanded"), Init::Symbol("wide")]),
];

//! File-name handlers have finished. One listing loop, in GNU's order:
//! open, then each name read and matched, up to the first match past COUNT;
//! then sort and stat the hits. With no pattern, or one that reads no
//! syntax or category table, the whole loop is one worker job while the
//! turn parks. Other patterns match in the VM, handing named attributes
//! to the worker after matching. Where the turn cannot park, all runs in place.
use super::{Fault, Leaf, Next, Step, Value};
use super::file_error::io_fault;
use super::savejourney::{Attributes, attribute_list, attributes_read, read_attributes};
use romacs_regex as regex;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use crate::worker_jobs::Stop;

/// Names between quit polls in place, and values between polls on return.
pub(super) const POLL: usize = 512;

struct Entry {
    name: Vec<u8>,
    raw: OsString,
    attributes: Option<Box<Attributes>>,
}

struct Listing {
    path: PathBuf,
    prefix: Vec<u8>,
    limit: usize,
    sort: bool,
    named: Option<bool>,
    hits: Vec<Entry>,
}

/// Where a listing ended early, in enumeration order. OWN is the matcher's
/// failure (or a quit in place).
enum Failed<E> {
    Open(io::Error),
    Read(io::Error),
    Own(E),
    Stopped,
}

/// How a listing tests and interrupts: on a worker or in place.
trait Scan {
    type Error;
    fn stopped(&self) -> bool;
    fn poll(&mut self, seen: usize) -> Result<(), Failed<Self::Error>>;
    fn matches(&mut self, name: &[u8]) -> Result<bool, Self::Error>;
}

/// A worker's test: every name, or a pattern that reads no table, matched
/// as `file_name_match` does. A matcher overflow fails the listing.
struct Worker<'a> {
    pattern: Option<Box<regex::CompiledPattern>>,
    stop: Stop<'a>,
}

struct Overflow;

impl Scan for Worker<'_> {
    type Error = Overflow;
    fn stopped(&self) -> bool { (self.stop)() }
    fn poll(&mut self, _: usize) -> Result<(), Failed<Overflow>> {
        if self.stopped() { Err(Failed::Stopped) } else { Ok(()) }
    }
    fn matches(&mut self, name: &[u8]) -> Result<bool, Overflow> {
        let Some(compiled) = &mut self.pattern else { return Ok(true) };
        compiled.set_target_multibyte(!name.is_ascii());
        let found = regex::re_search(compiled, name, 0, name.len().cast_signed(), &regex::DefaultSyntaxLookup, usize::MAX).is_some();
        if regex::take_matcher_overflow() { return Err(Overflow); }
        Ok(found)
    }
}

/// The turn's own test: PATTERN through the VM on a fresh string, as GNU's
/// `fast_string_match`, with a quit poll every POLL names.
struct InPlace<'a, 'b> {
    cx: &'a mut Leaf<'b>,
    pattern: Value,
}

impl Scan for InPlace<'_, '_> {
    type Error = Fault;
    fn stopped(&self) -> bool { false }
    fn poll(&mut self, seen: usize) -> Result<(), Failed<Fault>> {
        if seen.is_multiple_of(POLL) { self.cx.native_poll().map_err(Failed::Own) } else { Ok(()) }
    }
    fn matches(&mut self, name: &[u8]) -> Result<bool, Fault> {
        if self.pattern == Value::NIL { return Ok(true); }
        let value = self.cx.make_string(name.to_vec(), !name.is_ascii());
        Ok(self.cx.string_match_case_sensitive_no_data(self.pattern, value)?.is_some())
    }
}

impl Listing {
    /// The matching names, read no further than the first match past
    /// COUNT, sorted (or in reverse enumeration) and statted. The dot
    /// entries are synthetic, so even a zero COUNT opens the directory.
    fn scan<S: Scan>(self, scan: &mut S) -> Result<Listing, Failed<S::Error>> {
        self.matching(scan)?.order(scan)
    }

    fn matching<S: Scan>(mut self, scan: &mut S) -> Result<Listing, Failed<S::Error>> {
        #[cfg(test)]
        wait_tests::hold(&self.path, &|| scan.stopped());
        let entries = crate::host::read_dir(&self.path).map_err(Failed::Open)?;
        let dots = [OsString::from("."), OsString::from("..")].into_iter().map(Ok);
        for (seen, raw) in dots.chain(entries.map(|entry| entry.map(|e| e.file_name()))).enumerate() {
            scan.poll(seen)?;
            let raw = raw.map_err(Failed::Read)?;
            // DECODE_FILE: a name that is not UTF-8 keeps its bytes as
            // raw-byte characters.
            let name = crate::text::octets_as_multibyte(raw.as_bytes()).0;
            if !scan.matches(&name).map_err(Failed::Own)? { continue; }
            if self.hits.len() == self.limit { break; }
            self.hits.push(Entry { name, raw, attributes: None });
        }
        Ok(self)
    }

    /// Hits sorted descending, as the result is consed from the end:
    /// string-lessp's character codes, raw bytes last. NOSORT keeps
    /// enumeration order, so the result is its reverse. Then each stat.
    fn order<S: Scan>(mut self, scan: &mut S) -> Result<Listing, Failed<S::Error>> {
        if self.sort {
            self.hits.sort_by_cached_key(|entry| std::cmp::Reverse(crate::lstring::chars_of(&entry.name, true).collect::<Vec<_>>()));
        }
        let Some(named) = self.named else { return Ok(self) };
        for (seen, entry) in self.hits.iter_mut().enumerate() {
            scan.poll(seen)?;
            entry.attributes = read_attributes(&self.path.join(&entry.raw), named, &|| scan.stopped()).map(Box::new);
        }
        Ok(self)
    }

    fn result(self, cx: &mut Leaf<'_>) -> Next {
        let mut result = Value::NIL;
        for (i, entry) in self.hits.into_iter().enumerate() {
            if i.is_multiple_of(POLL) { cx.native_poll()?; }
            let shown = if self.prefix.is_empty() { entry.name } else {
                let mut full = self.prefix.clone();
                full.extend_from_slice(&entry.name);
                full
            };
            let multibyte = !shown.is_ascii();
            let mut value = cx.make_string(shown, multibyte);
            if self.named.is_some() {
                let attrs = attribute_list(cx, entry.attributes.map(|attrs| *attrs), None)?;
                value = cx.cons(value, attrs);
            }
            result = cx.cons(value, result);
        }
        Ok(Step::Done(result))
    }
}

/// FAILED as its condition. ARGS: FILE, DIRECTORY.
fn fault<E>(cx: &mut Leaf<'_>, failed: Failed<E>, args: &[Value], own: impl FnOnce(&mut Leaf<'_>, E) -> Fault) -> Fault {
    match failed {
        Failed::Open(e) => io_fault(cx, "Opening directory", args[0], &e),
        Failed::Read(e) => io_fault(cx, "Reading directory", args[1], &e),
        Failed::Own(e) => own(cx, e),
        Failed::Stopped => Fault::Error("Directory worker stopped".into()),
    }
}

/// The matcher's stack overflow, as the VM's own search signals it.
fn overflow(cx: &mut Leaf<'_>, _: Overflow) -> Fault {
    let text = regex::MATCHER_OVERFLOW_MESSAGE;
    let data = cx.make_string(text.as_bytes().to_vec(), !text.is_ascii());
    let condition = cx.intern("error");
    Fault::Signal(condition, cx.cons(data, Value::NIL))
}

/// A directory job returns only owned host data to the waiting turn.
enum Contents {
    Listing(Listing),
    Attributes(Option<Attributes>),
    Names(Attributes),
    Completions(PathBuf, Vec<io::Result<Completion>>),
}

pub(crate) struct Answer(Result<Contents, Failed<Overflow>>);

impl Answer {
    pub(crate) fn failed() -> Self {
        Self(Err(Failed::Stopped))
    }

    pub(crate) fn resume(self, cx: &mut Leaf<'_>, args: &[Value]) -> Next {
        match self.0 {
            Ok(Contents::Listing(listing)) => cx.quittable(|cx| listing.result(cx)),
            Ok(Contents::Attributes(entry)) => {
                let tables = if let [users, groups] = *args { Some((users, groups)) } else { None };
                attributes_read(cx, entry, tables)
            }
            Ok(Contents::Names(row)) => {
                let [users, groups] = *args else { unreachable!() };
                Ok(Step::Done(attribute_list(cx, Some(row), Some((users, groups)))?))
            }
            Ok(Contents::Completions(path, entries)) => cx.quittable(|cx| {
                super::filename::complete_names(cx, args, &path, &[], entries)
            }),
            Err(failed) => Err(fault(cx, failed, args, overflow)),
        }
    }
}

/// A link or unknown type needs a probe, only after the prefix matches.
pub(super) struct Completion {
    pub(super) raw: Vec<u8>,
    directory: Option<bool>,
}

impl Completion {
    pub(super) fn is_directory(&self, path: &Path) -> bool {
        self.directory.unwrap_or_else(|| {
            let mut probe = path.as_os_str().as_bytes().to_vec();
            probe.push(b'/');
            probe.extend_from_slice(&self.raw);
            probe.push(b'/');
            Leaf::filesave_access(OsStr::from_bytes(&probe), libc::F_OK).is_ok()
        })
    }
}

/// GNU enumerates the two dot entries first. Rust omits them.
pub(super) fn completion_entries(path: &Path) -> io::Result<impl Iterator<Item = io::Result<Completion>> + use<>> {
    let entries = crate::host::read_dir(path)?;
    let dots = [".", ".."].map(|name| Ok(Completion { raw: name.as_bytes().to_vec(), directory: Some(true) }));
    Ok(dots.into_iter().chain(entries.map(|entry| {
        let entry = entry?;
        let raw = entry.file_name().into_vec();
        // HOST(Path::is_dir, Path::is_symlink, pure): inspect this directory entry's file type
        let directory = entry.file_type().ok().filter(|kind| !kind.is_symlink()).map(|kind| kind.is_dir());
        Ok(Completion { raw, directory })
    })))
}

/// A byte prefix needs no case table. Keep a read failure after preceding
/// names so a regexp error on one of them still wins when the turn resumes.
pub(super) fn complete_directory(cx: &mut Leaf<'_>, path: PathBuf, prefix: Vec<u8>, args: &[Value]) -> Next {
    cx.directory_job(move |stop| {
        #[cfg(test)]
        wait_tests::hold(&path, stop);
        if stop() { return Answer::failed(); }
        let entries = match completion_entries(&path) {
            Ok(entries) => entries,
            Err(error) => return Answer(Err(Failed::Open(error))),
        };
        let mut hits = vec![];
        for entry in entries {
            if stop() { return Answer::failed(); }
            let mut entry = match entry {
                Ok(entry) => entry,
                Err(error) => { hits.push(Err(error)); break; }
            };
            if !entry.raw.starts_with(&prefix) { continue; }
            entry.directory = Some(entry.is_directory(&path));
            hits.push(Ok(entry));
        }
        Answer(Ok(Contents::Completions(path, hits)))
    }, args)
}

/// TABLES, a listing's account names, wait with the turn as its args.
pub(super) fn file_attributes(cx: &mut Leaf<'_>, path: PathBuf, names: bool, tables: Option<(Value, Value)>) -> Next {
    let args = tables.map_or_else(Vec::new, |(users, groups)| vec![users, groups]);
    cx.directory_job(move |stop| {
        #[cfg(test)]
        wait_tests::hold(&path, stop);
        if stop() { return Answer::failed(); }
        Answer(Ok(Contents::Attributes(read_attributes(&path, names, stop))))
    }, &args)
}

/// A name miss finishes the original row, even if NSS returns no name.
pub(super) fn lookup_names(cx: &mut Leaf<'_>, mut row: Attributes, tables: [Value; 2]) -> Next {
    cx.directory_job(move |stop| {
        row.lookup_names(stop);
        Answer(Ok(Contents::Names(row)))
    }, &tables)
}

pub(super) fn list_directory(cx: &mut Leaf<'_>, directory: Value, file: Value, saved: &[Value]) -> Next {
    let [full, pattern, nosort, count, attrs, id_format] = saved[..6] else { unreachable!() };
    let dir = cx.string_view(directory)?;
    let prefix = if full == Value::NIL { Vec::new() } else {
        let mut path = if dir.is_multibyte() { dir.bytes().to_vec() } else { crate::text::octets_as_multibyte(dir.bytes()).0 };
        if path.last() != Some(&b'/') { path.push(b'/'); }
        path
    };
    let path = cx.file_name_path(file)?;
    let limit = if count == Value::NIL { usize::MAX } else {
        let n = count.integer_value().filter(|n| *n >= 0).ok_or_else(|| Fault::Wrong("wholenump", count))?;
        usize::try_from(n).unwrap_or(usize::MAX)
    };
    if pattern != Value::NIL { cx.string_bytes(pattern)?; }
    super::filename::utf8_file_names(cx, if attrs == Value::NIL { "directory-files" } else { "directory-files-and-attributes" })?;
    let named = (attrs != Value::NIL).then(|| id_format != Value::NIL && id_format != cx.intern("integer"));
    let listing = Listing { prefix, path, limit, sort: nosort == Value::NIL, named, hits: Vec::new() };
    let args = [file, directory];
    if cx.can_park_file_io() {
        let compiled = if pattern == Value::NIL { None } else { cx.directory_pattern(pattern) };
        if pattern == Value::NIL || compiled.is_some() {
            return cx.directory_job(move |stop| {
                Answer(listing.scan(&mut Worker { pattern: compiled, stop }).map(Contents::Listing))
            }, &args);
        }
        // A table-dependent pattern needs the VM. Finish matching before
        // sending any hits for stat and NSS, in the same order as scan.
        if named == Some(true) {
            let listing = cx.quittable(|cx| {
                let matched = listing.matching(&mut InPlace { cx: &mut *cx, pattern });
                matched.map_err(|failed| fault(cx, failed, &args, |_, fault| fault))
            })?;
            if listing.hits.is_empty() { return Ok(Step::Done(Value::NIL)); }
            return cx.directory_job(move |stop| {
                Answer(listing.order(&mut Worker { pattern: None, stop }).map(Contents::Listing))
            }, &args);
        }
    }
    cx.quittable(|cx| {
        let scanned = listing.scan(&mut InPlace { cx: &mut *cx, pattern });
        match scanned {
            Ok(listing) => listing.result(cx),
            Err(failed) => Err(fault(cx, failed, &args, |_, fault| fault)),
        }
    })
}

#[cfg(test)]
pub(super) mod wait_tests {
    //! Directory listings that wait off the editor (`filename.rs`): a held
    //! listing parks its turn, peers run, and its release answers in place.
    use romacs_core::{Step, TurnId, Wait, Woke};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    const BOUND: Duration = Duration::from_secs(5);

    /// A test's slow listing: under a directory named `held*`, note
    /// `NAME.holding` beside it, then wait until its parent holds `release`,
    /// STOP holds (noting `NAME.stopped`) or BOUND passes.
    pub(crate) fn hold(directory: &Path, stop: &dyn Fn() -> bool) {
        let (Some(parent), Some(name)) = (directory.parent(), directory.file_name()) else { return };
        if !name.as_bytes().starts_with(b"held") || !parent.join("test-hold").exists() { return; }
        let marker = |tag: &str| parent.join(format!("{}.{tag}", name.to_string_lossy()));
        let _ = std::fs::write(marker("holding"), "");
        let end = Instant::now() + BOUND;
        while !parent.join("release").exists() && Instant::now() < end {
            if stop() { let _ = std::fs::write(marker("stopped"), ""); return; }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub(crate) fn vm() -> crate::Vm {
        let mut vm = crate::Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.share_quit_signal(std::sync::Arc::new(crate::QuitSignal::new()));
        vm.enter_busy();
        vm
    }

    pub(crate) fn text(vm: &mut crate::Vm, form: &str) -> String {
        vm.eval_source(form).and_then(crate::Local::display).unwrap()
    }

    /// The corpus's name that is no UTF-8, byte 0xff, and how `append`
    /// lists it after the other names: none on macOS, as APFS refuses such
    /// a name (EILSEQ).
    const RAW_NAME: Option<(&[u8], &str)> = if cfg!(target_os = "macos") { None } else { Some((&[0xff], " (4194303)")) };

    /// `RAW_NAME` as `append` lists it, or nothing without it.
    fn raw_listed() -> &'static str {
        RAW_NAME.map_or("", |(_, listed)| listed)
    }

    /// DIR with a, b, c.txt (5 bytes), the directory d.txt, é and
    /// `RAW_NAME`.
    fn corpus(dir: &Path) -> String {
        std::fs::write(dir.parent().unwrap().join("test-hold"), "").unwrap();
        std::fs::create_dir_all(dir.join("d.txt")).unwrap();
        for name in [&b"b"[..], b"a", "\u{e9}".as_bytes()].into_iter().chain(RAW_NAME.map(|(name, _)| name)) {
            std::fs::write(dir.join(std::ffi::OsStr::from_bytes(name)), "").unwrap();
        }
        std::fs::write(dir.join("c.txt"), "hello").unwrap();
        format!("{:?}", dir.to_str().unwrap())
    }

    pub(crate) fn appears(path: &Path) {
        let end = Instant::now() + 2 * BOUND;
        while !path.exists() { assert!(Instant::now() < end, "{} never appeared", path.display()); std::thread::sleep(Duration::from_millis(1)); }
    }

    /// Run FORM as ID, asserting it parked inside the held listing of DIR.
    fn parked(vm: &mut crate::Vm, id: TurnId, form: &str, dir: &Path) -> Step {
        let step = vm.run_turn(id, form).unwrap();
        assert!(matches!(step, Step::Waiting(Wait::Poll { .. })), "the listing ran in place: {step:?}");
        appears(&PathBuf::from(format!("{}.holding", dir.display())));
        step
    }

    /// Resume ID until it ends, collecting between wakes; answer its parks.
    fn resumed(vm: &mut crate::Vm, id: TurnId, mut step: Step) -> usize {
        let mut parks = 0;
        while let Step::Waiting(Wait::Poll { fds, .. }) = &step {
            parks += 1;
            let woke = crate::subprocess::poll(fds, Some(2 * BOUND)).unwrap();
            assert!(woke.iter().any(|&r| r != 0), "the listing answered");
            text(vm, "(garbage-collect)");
            step = vm.resume_turn(id, Woke::Polled(woke)).unwrap();
        }
        assert_eq!(step, Step::Done);
        assert!(vm.resume_turn(id, Woke::Quit).is_err(), "an ended turn waits no more");
        assert!(vm.owner_turns.waiting.is_empty(), "no residual wait");
        assert!(vm.directory_jobs.is_empty(), "no residual ticket");
        parks
    }

    /// LISTING held while a peer runs and the heap collects, then released.
    fn held_then_released(listing: &str, check: &str, expected: &str) {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("held");
        let form = format!("(setq r {})", listing.replace("DIR", &corpus(&dir)));
        let mut vm = vm();
        let step = parked(&mut vm, TurnId(1), &form, &dir);
        assert_eq!(vm.run_turn(TurnId(2), "(setq peer (+ 1 2))").unwrap(), Step::Done, "a peer ran");
        assert_eq!(text(&mut vm, "(progn (garbage-collect) (list peer (boundp 'r)))"), "(3 nil)");
        std::fs::write(tmp.path().join("release"), "").unwrap();
        resumed(&mut vm, TurnId(1), step);
        assert_eq!(text(&mut vm, check), expected);
    }

    #[test]
    fn directory_files_waits_and_answers_sorted_exact_bytes() {
        held_then_released(r#"(directory-files DIR nil "\\`[^.]")"#, "(mapcar (lambda (s) (append s nil)) r)",
            &format!("((97) (98) (99 46 116 120 116) (100 46 116 120 116) (233){})", raw_listed()));
    }

    #[test]
    fn directory_files_and_attributes_waits_and_answers_attributes() {
        held_then_released(r#"(directory-files-and-attributes DIR nil "\\.txt\\'" nil 'integer)"#,
            "(list (mapcar (lambda (e) (cons (car e) (nth 0 (cdr e)))) r)
                   (nth 7 (cdr (car r))) (integerp (nth 2 (cdr (car r)))))",
            "(((\"c.txt\") (\"d.txt\" . t)) 5 t)");
    }

    #[test]
    fn a_quit_stops_the_held_listing_and_another_runs_after() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (held, plain) = (tmp.path().join("held-quit"), tmp.path().join("plain"));
        let (held_name, plain_name) = (corpus(&held), corpus(&plain));
        let mut vm = vm();
        let form = format!("(setq q (condition-case nil (directory-files {held_name}) (quit 'quit)))");
        parked(&mut vm, TurnId(1), &form, &held);
        assert_eq!(vm.resume_turn(TurnId(1), Woke::Quit).unwrap(), Step::Done);
        assert_eq!(text(&mut vm, "q"), "quit");
        appears(&tmp.path().join("held-quit.stopped"));
        let step = vm.run_turn(TurnId(2), &format!("(setq n (length (directory-files {plain_name} nil \"\\\\.txt\\\\'\")))")).unwrap();
        resumed(&mut vm, TurnId(2), step);
        assert_eq!(text(&mut vm, "n"), "2");
    }

    #[test]
    fn file_attributes_waits_through_a_peer_edit_and_gc_then_reads_the_link() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("held-link");
        std::fs::write(tmp.path().join("test-hold"), "").unwrap();
        std::fs::write(&path, "original").unwrap();
        let mut vm = vm();
        let form = format!("(setq r (cons (make-string 3 ?x) (file-attributes {path:?} 'string)))");
        let step = parked(&mut vm, TurnId(1), &form, &path);
        let before = vm.heap_stats().collections;
        let edit = r#"(progn (set-buffer (get-buffer-create "peer")) (insert "edited") (setq peer (buffer-string)))"#;
        assert_eq!(vm.run_turn(TurnId(2), edit).unwrap(), Step::Done);
        assert_eq!(text(&mut vm, "(progn (garbage-collect) (list peer (boundp 'r)))"), r#"("edited" nil)"#);
        assert!(vm.heap_stats().collections > before);

        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(b"a\xffz"), &path).unwrap();
        std::fs::write(tmp.path().join("release"), "").unwrap();
        resumed(&mut vm, TurnId(1), step);
        let check = format!("(let ((a (cdr r)) (local (file-attributes {path:?} 'string)))
            (list (car r) (append (car a) nil) (nth 7 a) (length a)
                  (equal (nth 2 a) (nth 2 local)) (equal (nth 3 a) (nth 3 local))))");
        assert_eq!(text(&mut vm, &check), r#"("xxx" (97 4194303 122) 3 12 t t)"#);
    }

    #[test]
    fn file_attributes_quits_while_held_then_answers_nil_for_a_missing_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("held-stat");
        std::fs::write(tmp.path().join("test-hold"), "").unwrap();
        std::fs::write(&path, "present").unwrap();
        let mut vm = vm();
        let form = format!("(setq q (condition-case nil (file-attributes {path:?}) (quit 'quit)))");
        parked(&mut vm, TurnId(1), &form, &path);
        assert_eq!(vm.resume_turn(TurnId(1), Woke::Quit).unwrap(), Step::Done);
        assert_eq!(text(&mut vm, "q"), "quit");
        appears(&tmp.path().join("held-stat.stopped"));
        assert!(vm.directory_jobs.is_empty());
        assert!(vm.owner_turns.waiting.is_empty());

        let missing = tmp.path().join("held-missing");
        let form = format!("(setq r (file-attributes {missing:?} 'integer))");
        let step = parked(&mut vm, TurnId(2), &form, &missing);
        std::fs::write(tmp.path().join("release"), "").unwrap();
        resumed(&mut vm, TurnId(2), step);
        assert_eq!(text(&mut vm, "(list q r)"), "(quit nil)");
    }

    /// Completion scans (`filename.rs`) of a held directory: the empty
    /// prefix and a case-sensitive prefix park like a listing.
    mod completions {
        use super::{appears, corpus, held_then_released, parked, resumed, text, vm};
        use romacs_core::{Step, TurnId, Woke};

        /// Exact matching, nothing folded, filtered or ignored.
        const PLAIN: &str = "(completion-ignore-case nil) (completion-regexp-list nil) (completion-ignored-extensions nil)";

        #[test]
        fn all_completions_of_the_empty_prefix_wait_and_answer_every_entry() {
            held_then_released(&format!(r#"(let ({PLAIN}) (cons DIR (file-name-all-completions "" DIR)))"#),
                "(list (equal (mapcar #'directory-file-name (cdr r)) (directory-files (car r) nil nil t))
                       (mapcar (lambda (s) (append s nil)) (sort (copy-sequence (cdr r)) #'string-lessp)))",
                &format!("(t ((46 46 47) (46 47) (97) (98) (99 46 116 120 116) (100 46 116 120 116 47) (233){}))", super::raw_listed()));
        }

        #[test]
        fn completion_of_a_case_sensitive_prefix_waits_and_keeps_the_predicate() {
            held_then_released(&format!(r#"(let ({PLAIN} (d (file-name-as-directory DIR)))
                    (list (file-name-completion (copy-sequence "c") d) (file-name-completion "C" d)
                          (file-name-completion (copy-sequence "a") d)
                          (file-name-completion "" d (lambda (n) (file-directory-p n)))))"#),
                "r", r#"("c.txt" nil t "d.txt/")"#);
        }

        #[test]
        fn a_held_missing_directory_signals_opening_after_release() {
            let tmp = tempfile::TempDir::new().unwrap();
            std::fs::write(tmp.path().join("test-hold"), "").unwrap();
            let missing = tmp.path().join("held-missing");
            let slashed = format!("{:?}", format!("{}/", missing.display()));
            let form = format!(r#"(setq r (let ({PLAIN}) (condition-case e (file-name-all-completions "" {slashed})
                (file-missing (list (car e) (nth 1 e) (equal (nth 3 e) {slashed}))))))"#);
            let mut vm = vm();
            let step = parked(&mut vm, TurnId(1), &form, &missing);
            std::fs::write(tmp.path().join("release"), "").unwrap();
            resumed(&mut vm, TurnId(1), step);
            assert_eq!(text(&mut vm, "r"), r#"(file-missing "Opening directory" t)"#);
        }

        #[test]
        fn a_handler_answers_without_a_listing() {
            let tmp = tempfile::TempDir::new().unwrap();
            let name = corpus(&tmp.path().join("held"));
            let mut vm = vm();
            text(&mut vm, "(defun held-handler (op &rest args)
                (if (memq op '(file-name-all-completions file-name-completion)) (cons op args)
                  (let ((inhibit-file-name-handlers '(held-handler)) (inhibit-file-name-operation op)) (apply op args))))");
            let form = format!(r#"(setq r (let ((file-name-handler-alist '(("/held\\'" . held-handler))))
                (list (file-name-all-completions "" {name}) (file-name-completion "c" {name} 'ignore))))"#);
            assert_eq!(vm.run_turn(TurnId(1), &form).unwrap(), Step::Done, "the handler answered in place");
            assert!(!tmp.path().join("held.holding").exists(), "no listing ran");
            let check = format!(r#"(equal r '((file-name-all-completions "" {name}) (file-name-completion "c" {name} ignore)))"#);
            assert_eq!(text(&mut vm, &check), "t");
        }

        #[test]
        fn a_quit_stops_each_held_completion_and_a_plain_one_answers_after() {
            let tmp = tempfile::TempDir::new().unwrap();
            let mut vm = vm();
            let calls = [(TurnId(1), "held-all", r#"(file-name-all-completions "" DIR)"#), (TurnId(2), "held-one", r#"(file-name-completion "c" DIR)"#)];
            for (id, name, call) in calls {
                let dir = tmp.path().join(name);
                let form = format!("(setq q (let ({PLAIN}) (condition-case nil {} (quit 'quit))))", call.replace("DIR", &corpus(&dir)));
                text(&mut vm, "(setq q nil)");
                parked(&mut vm, id, &form, &dir);
                assert_eq!(vm.resume_turn(id, Woke::Quit).unwrap(), Step::Done);
                assert_eq!(text(&mut vm, "q"), "quit");
                appears(&tmp.path().join(format!("{name}.stopped")));
                assert!(vm.directory_jobs.is_empty(), "no residual ticket");
                assert!(vm.owner_turns.waiting.is_empty(), "no residual wait");
            }
            let form = format!(r#"(setq n (let ({PLAIN}) (file-name-all-completions "c" {})))"#, corpus(&tmp.path().join("plain")));
            let step = vm.run_turn(TurnId(3), &form).unwrap();
            resumed(&mut vm, TurnId(3), step);
            assert_eq!(text(&mut vm, "n"), r#"("c.txt")"#);
        }
    }

    /// Dired's account-name tables (`romacs-dired.el`) under a parked
    /// `file-attributes`: built in the turn, they outlive collection and
    /// answer fresh strings, each table only for its own ID.
    mod name_tables {
        use super::{parked, resumed, text, vm};
        use romacs_core::{Step, TurnId};

        /// One held `(file-attributes f 'string)` under Dired's fresh tables
        /// after PRIME fills them, collecting while a peer runs. Leaves
        /// (ATTRIBUTES USERS . GROUPS) in `r` beside `ids` and the tableless
        /// `original`, and answers the turn's parks.
        fn named(prime: &str) -> (crate::Vm, usize) {
            let tmp = tempfile::TempDir::new().unwrap();
            let path = tmp.path().join("held-names");
            std::fs::write(&path, "").unwrap();
            let mut vm = vm();
            text(&mut vm, &format!("(progn (defvar romacs--file-attribute-names nil)
                (setq f {path:?} ids (file-attributes f 'integer) original (file-attributes f 'string)))"));
            std::fs::write(tmp.path().join("test-hold"), "").unwrap();
            let form = format!("(setq r (let* ((names (cons (make-hash-table :test 'eq) (make-hash-table :test 'eq)))
                                               (romacs--file-attribute-names (cons f names)))
                                          {prime} (cons (file-attributes f 'string) names)))");
            let step = parked(&mut vm, TurnId(1), &form, &path);
            assert_eq!(vm.run_turn(TurnId(2), "(setq peer (length (make-list 4096 (make-string 8 ?p))))").unwrap(), Step::Done);
            assert_eq!(text(&mut vm, "(progn (garbage-collect) (list peer (boundp 'r)))"), "(4096 nil)");
            std::fs::write(tmp.path().join("release"), "").unwrap();
            let parks = resumed(&mut vm, TurnId(1), step);
            (vm, parks)
        }

        #[test]
        fn a_parked_first_use_interns_no_table_variable() {
            let tmp = tempfile::TempDir::new().unwrap();
            let path = tmp.path().join("held-plain");
            std::fs::write(&path, "").unwrap();
            std::fs::write(tmp.path().join("test-hold"), "").unwrap();
            std::fs::write(tmp.path().join("release"), "").unwrap();
            let mut vm = vm();
            let step = parked(&mut vm, TurnId(1), &format!("(setq r (file-attributes {path:?} 'string))"), &path);
            resumed(&mut vm, TurnId(1), step);
            assert_eq!(text(&mut vm, r#"(list (stringp (nth 2 r)) (intern-soft "romacs--file-attribute-names"))"#), "(t nil)");
        }

        #[test]
        fn primed_names_answer_only_their_own_ids_as_fresh_strings_in_one_park() {
            let (mut vm, parks) = named(r#"(puthash (nth 2 ids) (copy-sequence "uλ") (car names))
                (puthash (nth 3 ids) (copy-sequence "gλ") (cdr names))
                (puthash (1+ (nth 2 ids)) (copy-sequence "decoy") (car names))
                (puthash (1+ (nth 3 ids)) (copy-sequence "decoy") (cdr names))"#);
            let check = r#"(let ((a (car r)) (users (car (cdr r))) (groups (cdr (cdr r))))
                (list (equal (nth 2 a) "uλ") (equal (nth 3 a) "gλ")
                      (equal (gethash (nth 2 ids) users) "uλ") (equal (gethash (nth 3 ids) groups) "gλ")
                      (eq (nth 2 a) (gethash (nth 2 ids) users)) (eq (nth 3 a) (gethash (nth 3 ids) groups))
                      (hash-table-count users) (hash-table-count groups)))"#;
            assert_eq!(text(&mut vm, check), "(t t t t nil nil 2 2)");
            assert_eq!(parks, 1, "a primed name needs no second job");
        }

        #[test]
        fn a_group_lookup_keeps_the_cached_user_and_the_original_row() {
            let (mut vm, _) = named(r#"(puthash (nth 2 ids) (copy-sequence "userλ") (car names))"#);
            let check = r#"(let ((a (car r)) (users (car (cdr r))) (groups (cdr (cdr r))))
                (list (equal (nth 2 a) "userλ") (equal (nth 3 a) (nth 3 original))
                      (equal (gethash (nth 3 ids) groups) (nth 3 a))
                      (eq (nth 2 a) (gethash (nth 2 ids) users)) (eq (nth 3 a) (gethash (nth 3 ids) groups))
                      (equal (nthcdr 4 a) (nthcdr 4 original))))"#;
            assert_eq!(text(&mut vm, check), "(t t t nil nil t)");
        }

        #[test]
        fn fresh_tables_keep_host_names_and_answer_fresh_copies() {
            let (mut vm, parks) = named("");
            let check = "(let ((a (car r)) (users (car (cdr r))) (groups (cdr (cdr r))))
                (list (stringp (nth 2 a)) (equal (nth 2 a) (nth 2 original)) (equal (nth 3 a) (nth 3 original))
                      (equal (gethash (nth 2 ids) users) (nth 2 a)) (equal (gethash (nth 3 ids) groups) (nth 3 a))
                      (eq (nth 2 a) (gethash (nth 2 ids) users)) (eq (nth 3 a) (gethash (nth 3 ids) groups))))";
            assert_eq!(text(&mut vm, check), "(t t t t t nil nil)");
            assert!((1..=2).contains(&parks), "a miss may look its names up in a second job: {parks}");
        }

        /// A pattern reading the syntax table lists in place, unheld.
        #[test]
        fn a_table_pattern_listing_answers_names_as_inline() {
            let tmp = tempfile::TempDir::new().unwrap();
            let call = format!(r#"(directory-files-and-attributes {} nil "\\sw" nil 'string 3)"#, super::corpus(&tmp.path().join("plain")));
            let mut vm = vm();
            let step = vm.run_turn(TurnId(1), &format!("(setq r {call})")).unwrap();
            resumed(&mut vm, TurnId(1), step);
            assert_eq!(text(&mut vm, &format!("(list (length r) (stringp (nth 3 (car r))) (equal r {call}))")), "(3 t t)");
        }
    }
}

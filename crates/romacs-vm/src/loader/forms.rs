//! One file's read-eval loop. Both source and compiled files advance
//! one top-level form at a time and finish the same load report entry.
use super::{Primitive, OpenFile, toplevel::Cursor, Value, Gc, Mx, Out, Path, Result, RootFrame, Vm, decode_source, eval_toplevel, finished_form};
use crate::compiled_lisp::Compiled;
use std::sync::Arc;

/// A peer can own the resolved path even if it used another name.
pub(crate) enum Admission<T> {
    Ready(T),
    Busy(usize),
}

pub(super) enum Input {
    Source(Vec<u8>),
    Compiled(Box<Compiled>, Arc<Vec<usize>>),
}

struct File {
    input: Input,
    report: usize,
    index: usize,
    // Source line at the last form's start. Count each newline only once.
    line: usize,
    byte: usize,
    end: usize,
}

struct Position {
    ordinal: usize,
    byte: usize,
    end: usize,
    line: usize,
}

enum Form<'a> {
    Source(RootFrame),
    Unit(&'a Compiled, &'a Arc<Vec<usize>>, usize),
}

pub(super) fn run<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, path: &Path, input: Input, history_slot: usize, out: Out<'_>) -> Result<()> {
    let mut file = File::new(m, path, input);
    let report = file.report;
    while let Some((form, position)) = file.read(m, gc.by_ref(), path)? {
        let step = position.enter(m, report);
        let evaluated = match form {
            Form::Source(form) => {
                let site = crate::host::enter_site(|| crate::host::Site {
                    file: path.to_string_lossy().into_owned(), line: position.line,
                    head: file.text(path, &position).trim_start().lines().next().unwrap_or("").chars().take(80).collect(),
                });
                let evaluated = eval_toplevel(m, gc.by_ref(), (&form, 0), true, out);
                m.leaf(form, Vm::drop_frame);
                let evaluated = m.leaf(evaluated, Vm::world_form_finished);
                drop(site);
                evaluated
            }
            Form::Unit(compiled, slots, index) => {
                let entry = m.leaf((compiled, slots, index), |vm, (compiled, slots, index)| vm.install_compiled_unit(compiled, slots, index));
                entry.and_then(|entry| {
                    m.leaf((), |vm, ()| vm.mutator.propagate_next |= vm.loader.propagate != 0);
                    crate::threaded::run_function(m, gc.by_ref(), entry, (entry, out), finished_form)
                })
            }
        };
        match evaluated {
            Ok(()) => m.leaf(step, |vm, step| vm.loader.step_ok(step)),
            Err(e) => return Err(file.failed(m, path, &position, step, e)),
        }
    }
    complete(m, history_slot)
}

fn complete(m: &mut Mx<'_, '_, Vm>, history_slot: usize) -> Result<()> {
    m.leaf(history_slot, |vm, history_slot| {
        vm.loader.completed_files += 1;
        vm.build_load_history(history_slot)
    })
}

impl Position {
    fn enter(&self, m: &mut Mx<'_, '_, Vm>, file: usize) -> usize {
        m.leaf((file, self.ordinal, self.byte, self.line), |vm, (file, ordinal, byte, line)| vm.loader.enter_step(file, ordinal, byte, line))
    }
}

impl File {
    fn new(m: &mut Mx<'_, '_, Vm>, path: &Path, input: Input) -> Self {
        let report = m.leaf(path, |vm, path| vm.loader.file_index(path));
        Self { input, report, index: 0, line: 1, byte: 0, end: 0 }
    }

    fn read<'b>(&mut self, m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, path: &Path) -> Result<Option<(Form<'_>, Position)>> {
        let index = self.index;
        let source = match &self.input {
            Input::Source(source) => source,
            Input::Compiled(compiled, slots) => {
                let Some((ordinal, byte, end, line)) = compiled.unit(index) else { return Ok(None) };
                m.leaf((), |vm, ()| vm.poll_quit())?;
                self.index += 1;
                return Ok(Some((Form::Unit(compiled, slots, index), Position { ordinal, byte, end, line })));
            }
        };
        // readevalloop's maybe_quit between forms, even for forms that
        // reach no safepoint of their own.
        m.leaf((), |vm, ()| vm.poll_quit())?;
        let at = self.end;
        let ordinal = index + 1;
        let read = crate::reader::read_next(m, gc, &source[at..], (), |vm, (), read| {
            read.map(|read| read.map(|(value, begin, used)| (vm.root_frame(&[value]), begin, used)))
        });
        let Some((form, begin, used)) = read.map_err(|(e, begin)| read_failed(m, self.report, path, source, at + begin, ordinal, e))?
        else { return Ok(None) };
        let byte = at + begin;
        self.line += source[self.byte..byte].iter().filter(|b| **b == b'\n').count();
        self.byte = byte;
        self.end = at + used;
        self.index += 1;
        Ok(Some((Form::Source(form), Position { ordinal, byte, end: self.end, line: self.line })))
    }

    /// The form's text is needed only for a build's site or a failure.
    fn text(&self, path: &Path, pos: &Position) -> String {
        let range = pos.byte..pos.end;
        match &self.input {
            Input::Source(bytes) => String::from_utf8_lossy(&bytes[range]).into_owned(),
            Input::Compiled(..) => crate::host::read_file(path).ok()
                .and_then(|bytes| decode_source(&bytes).ok().flatten())
                .and_then(|source| source.get(range).map(|b| String::from_utf8_lossy(b).into_owned()))
                .unwrap_or_default(),
        }
    }

    fn failed(&self, m: &mut Mx<'_, '_, Vm>, path: &Path, pos: &Position, step: usize, error: String) -> String {
        let text = self.text(path, pos);
        let message = format!("{}: line {} form {}: {}: {error}", path.display(), pos.line, pos.ordinal,
                              text.trim().chars().take(180).collect::<String>());
        m.leaf((step, error, text), |vm, (step, error, text)| vm.loader.step_failed(step, error, text));
        message
    }
}

/// The ORDINAL-th form of PATH, at byte AT of SOURCE, that the reader could
/// not read (ERROR): a step that failed, where a report finds its file,
/// line and form as it finds an evaluated form's; and the load's error.
fn read_failed(m: &mut Mx<'_, '_, Vm>, file: usize, path: &Path, source: &[u8], at: usize, ordinal: usize, error: impl std::fmt::Display) -> String {
    let line = source[..at].iter().filter(|b| **b == b'\n').count() + 1;
    m.leaf(((file, ordinal), at, line, format!("reader: {error}")), |vm, ((file, ordinal), byte, line, error)| {
        let step = vm.loader.enter_step(file, ordinal, byte, line);
        vm.loader.step_failed(step, error, String::new());
    });
    format!("{}: line {line} form {ordinal}: reader: {error}", path.display())
}

/// Only file bytes, compiled input and offsets survive a call here. The
/// binding stack carries the Lisp variables, the walk carries progn tails.
pub(crate) struct Pending {
    open: OpenFile,
    file: File,
    phase: Phase,
    pub(super) queue: Option<Queue>,
    features: Vec<usize>,
}

/// After-load runs outside the reader bindings, still inside the
/// require or autoload queue. It has no step in the file report.
enum Phase {
    Reading,
    Form(usize, Position),
    AfterLoad,
}

#[derive(Clone, Copy)]
pub(super) enum Queue {
    Require(usize),
    Autoload(usize, bool),
}

impl Queue {
    pub(super) fn mark(self) -> usize {
        match self { Self::Require(mark) | Self::Autoload(mark, _) => mark }
    }
}

fn take_form(vm: &mut Vm, (scratch, form): (&RootFrame, RootFrame)) {
    vm.set_rooted(scratch, 1, vm.rooted(&form, 0));
    vm.drop_frame(form);
}

impl Pending {
    fn close<'b>(self, m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, out: Out<'_>, result: Result<()>) -> Result<()> {
        let result = match self.phase {
            Phase::AfterLoad => result,
            _ => self.open.finish_forms(m, gc.by_ref(), result),
        };
        let left = self.open.leave(m, gc.by_ref(), result);
        let result = finish_queue(m, gc, self.queue, out, left);
        m.leaf(self.file.report, release_file);
        for slot in self.features {
            m.leaf(slot, |vm, slot| vm.feature_loading(slot, false));
        }
        result
    }

    fn save(self, m: &mut Mx<'_, '_, Vm>, cursor: Cursor, args: &RootFrame, arity: usize, entry: usize, out: Out<'_>) -> (usize, RootFrame) {
        let saved = cursor.save(m, args, arity, entry, self.queue.map(|_| (out.0, MATCH)));
        self.suspend_file(m);
        (entry, saved)
    }

    fn next<'b>(&mut self, m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, cursor: &mut Cursor, out: Out<'_>) -> Result<Option<usize>> {
        let report = self.file.report;
        let Some((form, position)) = self.file.read(m, gc.by_ref(), &self.open.path)? else {
            complete(m, self.open.history)?;
            self.phase = Phase::AfterLoad;
            self.open.finish_forms(m, gc.by_ref(), Ok(()))?;
            let Some(call) = m.leaf(self.open.named.as_str(), super::after_load_form)? else { return Ok(None) };
            m.leaf((out.0, call), take_form);
            return cursor.descend(m, gc, (out.0, 1), false, out);
        };
        self.phase = Phase::Form(position.enter(m, report), position);
        match form {
            Form::Source(form) => {
                m.leaf((out.0, form), take_form);
                cursor.descend(m, gc, (out.0, 1), true, out)
            }
            Form::Unit(compiled, slots, index) => {
                m.leaf((compiled, slots, index), |vm, (compiled, slots, index)| vm.install_compiled_unit(compiled, slots, index)).map(Some)
            }
        }
    }

    fn finish(&mut self, m: &mut Mx<'_, '_, Vm>, result: Result<()>) -> Result<()> {
        let Phase::Form(step, position) = std::mem::replace(&mut self.phase, Phase::Reading) else { return result };
        match result {
            Ok(()) => { m.leaf(step, |vm, step| vm.loader.step_ok(step)); Ok(()) }
            Err(error) => Err(self.file.failed(m, &self.open.path, &position, step, error)),
        }
    }
}

// The last scratch slot carries require's saved match data. It follows
// the progn tails in the continuation whenever a file request runs.
const MATCH: usize = 2;

/// A file may provide several features, even under a plain load or
/// autoload. Keep a peer's require behind the rest of the same file.
pub(super) fn note_provide(vm: &mut Vm, feature: Value) {
    if !vm.may_park() { return; }
    let Some(slot) = vm.feature_slot(feature) else { return };
    if vm.feature_claimed(slot) { return; }
    let Some(file) = vm.mutator_rest.walks.iter_mut().rev().find_map(|walk| walk.file.as_mut()) else { return };
    file.features.push(slot);
    vm.feature_loading(slot, true);
}

/// A recursive require in the same turn borrows its outer claim. A
/// waiter already holds its handoff, even on a cache hit or open error.
fn start<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, args: &RootFrame, out: Out<'_>, p: Primitive) -> Result<Admission<Option<Pending>>> {
    let mut result = open_file(m, gc, args, out, p);
    if p == Primitive::Require {
        let loading = matches!(result, Ok(Admission::Ready(Some(_))));
        let feature = m.leaf((args, loading), |vm, (args, loading)| {
            let slot = vm.feature_slot(*vm.rooted_values(args).first()?)?;
            if vm.mutator_rest.walks.iter().any(|walk| walk.file.as_ref().is_some_and(|f| f.features.contains(&slot))) {
                return None;
            }
            vm.feature_loading(slot, loading);
            Some(slot)
        });
        if let Ok(Admission::Ready(Some(pending))) = &mut result { pending.features.extend(feature); }
    }
    if let Ok(Admission::Ready(Some(pending))) = &result {
        m.leaf(pending.file.report, |vm, file| vm.file_loading(file, true));
    }
    result
}

fn open_file<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, args: &RootFrame, out: Out<'_>, p: Primitive) -> Result<Admission<Option<Pending>>> {
    let (queue, target) = if p == Primitive::Load {
        (None, m.leaf(args, Vm::load_target))
    } else {
        let auto = p == Primitive::AutoloadDoLoad;
        let target = m.leaf((args, out, auto), |vm, (args, out, auto)| {
            if auto { vm.autoload_target(args, out) } else { vm.require_target(args, out) }
        })?;
        let Some((file, noerror, suffix)) = target else { return Ok(Admission::Ready(None)) };
        let (mark, target) = m.leaf((file, noerror, suffix, out.0), |vm, (file, noerror, suffix, scratch)| {
            let [file] = vm.release_frame(file);
            let (mark, saved) = vm.enter_autoload_queue()?;
            let [data] = vm.release_frame(saved);
            vm.set_rooted(scratch, MATCH, data);
            Ok::<_, String>((mark, vm.queued_source(file, noerror, suffix)))
        })?;
        let queue = if auto { Queue::Autoload(mark, noerror) } else { Queue::Require(mark) };
        (Some(queue), target)
    };
    let opened = target.and_then(|found| match found {
        Some((path, suffixed)) => OpenFile::enter(m, gc.by_ref(), &path, suffixed, !suffixed).map(Some),
        None => Ok(None),
    });
    let (open, input) = match opened {
        Ok(Some(Admission::Ready(pair))) => pair,
        Ok(Some(Admission::Busy(id))) => {
            finish_queue(m, gc, queue, out, Ok(()))?;
            return Ok(Admission::Busy(id));
        }
        other => {
            finish_queue(m, gc, queue, out, other.map(drop))?;
            return Ok(Admission::Ready(None));
        }
    };
    let file = File::new(m, &open.path, input);
    Ok(Admission::Ready(Some(Pending { open, file, phase: Phase::Reading, queue, features: Vec::new() })))
}

fn finish_queue<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, queue: Option<Queue>, out: Out<'_>, result: Result<()>) -> Result<()> {
    let Some(mark) = queue.map(Queue::mark) else { return result };
    let restored = m.leaf((out.0, result.is_err()), |vm, (scratch, failed)| {
        let data = vm.root_frame(&[vm.rooted(scratch, MATCH)]);
        vm.leave_autoload_queue(data, failed)
    });
    super::leave_bindings(m, gc, mark, result)?;
    if !restored { return Err("set-match-data failed restoring an autoload's match data".into()); }
    Ok(())
}

pub(crate) fn prepare<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, args: &RootFrame, out: Out<'_>, p: Primitive, resume: Option<bool>) -> Result<Admission<Option<(usize, RootFrame)>>> {
    let (mut pending, arity, mut cursor) = if resume.is_some() {
        let pending = Pending::resume_file(m)?;
        let arity = m.leaf((args, out.0, pending.queue.is_some()), |vm, (args, scratch, queued)| {
            let n = vm.rooted_values(args).len();
            if queued { vm.set_rooted(scratch, MATCH, vm.rooted(args, n - 1)); }
            vm.mutator_rest.walks.last().map_or(n, |walk| walk.argc)
        });
        (pending, arity, Cursor::restore(m, args)?)
    } else {
        let pending = match start(m, gc.by_ref(), args, out, p)? {
            Admission::Ready(Some(pending)) => pending,
            Admission::Ready(None) => return Ok(Admission::Ready(None)),
            Admission::Busy(id) => return Ok(Admission::Busy(id)),
        };
        (pending, m.leaf(args, |vm, args| vm.rooted_values(args).len()), Cursor::default())
    };
    // A resumed form only visits the saved progn tails. Its outer
    // expression has already been compiled and cannot be re-entered.
    let mut next = match resume {
        None => pending.next(m, gc.by_ref(), &mut cursor, out),
        Some(false) => cursor.advance(m, gc.by_ref(), (out.0, 1), out),
        Some(true) => Err("nonlocal exit".into()),
    };
    let result = loop {
        if let Ok(Some(entry)) = next { return Ok(Admission::Ready(Some(pending.save(m, cursor, args, arity, entry, out)))); }
        cursor.close(m);
        if !matches!(pending.phase, Phase::Form(..)) { break next.map(drop); }
        if let Err(error) = pending.finish(m, next.map(drop)) { break Err(error); }
        cursor = Cursor::default();
        next = pending.next(m, gc.by_ref(), &mut cursor, out);
    };
    let completion = pending.queue.map(|queue| (queue, pending.open.path.clone()));
    let result = pending.close(m, gc, out, result);
    if resume != Some(true) {
        result?;
        match completion {
            Some((Queue::Require(_), path)) =>
                m.leaf((args, out, path.as_path()), |vm, (args, out, path)| vm.require_finished(args, out, path))?,
            Some((Queue::Autoload(_, ignore), path)) =>
                m.leaf((args, out, (arity, ignore), path.as_path()), |vm, (args, out, (arity, ignore), path)| {
                    let result = vm.finish_autoload(args, arity, ignore, path);
                    super::stored(vm, out, result)
                })?,
            None => m.leaf(out, |vm, out| vm.set_rooted(out.0, out.1, Value::TRUE)),
        }
    }
    Ok(Admission::Ready(None))
}

/// An inner load borrows the outer claim. A handoff that resolved to
/// another file, or needed no load at all, has no walk left to keep it.
pub(crate) fn release_file(vm: &mut Vm, id: usize) {
    if !vm.mutator_rest.walks.iter().any(|w| w.file.as_ref().is_some_and(|p| p.file.report == id)) {
        vm.file_loading(id, false);
    }
}

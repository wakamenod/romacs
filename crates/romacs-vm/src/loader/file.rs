//! The bindings and cleanup of a file load, shared across the two input formats.
use super::{Gc, Mx, Path, PathBuf, Result, RootFrame, Vm, bind_named, cookie,
    file_shorthands, forms, leave_bindings, LOAD_DYNVARS, LOAD_FILE, LOAD_HISTORY, LOAD_NIL,
    LOAD_SHORTHANDS, LOAD_T};
use crate::Value;

/// The dynamic extent of a load. Source keeps its outer bindings until
/// after-load finishes. Compiled input drops all bindings before that call.
pub(super) struct OpenFile {
    pub(super) named: String,
    pub(super) path: PathBuf,
    pub(super) scope: usize,
    pub(super) history: usize,
    pub(super) outer: usize,
    pub(super) source_inner: Option<usize>,
}

impl OpenFile {
    pub(super) fn enter<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, path: &Path, compiled: bool, explicit: bool) -> Result<forms::Admission<(Self, forms::Input)>> {
        let (named, path, busy) = m.leaf(path, Vm::admitted_load)?;
        if let Some(id) = busy { return Ok(forms::Admission::Busy(id)); }
        let (artifact, source) = m.leaf((path.as_path(), compiled), Vm::load_input)?;
        let (values, scope) = m.leaf(named.as_str(), |vm, named| Ok::<_, String>((vm.load_values(named)?, vm.open_detached_scope())))?;
        let (outer, history) = m.leaf((), |vm, ()| (vm.mutator.dynamic.len(), vm.slot("current-load-list")));
        let mut file = Self { named, path, scope, history, outer, source_inner: None };
        let compiled_file = artifact.is_some();
        let bound = match artifact {
            Some(compiled) => file.compiled(m, gc.by_ref(), &values, compiled),
            None => file.source(m, gc.by_ref(), &values, source, explicit),
        };
        m.leaf(values, Vm::drop_frame);
        match bound {
            Ok(input) => Ok(forms::Admission::Ready((file, input))),
            Err(error) => {
                crate::threaded::unwind_to(m, gc, outer);
                if compiled_file { Self::pop_path(m); }
                file.close(m);
                Err(error)
            }
        }
    }

    /// Each public variable binds as a `let` does, in pinned GNU's order: Fload's
    /// `lexical-binding` (lread.c:1323), selected by the file header; then its
    /// `lread--unescaped-character-literals`, then `load-with-code-conversion`'s
    /// `load-in-progress` (held over the after-load forms) and file names, then
    /// readevalloop's. GNU's bindings of the reading buffer (`standard-input`,
    /// `eval-buffer-list`) have no counterpart: VM2 reads the file's bytes.
    fn source<'b>(&mut self, m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, values: &RootFrame, source: Vec<u8>, explicit: bool) -> Result<forms::Input> {
        file_shorthands(m, gc.by_ref(), &source, (values, LOAD_SHORTHANDS))?;
        let lexical = cookie::lexical(&source).unwrap_or(false);
        self.source_inner = Some(bind_source_load(m, gc, values, lexical)?);
        m.leaf((self.path.as_path(), explicit, lexical), |vm, (path, explicit, lexical)| vm.enter_source_regime(path, explicit, !lexical));
        Ok(forms::Input::Source(source))
    }

    /// GNU's load of a compiled file (lread.c Fload with `compiled`), running
    /// COMPILED's units in order. NAMED is the file's name as openp found it, PATH
    /// its resolved one. Its bindings are Fload's, in its order: the loads in
    /// progress, `lexical-binding` nil (the variable; each unit keeps the dialect it
    /// was compiled in), the unescaped-literal list, the file names,
    /// `load-in-progress`, then readevalloop's `current-load-list` and
    /// `macroexp--dynvars`. All of them unwind before the file's after-load forms run
    /// (lread.c:1536), where a source load keeps them (`load-with-code-conversion`).
    fn compiled<'b>(&self, m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, values: &RootFrame, compiled: crate::compiled_lisp::Compiled) -> Result<forms::Input> {
        let path = self.path.as_path();
        m.leaf(path, |vm, path| vm.loader.active.push(path.to_owned()));
        bind_compiled_load(m, gc, values)?;
        // An `.elc' carries no `(defvar X)' for readevalloop to see.
        let slots = m.leaf((path, &compiled), |vm, (path, compiled)| {
            let step_file = vm.loader.file_index(path);
            vm.loader.compiled.push((step_file, compiled.artifact.clone()));
            vm.loader.in_artifact += 1;
            vm.enter_file_specials();
            vm.compiled_slots(compiled)
        });
        Ok(forms::Input::Compiled(Box::new(compiled), slots))
    }

    pub(super) fn finish_forms<'b>(&self, m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, result: Result<()>) -> Result<()> {
        if let Some(inner) = self.source_inner {
            m.leaf((), |vm, ()| vm.leave_regime());
            leave_bindings(m, gc, inner, result)
        } else {
            m.leaf((), |vm, ()| {
                vm.loader.in_artifact -= 1;
                vm.leave_file_specials();
            });
            let result = leave_bindings(m, gc, self.outer, result);
            Self::pop_path(m);
            result
        }
    }

    pub(super) fn leave<'b>(self, m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, result: Result<()>) -> Result<()> {
        let result = if self.source_inner.is_some() {
            let result = leave_bindings(m, gc, self.outer, result);
            Self::pop_path(m);
            result
        } else { result };
        self.close(m);
        result
    }

    fn pop_path(m: &mut Mx<'_, '_, Vm>) {
        m.leaf((), |vm, ()| { vm.loader.active.pop(); });
    }

    fn close(self, m: &mut Mx<'_, '_, Vm>) {
        m.leaf(self.scope, Vm::close_scope);
    }
}
fn bind_source_load<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, values: &RootFrame, lexical: bool) -> Result<usize> {
    // Before the first buffer, the default is already lexical. Avoid
    // materialising *scratch* solely to shadow that default with itself.
    if !lexical || m.leaf((), |vm, ()| vm.buffer_cell() != Value::NIL || vm.loader.in_artifact > 0) {
        bind_named(m, gc.by_ref(), values, &[("lexical-binding", if lexical { LOAD_T } else { LOAD_NIL })])?;
    }
    bind_named(m, gc.by_ref(), values, &[("lread--unescaped-character-literals", LOAD_NIL), ("load-in-progress", LOAD_T)])?;
    let inner = m.leaf((), |vm, ()| vm.mutator.dynamic.len());
    m.leaf(values, Vm::load_history_values)?;
    bind_named(m, gc, values, &[("inhibit-file-name-operation", LOAD_NIL), ("load-file-name", LOAD_FILE), ("load-true-file-name", LOAD_FILE),
        ("read-symbol-shorthands", LOAD_SHORTHANDS), ("macroexp--dynvars", LOAD_DYNVARS), ("current-load-list", LOAD_HISTORY)])?;
    Ok(inner)
}
fn bind_compiled_load<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, values: &RootFrame) -> Result<()> {
    bind_named(m, gc.by_ref(), values, &[("lexical-binding", LOAD_NIL), ("lread--unescaped-character-literals", LOAD_NIL),
        ("load-file-name", LOAD_FILE), ("load-true-file-name", LOAD_FILE), ("inhibit-file-name-operation", LOAD_NIL),
        ("load-in-progress", LOAD_T)])?;
    m.leaf(values, Vm::load_history_values)?;
    bind_named(m, gc, values, &[("current-load-list", LOAD_HISTORY), ("macroexp--dynvars", LOAD_DYNVARS)])
}

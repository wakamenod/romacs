//! Read, bind and restore built-in variables through their redirects.
//!
//! - `builtins` declares native variables and `specials` declares plain Lisp cells.
//! - `storage` assigns each native variable its place in `Forwarded`.
//! - `per_buffer` manages local bindings, visit state and their collector walk.
//! - `initialize` installs special variables and makes lazy initial values.
//!
//! A redirect is resolved by name for an interned symbol, including one
//! rebuilt from an image. An uninterned namesake never gets a redirect.
//! The symbol's own value cell stays UNBOUND. Stream bindings record the
//! original stream and restore its cell even after a switch.
//!
//! The collector traces `Forwarded` with the symbol slots and `PerBuffer`
//! with its buffer. Accessors copy each Value out before any allocation.
//! UNBOUND marks an initial value that has yet to be made.

mod build_system;
mod builtins;
mod initialize;
mod per_buffer;
mod specials;
mod storage;

use super::{Let, Result, Value, VariableRedirect, Vm, data};
use builtins::Predicate;
pub(crate) use builtins::{C_VARIABLES, Init, Kind, StreamClass};
use per_buffer::RESET_PLACES;
pub(crate) use per_buffer::{LIFECYCLE_PLACES, UNDO_LIST_PLACE, always_local_indices, always_local_names};
pub(crate) use specials::{C_SPECIALS, NOT_SPECIAL};
use storage::NEXT_CALL;
pub(crate) use storage::stream_class;
use crate::local_vars::LocalVars;
use crate::numbers::bignum_ops::NumRef;
use crate::prim::Fault;
use crate::table::Table;
use crate::world::Access;

pub(crate) type FileVisit = (Value, Vec<u8>, Option<(u64, u64)>, Option<Vec<u8>>);

/// GNU `Lisp_Fwd` kinds (lisp.h). The payload indexes the matching vector
/// of [`Forwarded`], or for `Stream` the input stream's cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) enum Fwd {
    Obj(u16),
    Bool(u16),
    Int(u16),
    Buffer(u16),
    /// `Lisp_Fwd_Kboard_Obj`, as Romacs keeps it: context cell I of the
    /// mutator's current input stream (`Streams::cell`).
    Stream(u16),
    /// A world build's tracking (`crate::world`) around the variable at this
    /// slot: its own redirect is kept by the tracking, and every access checks
    /// the tracking, then acts through that redirect. Only `native_forwarding`
    /// sees it; the kind queries see the redirect it keeps.
    Tracked(u32),
}

/// The runtime storage GNU keeps in C globals and `buffer_defaults`.
#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct Forwarded {
    objects: Vec<Value>,
    fundamental_mode_name: Value,
    unbound_symbol: Value,
    bools: Vec<bool>,
    ints: Vec<i64>,
    pub(super) eval_limit_index: usize,
    /// `gc-cons-threshold` and `gc-cons-percentage`, read by the collector's
    /// pacing (`Vm::collection_due`).
    gc_cons: (usize, usize),
    /// `gcs-done' and `gc-elapsed', which each collection updates.
    gc_done: (usize, usize),
    /// Per-buffer defaults (`buffer_defaults`).
    defaults: Vec<Value>,
    /// Table index behind each Obj / Buffer payload, for lazy initial values.
    object_vars: Vec<usize>,
    buffer_vars: Vec<usize>,
    /// `max-lisp-eval-depth`'s symbol slot once a buffer may bind it
    /// locally, else `usize::MAX` (`Vm::eval_limit_local`).
    pub(super) eval_limit_symbol: usize,
    /// Effective global `max-lisp-eval-depth` while it is `>= 100` and not
    /// buffer-local, else `0`, so the call fast path tests depth in one compare.
    pub(super) eval_limit_fast: u64,
    /// Advanced by every collection, which may move buffers: what a cache
    /// that names a buffer by its Value (`Places`) holds under.
    pub(super) collection_epoch: u64,
}

/// A buffer's own variables and visit state. A missing binding inherits
/// the default, whether its slot is `None` or beyond the end of the vector.
#[derive(Clone, Default, romacs_snapshot::Snapshot)]
pub(crate) struct PerBuffer {
    bindings: Vec<Option<Value>>,
    pub(crate) modtime: VisitedModtime,
    file_identity: Option<(u64, u64)>,
    truename: Option<Vec<u8>>,
    editor_mark: Option<Value>,
    labeled_restrictions: Option<Value>,
    locals: LocalVars,
    name_string: Option<Value>,
}

/// Native scalar state, not Lisp Values: safe through moving collection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) enum VisitedModtime {
    #[default]
    Unknown,
    Missing,
    Known { seconds: i64, nanos: i64, size: Option<u64> },
}

pub(crate) fn file_identity(path: impl AsRef<std::path::Path>) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = crate::host::metadata(path).ok()?;
    Some((metadata.dev(), metadata.ino()))
}

/// GNU `enum Set_Internal_Bind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetFlag {
    Set,
    Bind,
}

/// The text a forwarded store fault takes across Romacs's string-error
/// boundaries; [`Vm::forwarded_condition`] turns it back into GNU's condition.
pub(crate) fn fault_text(fault: Fault) -> String {
    match fault {
        Fault::Wrong(predicate, _) => format!("{WRONG_TYPE}{predicate}"),
        Fault::Error(message) => message,
        _ => "invalid forwarded variable fault".into(),
    }
}
const WRONG_TYPE: &str = "forwarded variable wrong-type-argument ";
/// data.c `wrong_choice` and `wrong_range`: `(error MESSAGE VALUE)`.
const WRONG_VALUE: &str = "forwarded variable error ";
const UNBINDABLE: &str = "Built-in variable may not be unbound : ";
/// `error` with the rest as its message and no datum.
const PLAIN_ERROR: &str = "forwarded variable plain error ";

impl Table<data::Object> {
    /// As `set_undo_list_of`, for the collector (`apply_undo_edits`): the
    /// buffer's card and `DIRTY` alone.
    pub(crate) fn collector_set_undo_list_of(&mut self, buffer: usize, value: Value) {
        let owner = self.per_buffer_owner(buffer, UNDO_LIST_PLACE);
        if owner < self.len() && let Some(fields) = PerBuffer::of_mut(self.collector_entry_mut(owner)) {
            fields.set(UNDO_LIST_PLACE, value);
        }
    }
}

impl Vm {
    /// GNU `garbage_collect`'s end (alloc.c:6004): one more `gcs-done`;
    /// while `gc-elapsed` holds a float (or its initial one, not yet
    /// read), `ELAPSED_NS` more in the total it reads next time.
    pub(super) fn count_collection(&mut self, elapsed_ns: u64) {
        let (done, elapsed) = self.forwarded.gc_done;
        self.forwarded.ints[done] = self.forwarded.ints[done].saturating_add(1);
        self.aftermath.post_gc_due = true;
        let value = self.forwarded.objects[elapsed];
        if value == Value::UNBOUND || matches!(self.object_if(value), Some(data::Object::Float(_))) {
            self.gc.stats.elapsed_ns += elapsed_ns;
            self.forwarded.objects[elapsed] = Value::UNBOUND;
        }
    }
    /// GNU `init_alloc`, at each process's start: no collection done yet.
    pub(crate) fn reset_collection_counters(&mut self) {
        self.gc.reset_counters();
        let (done, elapsed) = self.forwarded.gc_done;
        self.forwarded.ints[done] = 0;
        self.forwarded.objects[elapsed] = Value::UNBOUND;
    }
    /// The interned slot of the per-buffer built-in (`DEFVAR_PER_BUFFER`) at
    /// forwarded index I, the place a `Fwd::Buffer` names, once its symbol
    /// exists.
    pub(crate) fn per_buffer_slot(&self, i: usize) -> Option<usize> {
        self.names.get(C_VARIABLES[self.forwarded.buffer_vars[i]].name).copied()
    }
    /// GNU `SYMBOL_FORWARDED`: the forwarding of interned SLOT, if it names a
    /// built-in variable. Initialises and caches SLOT's lazy redirect.
    /// A tracked built-in variable is the forwarding the tracking keeps; a
    /// tracked plain one is `Fwd::Tracked`.
    pub(super) fn forwarding(&mut self, slot: usize) -> Option<Fwd> {
        let fwd = self.access_forwarding(slot)?;
        if !matches!(fwd, Fwd::Tracked(_)) { return Some(fwd); }
        match self.kept_redirect(slot) {
            Some(VariableRedirect::Forwarded(kept)) => Some(kept),
            // A tracked buffer-local variable is no built-in.
            Some(VariableRedirect::Localized | VariableRedirect::LocalizedForwarded(_)) => None,
            _ => Some(fwd),
        }
    }
    /// [`Vm::forwarding`] as the access paths dispatch on it: every tracked
    /// variable is `Fwd::Tracked`.
    pub(super) fn access_forwarding(&mut self, slot: usize) -> Option<Fwd> {
        let redirect = self.variable_redirects.get(slot).copied().flatten()
            .or_else(|| self.initial_redirect(slot));
        match redirect {
            Some(VariableRedirect::Forwarded(fwd)) => Some(fwd),
            _ => None,
        }
    }
    /// Only an interned symbol can acquire its name's built-in redirect.
    #[cold]
    fn initial_redirect(&mut self, slot: usize) -> Option<VariableRedirect> {
        if !self.in_initial_obarray(slot) { return None; }
        let name = self.symbol_names.get(slot)?.clone();
        self.initialize_variable_redirect(&name, slot);
        self.variable_redirects[slot]
    }
    /// [`Vm::forwarding`] without caching, for `&self` readers.
    pub(super) fn forwarding_ref(&self, slot: usize) -> Option<Fwd> {
        match self.variable_redirects.get(slot).copied().flatten() {
            Some(VariableRedirect::Forwarded(fwd @ Fwd::Tracked(_))) => Some(self.tracked_forwarding(slot).unwrap_or(fwd)),
            Some(VariableRedirect::Forwarded(fwd)) => Some(fwd),
            Some(_) => None,
            None => {
                let name = self.symbol_names.get(slot)?;
                (self.names.get(name) == Some(&slot)).then(|| Forwarded::lookup(name)).flatten()
            }
        }
    }
    /// The C storage of a localized global built-in (GNU's blv over its
    /// forwarding): its default lives there, its buffer-local values in each
    /// buffer's own store.
    pub(super) fn localized_forwarded(&self, slot: usize) -> Option<Fwd> {
        match self.kept_redirect(slot) {
            Some(VariableRedirect::LocalizedForwarded(fwd @ (Fwd::Bool(_) | Fwd::Int(_) | Fwd::Obj(_)))) => Some(fwd),
            _ => None,
        }
    }
    /// VALUE as a buffer-local binding of FWD's variable holds it, as
    /// `store_symval_forwarding` stores it: a Boolean's t or nil, an
    /// integer only, any other object as it is.
    pub(super) fn localized_value(fwd: Fwd, value: Value) -> std::result::Result<Value, Fault> {
        match fwd {
            Fwd::Bool(_) => Ok(Value::from_bool(value != Value::NIL)),
            Fwd::Int(_) if value.integer_value().is_none() => Err(Fault::Wrong("integerp", value)),
            _ => Ok(value),
        }
    }
    pub(super) fn native_forwarding(&mut self, slot: usize) -> Option<Fwd> {
        self.localized_forwarded(slot).or_else(|| self.access_forwarding(slot))
    }
    pub(super) fn check_boolean_default(&self, slot: usize, value: Value) -> Result<()> {
        if matches!(self.localized_forwarded(slot), Some(Fwd::Bool(_))) && value != Value::NIL && value != Value::TRUE {
            return Err(format!("Romacs VM localized Boolean default requires nil or t: {}", self.symbol_names[slot]));
        }
        Ok(())
    }
    /// BVAR (BUFFER, I): BUFFER's own slot when it holds one there, as
    /// GNU's one load; else `forwarded_buffer_value_placed`.
    #[inline]
    pub(super) fn forwarded_buffer_value(&mut self, buffer: usize, i: u16) -> Value {
        let own = match self.objects.get(buffer) {
            Some(data::Object::Buffer(b)) if i != UNDO_LIST_PLACE || b.base == Value::NIL => b.per_buffer.get(i),
            Some(data::Object::ByteBuffer(b)) => b.per_buffer.get(i),
            _ => None,
        };
        match own {
            Some(value) => value,
            None => self.forwarded_buffer_value_placed(buffer, i),
        }
    }
    /// The read of slot I that BUFFER does not hold itself: an indirect
    /// buffer's undo list (its base's), a slot not yet filled that is local
    /// in every buffer, or the default.
    #[inline(never)]
    fn forwarded_buffer_value_placed(&mut self, buffer: usize, i: u16) -> Value {
        // Not local in BUFFER, which is the one to read, and never filled in
        // place: the default, without finding the buffer again.
        if i != UNDO_LIST_PLACE && !PerBuffer::always_local(i) && self.objects.per_buffer(buffer).is_some() {
            return self.per_buffer_default(i);
        }
        let buffer = self.objects.per_buffer_owner(buffer, i);
        if let Some(value) = self.objects.per_buffer(buffer).and_then(|p| p.get(i)) { return value; }
        if PerBuffer::always_local(i) {
            let value = self.per_buffer_initial(i);
            self.objects.per_buffer_mut(buffer).expect("buffer").set(i, value);
            value
        } else { self.per_buffer_default(i) }
    }
    pub(super) fn reset_forwarded_modes(&mut self, buffer: usize) {
        for i in RESET_PLACES {
            self.objects.per_buffer_mut(buffer).expect("buffer").clear_local(i);
            self.forwarded_buffer_value(buffer, i);
        }
    }
    /// BVAR (BUFFER, `undo_list`).
    pub(crate) fn undo_list_of(&mut self, buffer: usize) -> Value {
        self.forwarded_buffer_value(buffer, UNDO_LIST_PLACE)
    }
    /// The directory a new buffer starts with: the current buffer's
    /// (`reset_buffer`), or before any buffer exists (nil current, the
    /// `*scratch*` not yet made) the startup directory.
    pub(crate) fn inherited_directory(&mut self) -> Value {
        let Some(Fwd::Buffer(i)) = Forwarded::lookup("default-directory") else { unreachable!("declared") };
        let current = self.buffer_cell();
        if let Some(buffer) = current.object_index_if()
            && self.objects.per_buffer(buffer).is_some()
        {
            return self.forwarded_buffer_value(buffer, i);
        }
        self.startup_directory_value()
    }
    /// `bset_directory` (BUFFER, DIRECTORY).
    pub(crate) fn set_directory_of(&mut self, buffer: usize, directory: Value) {
        let i = LIFECYCLE_PLACES[0];
        if let Some(locals) = self.objects.per_buffer_mut(buffer) { locals.set(i, directory); }
    }
    fn current_buffer_object(&mut self) -> std::result::Result<usize, Fault> {
        self.buffer_index().map_err(Fault::Error)
    }
    /// Snapshot live visits without changing current-buffer or dynamic bindings.
    /// Callers are leaf primitives: no collection occurs while Values are held.
    /// Each visit's `buffer-file-name` as host bytes (`ENCODE_FILE`), its
    /// identity and its saved truename.
    pub(crate) fn file_visits(&self) -> Vec<FileVisit> {
        // In the buffer list's order, as get-file-buffer walks Vbuffer_alist.
        let mut buffers = self.buffer_order();
        let current = self.buffer_cell();
        if !buffers.contains(&current) { buffers.push(current); }
        buffers.into_iter().filter_map(|buffer| {
            let index = buffer.object_index_if()?;
            let locals = self.objects.per_buffer(index)?;
            let name = self.file_name_bytes(locals.get(per_buffer::FILE_NAME)?)?;
            Some((buffer, name, locals.file_identity, locals.truename.clone()))
        }).collect()
    }

    /// Whether BUFFER has a `buffer-file-name' or `buffer-file-truename' of
    /// its own: its kill then asks to save and unlocks the file.
    pub(crate) fn buffer_names_a_file(&self, buffer: Value) -> bool {
        buffer.object_index_if().and_then(|i| self.objects.per_buffer(i)).is_some_and(PerBuffer::names_a_file)
    }
    /// The saved truename of BUFFER's visit, when BUFFER visits a file:
    /// one buffer's record, without walking the others (lock-buffer).
    pub(crate) fn visit_truename(&self, buffer: Value) -> Option<Vec<u8>> {
        let locals = self.objects.per_buffer(buffer.object_index_if()?)?;
        self.file_name_bytes(locals.get(per_buffer::FILE_NAME)?)?;
        locals.truename.clone()
    }
    /// The visit whose saved truename is TRUENAME, compared in place:
    /// filelock.c `get_truename_buffer`. The current buffer is tried first,
    /// as a lock is nearly always its own visit's, so locking N buffers
    /// does not walk the buffer list N times; only when two buffers visit
    /// one truename can the answer differ from GNU's first in list order.
    pub(crate) fn visit_with_truename(&self, truename: &std::path::Path) -> Option<Value> {
        use std::os::unix::ffi::OsStrExt;
        let visits = |buffer: &Value| {
            let Some(locals) = buffer.object_index_if().and_then(|n| self.objects.per_buffer(n)) else { return false };
            locals.truename.as_deref().is_some_and(|saved| std::path::Path::new(std::ffi::OsStr::from_bytes(saved)) == truename)
                && locals.get(per_buffer::FILE_NAME).and_then(|name| self.file_name_bytes(name)).is_some()
        };
        let current = self.buffer_cell();
        if visits(&current) { return Some(current); }
        self.buffer_order().into_iter().find(visits)
    }

    /// GNU `bset_<field> (b, VALUE)` for buffer INDEX: its own slot of the
    /// per-buffer variable NAME, or its Lisp local of NAME when it has one.
    pub(crate) fn set_per_buffer_of(&mut self, index: usize, name: &str, value: Value) {
        if let Some(Fwd::Buffer(i)) = Forwarded::lookup(name) {
            if let Some(locals) = self.objects.per_buffer_mut(index) { locals.set(i, value); }
        } else if let Some(&slot) = self.names.get(name)
            && let Some(local) = self.objects.local_entry(index, slot)
        {
            self.objects.set_local(local, slot, value);
        }
    }
    /// GNU `bset_<field> (current_buffer, VALUE)`: write the current buffer's
    /// own slot of the per-buffer variable NAME and flag it local, bypassing
    /// `let` bindings and the predicate, as C does when it sets a BVAR
    /// directly (fileio.c:5157 `bset_filename`).
    pub(crate) fn bset_current(&mut self, name: &str, value: Value) -> std::result::Result<(), Fault> {
        let Some(Fwd::Buffer(i)) = Forwarded::lookup(name) else {
            return Err(Fault::Error(format!("{name} is not a Romacs VM per-buffer variable")));
        };
        let buffer = self.current_buffer_object()?;
        if name == "buffer-file-name" {
            use std::os::unix::ffi::{OsStrExt, OsStringExt};
            let path = self.file_name_bytes(value).map(|bytes| std::path::PathBuf::from(std::ffi::OsString::from_vec(bytes)));
            let identity = path.as_ref().and_then(file_identity);
            let truename = path.map(|path| crate::host::canonicalize(&path).unwrap_or(path).into_os_string().as_bytes().to_vec());
            let locals = self.objects.per_buffer_mut(buffer).expect("live buffer");
            locals.file_identity = identity;
            locals.truename = truename;
        }
        self.objects.per_buffer_mut(buffer).expect("live buffer").set(i, value);
        Ok(())
    }
    /// Native storage, including the default of a localized Boolean.
    /// Effective reads go through `variable_value` and its local table.
    pub(super) fn forwarded_value(&mut self, fwd: Fwd) -> Result<Value> {
        Ok(match fwd {
            Fwd::Obj(i) => self.forwarded_object(i),
            Fwd::Bool(i) => if self.forwarded.bools[i as usize] { Value::TRUE } else { Value::NIL },
            Fwd::Int(i) => Value::integer(self.forwarded.ints[i as usize])?,
            Fwd::Buffer(i) => {
                let buffer = self.buffer_index()?;
                self.forwarded_buffer_value(buffer, i)
            }
            Fwd::Stream(i) => self.streams().cell(self.stream(), i),
            Fwd::Tracked(slot) => return self.tracked(slot as usize, Access::Read, |vm| vm.variable_value(slot as usize)),
        })
    }
    /// GNU `default_value`, `SYMBOL_FORWARDED` arm: a per-buffer variable's
    /// default, otherwise the current value.
    pub(super) fn forwarded_default(&mut self, fwd: Fwd) -> Result<Value> {
        match fwd {
            Fwd::Buffer(i) => Ok(self.per_buffer_default(i)),
            Fwd::Tracked(slot) => self.tracked(slot as usize, Access::Read, |vm| vm.default_value(slot as usize)),
            _ => self.forwarded_value(fwd),
        }
    }
    /// data.c `check_fwd_predicate`'s `FWDPRED_Qfraction`: VALUE is a number
    /// in 0.0..=1.0, else `wrong_range`'s error.
    fn check_fraction(&self, value: Value) -> std::result::Result<(), Fault> {
        let valid = match self.numeric_ref(value) {
            Some(NumRef::Fix(n)) => (0..=1).contains(&n),
            Some(NumRef::Float(f)) => (0.0..=1.0).contains(&f),
            _ => return Err(Fault::Wrong("numberp", value)),
        };
        if valid { return Ok(()); }
        Err(Fault::Error(format!("{WRONG_VALUE}Value should be from 0.0 to 1.0")))
    }
    /// data.c `check_choice`: VALUE is one of CHOICE, else `wrong_choice`'s
    /// "One of A, B or C should be specified".
    fn check_choice(&mut self, choice: &[&str], value: Value) -> std::result::Result<(), Fault> {
        if choice.iter().any(|&name| self.intern(name) == value) { return Ok(()); }
        let mut text = String::from("One of ");
        for (i, name) in choice.iter().enumerate() {
            text.push_str(name);
            text.push_str(if i + 1 == choice.len() { " should be specified" } else if i + 2 == choice.len() { " or " } else { ", " });
        }
        Err(Fault::Error(format!("{WRONG_VALUE}{text}")))
    }

    fn store_forwarded_bool(&mut self, i: u16, value: Value) {
        self.forwarded.bools[i as usize] = value != Value::NIL;
        if i == *NEXT_CALL { self.debug_hooks_changed(); }
    }

    /// GNU `store_symval_forwarding` into BUFFER (an object index; ignored
    /// unless FWD is per-buffer).
    fn store_forwarded(&mut self, fwd: Fwd, value: Value, buffer: usize) -> std::result::Result<(), Fault> {
        match fwd {
            Fwd::Obj(i) => self.forwarded.objects[i as usize] = value,
            Fwd::Bool(i) => self.store_forwarded_bool(i, value),
            Fwd::Int(i) => {
                // Forwarded integer slots accept only immediate fixnums.
                let n = value.integer_value().ok_or_else(|| Fault::Wrong("integerp", value))?;
                self.forwarded.set_int(i as usize, n);
            }
            Fwd::Buffer(i) => {
                if value != Value::NIL {
                    let Kind::PerBuffer { predicate, .. } = C_VARIABLES[self.forwarded.buffer_vars[i as usize]].kind else { unreachable!() };
                    match predicate {
                        Some(Predicate::Integerp) if value.integer_value().is_none() => {
                            return Err(Fault::Wrong("integerp", value));
                        }
                        Some(Predicate::Symbolp) if value != Value::TRUE && value.index_if(7).is_none() => {
                            return Err(Fault::Wrong("symbolp", value));
                        }
                        Some(Predicate::Stringp) if self.str_view(value).is_none() => {
                            return Err(Fault::Wrong("stringp", value));
                        }
                        Some(Predicate::Fraction) => self.check_fraction(value)?,
                        Some(Predicate::Choice(choice)) => self.check_choice(choice, value)?,
                        _ => {}
                    }
                }
                // GNU writes the buffer's slot whether or not its flag is
                // set; an unflagged slot always mirrors the default, so Romacs
                // keeps only flagged (local) values.
                let buffer = self.objects.per_buffer_owner(buffer, i);
                if self.objects.per_buffer_local_p(buffer, i) {
                    self.objects.per_buffer_mut(buffer).expect("live buffer").set(i, value);
                }
            }
            Fwd::Stream(i) => self.store_stream(crate::command_loop::Store::Cell(i, value)),
            Fwd::Tracked(_) => unreachable!("set_forwarded acts through the tracking"),
        }
        Ok(())
    }
    /// GNU `let_shadows_buffer_binding_p`: a `let` of SLOT's default made
    /// in the current buffer is in effect.
    fn let_shadows_buffer_binding(&self, slot: usize) -> bool {
        let buffer = self.buffer_cell();
        // HOST(dynamic:saved): reads the bound variable, owner or flag, not the saved value
        self.mutator.dynamic.iter().any(|&(bound, _, owner, kind)| bound == slot && kind == Let::Default && owner == buffer)
    }
    /// GNU `set_internal` (data.c:1806): setting per-buffer variable I with
    /// no local value in BUFFER, within a `let` of its default made there,
    /// sets the default through `set_default_internal`.
    pub(super) fn sets_shadowed_default(&self, slot: usize, i: u16, buffer: usize) -> bool {
        !self.objects.per_buffer_local_p(buffer, i) && self.let_shadows_buffer_binding(slot)
    }
    /// GNU `set_internal`, `SYMBOL_FORWARDED` arm (data.c:1791-1818).
    pub(super) fn set_forwarded(&mut self, slot: usize, fwd: Fwd, value: Value, flag: SetFlag) -> std::result::Result<(), Fault> {
        if let Fwd::Tracked(cell) = fwd {
            return self.tracked(cell as usize, Access::Write, |vm| vm.assign_variable(slot, value)).map_err(Fault::Error);
        }
        if value == Value::UNBOUND {
            return Err(Fault::Error(format!("{UNBINDABLE}{}", self.symbol_names[slot])));
        }
        let mut buffer = 0;
        if let Fwd::Buffer(i) = fwd {
            buffer = self.current_buffer_object()?;
            if flag == SetFlag::Set && !self.objects.per_buffer_local_p(buffer, i) {
                if self.let_shadows_buffer_binding(slot) {
                    self.set_forwarded_default(slot, fwd, value, flag)?;
                } else {
                    // SET_PER_BUFFER_VALUE_P before the predicate check, as
                    // GNU: a rejected value still leaves the buffer local.
                    let current = self.per_buffer_default(i);
                    self.objects.per_buffer_mut(buffer).expect("live buffer").set(i, current);
                }
            }
        }
        self.store_forwarded(fwd, value, buffer)
    }
    /// GNU `set_default_internal`, `SYMBOL_FORWARDED` arm (data.c:2085-2124):
    /// a per-buffer default is stored WITHOUT the predicate.
    pub(super) fn set_forwarded_default(&mut self, slot: usize, fwd: Fwd, value: Value, flag: SetFlag) -> std::result::Result<(), Fault> {
        self.check_boolean_default(slot, value).map_err(Fault::Error)?;
        match fwd {
            Fwd::Buffer(i) => {
                self.forwarded.defaults[i as usize] = value;
                Ok(())
            }
            Fwd::Tracked(cell) => self.tracked(cell as usize, Access::Write, |vm| vm.set_default_value(slot, value)),
            _ => self.set_forwarded(slot, fwd, value, flag),
        }
    }
    /// The stream a binding of SLOT made with OWNER recorded, when SLOT is
    /// a stream cell (GNU's `let.where.kbd`): what its saved value, its
    /// restore and every reader of saved bindings belong to.
    pub(crate) fn binding_stream(&self, slot: usize, owner: Value) -> Option<crate::command_loop::StreamId> {
        if matches!(self.forwarding_ref(slot), Some(Fwd::Stream(_))) { owner_stream(self, owner) } else { None }
    }
    /// Whether a binding of SLOT made with OWNER binds the variable the
    /// current stream sees: any binding but a stream cell's on another stream.
    pub(crate) fn binding_here(&self, slot: usize, owner: Value) -> bool {
        self.binding_stream(slot, owner).is_none_or(|stream| stream == self.stream())
    }

    /// GNU `specbind` for a forwarded SLOT (the end of any alias chain): the
    /// binding it records, (SLOT OLD OWNER LET-DEFAULT). A per-buffer
    /// variable with no local value here, or a localized Boolean, binds its
    /// default (`SPECPDL_LET_DEFAULT`).
    pub(super) fn forwarded_binding(&mut self, slot: usize, fwd: Fwd) -> std::result::Result<(usize, Value, Value, Let), Fault> {
        let old = self.forwarded_value(fwd).map_err(Fault::Error)?;
        // GNU's `let.where.kbd`: a stream cell's binding records its stream,
        // as a fixnum, which the collector passes over.
        let owner = match fwd {
            Fwd::Stream(_) => Value::integer(i64::try_from(self.stream().number()).unwrap_or(i64::MAX)).map_err(Fault::Error)?,
            _ => self.buffer_cell(),
        };
        // Only a per-buffer variable needs the current buffer; binding any
        // other forwarded variable must not create the initial one.
        let let_default = self.localized_forwarded(slot).is_some() || match fwd {
            Fwd::Buffer(i) => {
                let buffer = self.current_buffer_object()?;
                !self.objects.per_buffer_local_p(buffer, i)
            }
            _ => false,
        };
        let kind = if let_default { Let::Default } else if matches!(fwd, Fwd::Buffer(_)) { Let::Local } else { Let::Plain };
        Ok((slot, old, owner, kind))
    }
    /// GNU `do_specbind`'s store for a forwarded SLOT, once its binding is
    /// recorded: a failed store leaves that binding to restore OLD.
    /// A stream cell's binding stores into the stream it recorded in OWNER,
    /// whatever stream a `let` watcher made current meanwhile.
    pub(super) fn store_forwarded_binding(&mut self, slot: usize, fwd: Fwd, value: Value, kind: Let, owner: Value) -> std::result::Result<(), Fault> {
        if let Fwd::Stream(i) = fwd {
            let stream = self.binding_stream(slot, owner).ok_or_else(|| Fault::Error(LOST_STREAM.into()))?;
            self.streams_mut().store(stream, crate::command_loop::Store::Cell(i, value));
            return Ok(());
        }
        let value = match self.localized_forwarded(slot) { Some(localized) => Self::localized_value(localized, value)?, None => value };
        if kind == Let::Default {
            self.set_forwarded_default(slot, fwd, value, SetFlag::Bind)
        } else {
            self.set_forwarded(slot, fwd, value, SetFlag::Bind)
        }
    }
    /// GNU `do_one_unbind` for a forwarded binding of SLOT. A default
    /// binding, and a global variable's `SPECPDL_LET`, restore through
    /// `set_default_internal`, which reports `set`; for a variable still
    /// global it then calls `set_internal`, which reports `unlet`.
    /// `SPECPDL_LET_LOCAL` reports `unlet` in OWNER and restores, only if
    /// OWNER still has its local value. A watcher's signal leaves the value
    /// unrestored, as does a saved integer that set-default-toplevel-value
    /// replaced with a non-integer, which signals once the watchers ran.
    pub(super) fn unbind_forwarded(&mut self, slot: usize, fwd: Fwd, old: Value, owner: Value, kind: Let) -> Result<()> {
        let let_default = kind == Let::Default;
        let mut local = owner.object_index_if();
        if let Fwd::Buffer(i) = fwd && !let_default && !local.is_some_and(|buffer| self.objects.per_buffer_local_p(buffer, i)) {
            return Ok(());
        }
        let mut old = old;
        if self.variable_trapped(slot) {
            // The popped value is rooted across its watchers and read back.
            let frame = self.root_frame(&[old, owner]);
            let notified = self.notify_unbind_forwarded(slot, fwd, &frame, let_default);
            let owner;
            [old, owner] = self.release_frame(frame);
            notified?;
            // The owner's index, as its buffer may have moved.
            local = owner.object_index_if();
        }
        match fwd {
            Fwd::Tracked(_) => unreachable!("unbind_one restores a tracked binding through the tracking"),
            Fwd::Obj(i) => self.forwarded.objects[i as usize] = old,
            Fwd::Bool(i) => self.store_forwarded_bool(i, old),
            Fwd::Int(i) => {
                let Some(n) = old.integer_value() else {
                    let predicate = self.intern("integerp");
                    let condition = self.intern("wrong-type-argument");
                    let data = self.list_value(&[predicate, old]);
                    self.mutator.propagated_escape = Some(crate::threaded::Escape::Signal(condition, data));
                    return Err("forwarded variable wrong-type-argument integerp".into());
                };
                self.forwarded.set_int(i as usize, n);
            }
            Fwd::Stream(i) => {
                let stream = owner_stream(self, owner).ok_or(LOST_STREAM)?;
                self.streams_mut().store(stream, crate::command_loop::Store::Cell(i, old));
            }
            Fwd::Buffer(i) if let_default => self.forwarded.defaults[i as usize] = old,
            Fwd::Buffer(i) => {
                let owner = self.objects.per_buffer_owner(local.expect("live owner"), i);
                self.objects.per_buffer_mut(owner).expect("live buffer").set(i, old);
            }
        }
        Ok(())
    }
    /// `unbind_forwarded`'s notifications, reading OLD and OWNER from FRAME
    /// before each.
    fn notify_unbind_forwarded(&mut self, slot: usize, fwd: Fwd, frame: &crate::gc::RootFrame, let_default: bool) -> Result<()> {
        // A stream cell reports what GNU reports for its class: KBOARD one
        // `set`, a C global `set` then `unlet` (below), a Lisp one `unlet`.
        if let Fwd::Stream(i) = fwd {
            match stream_class(i) {
                // REENTRY(notify_watchers_at, rooted): OLD and OWNER are read from the caller's frame before each call
                StreamClass::Kboard => return self.notify_watchers_at(slot, self.rooted(frame, 0), "set", Some(Value::NIL)),
                // REENTRY(notify_watchers, rooted): OLD and OWNER are read from the caller's frame before each call
                StreamClass::Lisp => return self.notify_watchers(slot, self.rooted(frame, 0), "unlet"),
                StreamClass::Global => {}
            }
        }
        if matches!(fwd, Fwd::Buffer(_)) && !let_default {
            // REENTRY(notify_watchers_at, rooted): OLD and OWNER are read from the caller's frame before each call
            return self.notify_watchers_at(slot, self.rooted(frame, 0), "unlet", Some(self.rooted(frame, 1)));
        }
        // REENTRY(notify_watchers_at, rooted): OLD and OWNER are read from the caller's frame before each call
        self.notify_watchers_at(slot, self.rooted(frame, 0), "set", Some(Value::NIL))?;
        if !matches!(fwd, Fwd::Buffer(_)) && self.localized_forwarded(slot).is_none() {
            // REENTRY(notify_watchers, rooted): OLD and OWNER are read from the caller's frame before each call
            self.notify_watchers(slot, self.rooted(frame, 0), "unlet")?;
        }
        Ok(())
    }
    /// GNU `make-local-variable` on a forwarded variable (data.c:2245).
    pub(super) fn make_forwarded_local(&mut self, slot: usize, fwd: Fwd) -> Result<()> {
        match fwd {
            Fwd::Bool(_) | Fwd::Int(_) | Fwd::Obj(_) => {
                self.promote_forwarded_local(slot, true)?;
                self.make_local_variable(slot)
            }
            Fwd::Buffer(i) => {
                let buffer = self.buffer_index()?;
                if !self.objects.per_buffer_local_p(buffer, i) {
                    let current = self.per_buffer_default(i);
                    self.objects.per_buffer_mut(buffer).expect("live buffer").set(i, current);
                }
                Ok(())
            }
            Fwd::Stream(_) => self.promote_forwarded_local(slot, true),
            Fwd::Tracked(_) => self.tracked(slot, Access::Write, |vm| vm.make_local_variable(slot)),
        }
    }
    /// The condition GNU signals for a forwarded store fault rendered by
    /// [`fault_text`], with VALUE the value being stored.
    pub(super) fn forwarded_condition(&mut self, error: &str, value: Value) -> Option<(Value, Value)> {
        let (condition, data) = if let Some(predicate) = error.strip_prefix(WRONG_TYPE) {
            let predicate = self.intern(predicate);
            ("wrong-type-argument", vec![predicate, value])
        } else if error.starts_with(UNBINDABLE) {
            let message = self.make_lisp_string(error.as_bytes().to_vec(), true);
            ("error", vec![message])
        } else if let Some(message) = error.strip_prefix(PLAIN_ERROR) {
            let message = self.make_lisp_string(message.as_bytes().to_vec(), false);
            ("error", vec![message])
        } else if let Some(message) = error.strip_prefix(WRONG_VALUE) {
            let message = self.make_lisp_string(message.as_bytes().to_vec(), false);
            ("error", vec![message, value])
        } else {
            return None;
        };
        let condition = self.intern(condition);
        Some((condition, self.list_value(&data)))
    }
}

/// The stream a stream cell's binding recorded (`Vm::forwarded_binding`).
fn owner_stream(vm: &Vm, owner: Value) -> Option<crate::command_loop::StreamId> {
    owner.index_value().and_then(|n| vm.streams().id(n))
}

const LOST_STREAM: &str = "a stream cell's binding records a live stream";

/// data.c's refusal of a buffer-local value for a KBOARD variable
/// (`make-local-variable`, `make-variable-buffer-local`, `data.c:2222`,
/// `:2287`), which Romacs's stream cells all share (divergence D007).
pub(crate) fn not_buffer_local(vm: &Vm, slot: usize) -> String {
    format!("{PLAIN_ERROR}Symbol {} may not be buffer-local", vm.symbol_names[slot])
}

#[cfg(test)]
mod forwarded_tests;

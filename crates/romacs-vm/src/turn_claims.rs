//! Buffer write claims of the turns a host parks (`romacs_core::Claims`,
//! `Vm::set_host_parking`): a turn's first write of a buffer's text or
//! point claims it until the turn ends (a minibuffer's, until its read
//! exits), so a turn parked at a wait keeps its buffers as it left them.
//! Another turn's write there parks it on the buffer, queued in the order
//! the turns asked, before anything of the write has run; the host resumes
//! it when the claim is handed on, and the write's primitive runs again. A
//! write that cannot park (no host turn, a nested engine, a continuation, a
//! turn inside a minibuffer) goes through, counted by its site, and so does
//! a callback borrowing its caller's turn (D3). A background process turn
//! holds free buffers through its waits. A callback cannot queue behind
//! a command which may be waiting for its reply.
use std::collections::BTreeMap;

use romacs_core::claims::Claims;
use romacs_core::{BufferId, ClaimKey, TurnId};

use crate::data::Object;
use crate::prim::{Fault, Leaf, Next, Step};
use crate::{Value, Vm};

#[derive(Default)]
pub(crate) struct TurnClaims {
    claims: Claims,
    /// The host turn running now, whose writes claim.
    running: Option<TurnId>,
    /// The running turn's last claimed buffer: the gate's one compare.
    granted: Option<BufferId>,
    /// Whether a refused claim may park the running turn: inside a
    /// primitive's body entered from a call, until its first claimed write
    /// (`Vm::call_generated`), whose retry would repeat that write.
    pub(crate) parks: bool,
    /// Turns handed a buffer by a release, for the host to resume.
    handed: Vec<(TurnId, ClaimKey)>,
    /// Turns woken from a claim wait that closed a cycle, each the
    /// youngest of its cycle: its retried write signals
    /// `buffer-lock-cycle' (`claim_write`).
    cycled: std::collections::BTreeSet<TurnId>,
    /// Writes into a buffer another turn holds that went through, by site.
    through: BTreeMap<&'static str, u64>,
    /// Whether the primitive running now has counted its write through:
    /// one count a call, however many gates its write passes.
    counted: bool,
    /// A process's output goes into its buffer with no Lisp run
    /// (`romacs--read-process-output''s quiet insertion): a filter's write.
    quiet_filter: bool,
}

impl TurnClaims {
    /// One wait graph includes buffer, feature and file claims. The youngest
    /// turn in a cycle signals on retry and releases its claims on unwind.
    fn enqueue(&mut self, key: ClaimKey, turn: TurnId) -> bool {
        let _ = self.claims.claim(key, turn);
        if let Some(cycle) = self.claims.cycle(turn)
            && let Some(&(youngest, waits_on)) = cycle.iter().max_by_key(|(turn, _)| *turn) {
            self.claims.withdraw(youngest);
            if youngest == turn { return false; }
            self.cycled.insert(youngest);
            self.handed.push((youngest, waits_on));
        }
        true
    }

    /// A primitive's body begins, at a call: it may park until it writes.
    pub(crate) fn enter(&mut self) {
        self.parks = true;
        self.counted = false;
    }

    fn count(&mut self, site: &'static str) {
        if !std::mem::replace(&mut self.counted, true) {
            *self.through.entry(site).or_default() += 1;
        }
    }
}

impl Vm {
    /// Gate a write of the buffer at INDEX, by SITE: claimed for the running
    /// turn, or parked on its holder (`Fault::Claim`, at a primitive's entry
    /// only), or let through and counted.
    pub(crate) fn claim_write(&mut self, index: usize, site: &'static str) -> Result<(), Fault> {
        let Some(turn) = self.turn_claims.running else {
            if !self.turn_claims.claims.is_empty() { self.count_through(index, site); }
            return Ok(());
        };
        let Some(buffer) = self.claim_id(index) else { return Ok(()) };
        if self.turn_claims.granted == Some(buffer) { return Ok(()); }
        if self.borrowed_filter() {
            self.count_through(index, site);
            return Ok(());
        }
        let claims = &mut self.turn_claims;
        if claims.claims.grant(ClaimKey::Buffer(buffer), turn) {
            claims.granted = Some(buffer);
            claims.parks = false;
            return Ok(());
        }
        // A callback may already have consumed the only reply that
        // will let the holder finish. Preserve D3 on a conflict.
        if self.callback_process().is_some() {
            self.turn_claims.count("process-turn");
            return Ok(());
        }
        // Woken out of a cycle's wait: its retried write signals, before any
        // gate lets it through.
        if self.turn_claims.cycled.remove(&turn) {
            return Err(self.lock_cycle());
        }
        if self.turn_claims.parks && self.may_park() && self.turn_blocks_at().is_none() {
            if !self.turn_claims.enqueue(ClaimKey::Buffer(buffer), turn) {
                return Err(self.lock_cycle());
            }
            let written = self.buffer_id_at(index).unwrap_or(buffer.0);
            return Err(Fault::Claim(buffer.0, written));
        }
        self.turn_claims.count(site);
        Ok(())
    }

    /// A write of the buffer at INDEX on a path that cannot park or count
    /// (an in-place or quiet case): claimed and true, or false when another
    /// turn holds it, for the general path, which parks or counts.
    pub(crate) fn claim_free(&mut self, index: usize) -> bool {
        if self.turn_claims.claims.is_empty() && self.turn_claims.running.is_none() { return true; }
        let Some(buffer) = self.claim_id(index) else { return true };
        let Some(turn) = self.turn_claims.running else { return self.turn_claims.claims.holder(ClaimKey::Buffer(buffer)).is_none() };
        if self.turn_claims.granted == Some(buffer) { return true; }
        if self.borrowed_filter() { return self.turn_claims.claims.holder(ClaimKey::Buffer(buffer)).is_none_or(|holder| holder == turn); }
        let granted = self.turn_claims.claims.grant(ClaimKey::Buffer(buffer), turn);
        if granted { self.turn_claims.granted = Some(buffer); }
        granted
    }

    /// Put point of the buffer at INDEX at AT, which the caller has checked:
    /// claimed for the running turn as `claim_write`'s when it moves, and
    /// nothing when it stays where it was.
    pub(crate) fn put_point(&mut self, index: usize, at: crate::coordinates::ByteOffset) -> Result<(), Fault> {
        if self.text_at(index).map_err(Fault::Error)?.point() != at { self.claim_write(index, "point")?; }
        self.text_at_mut(index).map_err(Fault::Error)?.set_point(at);
        Ok(())
    }

    /// `(buffer-lock-cycle)`: the running turn's write would close a cycle
    /// of turns waiting on each other's buffers.
    fn lock_cycle(&mut self) -> Fault {
        Fault::Signal(self.known_symbol(crate::known::Known::BufferLockCycle), Value::NIL)
    }

    /// A quiet insertion cannot park. A callback borrowing a command's
    /// wait must not claim buffers on the command's behalf (D3).
    fn borrowed_filter(&self) -> bool {
        self.turn_claims.quiet_filter || (self.callback_process().is_some() && !self.process_turn())
    }

    pub(crate) fn process_turn(&self) -> bool {
        self.known_slot_peek(crate::Known::RomacsProcessTurn).is_some_and(|slot| !matches!(self.var(slot), Value::NIL | Value::UNBOUND))
    }

    fn callback_process(&self) -> Option<Value> {
        let proc = self.var(self.known_slot_peek(crate::Known::RomacsFiltering)?);
        (!matches!(proc, Value::NIL | Value::UNBOUND)).then_some(proc)
    }

    /// Process output goes into its buffer with no Lisp run while ON: a
    /// filter's write (`borrowed_filter`).
    pub(crate) fn set_quiet_filter(&mut self, on: bool) {
        self.turn_claims.quiet_filter = on;
    }

    fn count_through(&mut self, index: usize, site: &'static str) {
        let Some(buffer) = self.claim_id(index) else { return };
        if self.turn_claims.claims.holder(ClaimKey::Buffer(buffer)).is_some_and(|holder| Some(holder) != self.turn_claims.running) {
            self.turn_claims.count(site);
        }
    }

    /// The claim key of the buffer at INDEX: its base's, for an indirect
    /// buffer, which shares the base's text.
    fn claim_id(&mut self, index: usize) -> Option<BufferId> {
        let index = match self.objects.get(index)? {
            Object::Buffer(b) if b.base != Value::NIL => b.base.index(0).ok()?.checked_sub(1)?,
            Object::Buffer(_) | Object::ByteBuffer(_) => index,
            _ => return None,
        };
        self.buffer_id_at(index).map(BufferId)
    }

    /// The host turn running now, if any.
    pub(crate) fn running_turn(&self) -> Option<TurnId> {
        self.turn_claims.running
    }

    /// Turn ID runs: its writes claim.
    pub(crate) fn claims_run(&mut self, id: TurnId) {
        self.turn_claims.running = Some(id);
        self.turn_claims.granted = None;
    }

    /// Turn ID parked: it keeps its claims, and claims OWNER, the buffer it
    /// runs for, when free (the type-ahead in that buffer waits for it).
    pub(crate) fn claims_park(&mut self, id: TurnId, owner: Option<Value>) {
        if let Some(index) = owner.and_then(|owner| owner.index(0).ok()?.checked_sub(1))
            && let Some(buffer) = self.claim_id(index) {
            self.turn_claims.claims.grant(ClaimKey::Buffer(buffer), id);
        }
        self.turn_claims.running = None;
        self.turn_claims.granted = None;
    }

    /// Turn ID ended: its buffers go to the turns queued for them.
    pub(crate) fn claims_end(&mut self, id: TurnId) {
        let handed = self.turn_claims.claims.release(id);
        self.turn_claims.handed.extend(handed.into_iter().map(|(buffer, turn)| (turn, buffer)));
        self.turn_claims.cycled.remove(&id);
        self.turn_claims.running = None;
        self.turn_claims.granted = None;
    }

    /// The running turn's claim on the buffer at INDEX ends now, before the
    /// turn does, handed to the turn queued first for it.
    pub(crate) fn claims_release_buffer(&mut self, index: usize) {
        let (Some(turn), Some(buffer)) = (self.turn_claims.running, self.claim_id(index)) else { return };
        if let Some(next) = self.turn_claims.claims.release_key(ClaimKey::Buffer(buffer), turn) {
            self.turn_claims.handed.push((next, ClaimKey::Buffer(buffer)));
        }
        if self.turn_claims.granted == Some(buffer) { self.turn_claims.granted = None; }
    }

    pub(crate) fn feature_slot(&self, name: Value) -> Option<usize> {
        self.sympos_bare(name).index_if(7)?.checked_sub(1)
    }

    pub(crate) fn feature_claimed(&self, slot: usize) -> bool {
        self.turn_claims.claims.holder(ClaimKey::Feature(slot)).is_some()
    }

    pub(crate) fn peer_loading(&self, slot: usize) -> bool {
        self.turn_claims.claims.holder(ClaimKey::Feature(slot)).is_some_and(|id| Some(id) != self.turn_claims.running)
    }

    /// Check before require looks for an early provide. The owner itself
    /// retains GNU's recursive-load handling.
    pub(crate) fn wait_for_feature(&mut self, slot: usize) -> Result<bool, Fault> {
        let Some(turn) = self.turn_claims.running else { return Ok(false) };
        if !self.turn_claims.cycled.remove(&turn) {
            if !self.peer_loading(slot) { return Ok(false); }
            if self.turn_blocks_at().is_some() {
                return Err(Fault::Error("Another turn is loading this feature".into()));
            }
            if self.turn_claims.enqueue(ClaimKey::Feature(slot), turn) { return Ok(true); }
        }
        let data = self.list_value(&[Value::reference(slot + 1, 7)]);
        Err(Fault::Signal(self.known_symbol(crate::known::Known::BufferLockCycle), data))
    }

    pub(crate) fn wait_for_file(&mut self, file: usize) -> Result<(), Fault> {
        let turn = self.turn_claims.running.filter(|_| self.turn_blocks_at().is_none())
            .ok_or_else(|| Fault::Error("Another turn is loading this file".into()))?;
        if self.turn_claims.enqueue(ClaimKey::File(file), turn) { return Ok(()); }
        Err(self.file_cycle(file))
    }

    fn file_cycle(&mut self, file: usize) -> Fault {
        let name = self.loader.files[file].to_string_lossy().into_owned();
        let Ok(value) = self.literal(&crate::Form::String(name.clone())) else { return Fault::Error(name) };
        let data = self.list_value(&[value]);
        Fault::Signal(self.known_symbol(crate::known::Known::BufferLockCycle), data)
    }

    /// Quit can be caught by a command which waits again. Withdraw it
    /// immediately and pass on any feature granted before the quit.
    fn abandon_claim(&mut self) {
        let Some(turn) = self.turn_claims.running else { return };
        self.turn_claims.claims.withdraw(turn);
        self.turn_claims.cycled.remove(&turn);
    }

    /// The first protected request opens a claim. Its last return or
    /// escape hands it on after the undo queue and file bindings close.
    pub(crate) fn feature_loading(&mut self, slot: usize, active: bool) {
        let Some(turn) = self.turn_claims.running else { return };
        self.loading_claim(ClaimKey::Feature(slot), turn, active);
    }

    pub(crate) fn loading_file(&self, path: &std::path::Path) -> Option<usize> {
        self.turn_claims.claims.loading_files().find_map(|(id, owner)| {
            (Some(owner) != self.turn_claims.running && self.loader.files[id] == path).then_some(id)
        })
    }

    pub(crate) fn file_loading(&mut self, file: usize, active: bool) {
        if let Some(turn) = self.turn_claims.running {
            self.loading_claim(ClaimKey::File(file), turn, active);
        }
    }

    fn loading_claim(&mut self, key: ClaimKey, turn: TurnId, active: bool) {
        if active {
            let granted = self.turn_claims.claims.grant(key, turn);
            debug_assert!(granted);
        } else if let Some(next) = self.turn_claims.claims.release_key(key, turn) {
            self.turn_claims.handed.push((next, key));
        }
    }

    /// The turn writing the buffer at INDEX, if any.
    pub(crate) fn claim_holder(&mut self, index: usize) -> Option<TurnId> {
        let buffer = self.claim_id(index)?;
        self.turn_claims.claims.holder(ClaimKey::Buffer(buffer))
    }

    /// The waiting turns handed a claim since the last look, each with it:
    /// the host resumes each with `Woke::Claimed`, in this order.
    pub fn take_handed_turns(&mut self) -> Vec<(TurnId, ClaimKey)> {
        std::mem::take(&mut self.turn_claims.handed)
    }

    pub(crate) fn claims_handed_pending(&self) -> bool {
        !self.turn_claims.handed.is_empty()
    }

    /// Writes into a buffer another turn held that went through, by site.
    pub(crate) fn claim_throughs(&self) -> Vec<(&'static str, u64)> {
        self.turn_claims.through.iter().map(|(&site, &n)| (site, n)).collect()
    }
}

/// A primitive's refused claim of BUFFER (`Fault::Claim`) as its step: park
/// on the buffer, then call TARGET with ARGS again, on the buffer WRITTEN.
pub(crate) fn park_for_claim(buffer: u64, written: u64, target: Value, args: &[Value]) -> Step {
    let mut saved = Vec::with_capacity(args.len() + 2);
    saved.push(Value::integer(i64::try_from(written).expect("a buffer id")).expect("a buffer id is a fixnum"));
    saved.push(target);
    saved.extend_from_slice(args);
    Step::Park { wait: Box::new(crate::quit::WaitRecord::claim(ClaimKey::Buffer(BufferId(buffer)))), then: claimed, saved }
}

/// A load claim retries in the existing loader activation. The last
/// register records a resolved file id, or nil for a feature claim.
pub(crate) fn park_for_load(key: ClaimKey, mut saved: Vec<Value>) -> Step {
    let file = match key {
        ClaimKey::File(file) => {
            let Some(id) = i64::try_from(file).ok().and_then(|n| Value::integer(n).ok()) else { unreachable!("file index fits a fixnum") };
            id
        }
        ClaimKey::Feature(_) => Value::NIL,
        ClaimKey::Buffer(_) => unreachable!("a loader waits for a feature or a file"),
    };
    saved.push(file);
    Step::Park { wait: Box::new(crate::quit::WaitRecord::claim(key)), then: load_ready, saved }
}

fn load_ready(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let file = saved.last().and_then(|v| v.integer_value()).and_then(|n| usize::try_from(n).ok());
    let vm = cx.vm_mut();
    if vm.poll_quit().is_err() {
        vm.abandon_claim();
        if let Some(id) = file {
            vm.file_loading(id, false);
        } else if let Some(slot) = vm.feature_slot(saved[0]) {
            vm.feature_loading(slot, false);
        }
        return Err(Fault::Escape);
    }
    if let Some(file) = file && vm.turn_claims.running.is_some_and(|id| vm.turn_claims.cycled.remove(&id)) {
        return Err(vm.file_cycle(file));
    }
    Ok(Step::RetryLoad)
}

/// The claim is the turn's, or a C-g quits it: the primitive runs again,
/// unless the buffer it wrote was killed while it waited. Then it signals,
/// as writing a killed buffer does: the retry never lands in another.
fn claimed(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    if cx.vm_mut().poll_quit().is_err() {
        cx.vm_mut().abandon_claim();
        return Err(Fault::Escape);
    }
    let written = saved[0].integer_value().and_then(|id| u64::try_from(id).ok());
    if !written.is_some_and(|id| cx.vm_mut().buffer_with_id_live(id)) {
        return Err(Fault::Error("Selecting deleted buffer".into()));
    }
    Ok(Step::Call { f: saved[1], args: saved[2..].to_vec(), then: crate::prim::prims::returned, saved: Vec::new() })
}

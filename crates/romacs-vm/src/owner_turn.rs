//! The turns a host parks at their waits (`park.rs`): each one's state taken
//! out of the VM, kept by its id until the host resumes it.
use std::os::fd::RawFd;
use crate::{Value, Vm, binding_exchange::ParkedBindings, command_loop::{CommandVariables, Store, stream::CommandKeys}, known::Known, loader::LoadActive,
    macro_record::MacroActive, mutator::{Mutator, MutatorRest}, quit::WaitRecord};

#[derive(Default)]
pub(super) struct Turns {
    /// Turns parked at a wait of their own, each resumed on its own when its
    /// wait ends (`park.rs`).
    pub(super) waiting: std::collections::BTreeMap<romacs_core::TurnId, ParkedTurn>,
    /// A minibuffer reader lending the evaluator to ready peers, never its input.
    pub(super) input_owner: Option<romacs_core::TurnId>,
    pub(super) spare: Vec<MutatorRest>,
    /// The buffer the running command runs for.
    pub(super) owner: Option<Value>,
    /// A host shares the quit signal (`Vm::share_quit_signal`).
    pub(super) publish_busy: bool,
    /// The host resumes command turns parked at their waits
    /// (`Vm::set_host_parking`).
    pub(super) host_parks: bool,
    /// Waiting command turns C-g was typed in the buffers of
    /// (`Vm::take_turn_quits`).
    pub(super) quits: Vec<romacs_core::TurnId>,
    /// The host ran this redisplay's Lisp as a turn (`Vm::run_redisplay_turn`):
    /// the frame's snapshot runs none.
    pub(super) redisplay_hosted: bool,
    /// The terminal closed under the running turn, which stops at its wait.
    closed: bool,
    /// The user's selection the running resumed turn's replaced
    /// (`turn_selection.rs`).
    pub(super) swapped: Option<crate::turn_selection::Swapped>,
    /// The running resumed turn's window went while it waited, and no
    /// other shows its buffer: its next quit look signals instead
    /// (`Vm::take_window_lost`).
    pub(super) window_lost: bool,
    /// Waits a host turn blocked on in place, by site (`Vm::turn_blocks`).
    blocks: std::collections::BTreeMap<&'static str, u64>,
    /// The same, by the turn that blocked, until it takes them
    /// (`Vm::take_turn_blocks`) or ends.
    by_turn: std::collections::BTreeMap<romacs_core::TurnId, std::collections::BTreeMap<&'static str, u64>>,
    /// Waiting turns resumed after a fallback block saw them ready: how many,
    /// and the total and longest time from ready to resumed.
    buried: (u64, std::time::Duration, std::time::Duration),
    /// The document questions turns' waits park on (prim/leaf/document.rs),
    /// given up with the VM.
    pub(super) documents: crate::document_host::Waits,
}

impl Turns {
    /// Every parked turn.
    pub(super) fn all(&self) -> impl Iterator<Item = &ParkedTurn> {
        self.waiting.values()
    }

    pub(super) fn all_mut(&mut self) -> impl Iterator<Item = &mut ParkedTurn> {
        self.waiting.values_mut()
    }

    pub(super) fn none_parked(&self) -> bool {
        self.waiting.is_empty()
    }
}

/// An ordinary process wait pumps every channel. JUST-THIS-ONE
/// reserves the named channel without admitting any other output.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ProcessPoll {
    All(Option<RawFd>),
    Only(RawFd),
}

impl ProcessPoll {
    fn reserved(self) -> Option<RawFd> {
        match self {
            Self::All(fd) => fd,
            Self::Only(fd) => Some(fd),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitSite {
    Block(&'static str),
    Prompt,
}

impl WaitRecord {
    /// Resume the same command read immediately after its ready peers.
    pub(crate) fn prompt() -> Self {
        Self { site: WaitSite::Prompt,
            ..Self::child(Vec::new(), Some(std::time::Duration::ZERO), crate::quit::Quit::Never, false) }
    }

    /// Index only the peer copy. The host and the continuation keep
    /// poll order so that every event still goes to its descriptor.
    fn for_peers(&self) -> Self {
        let mut copy = self.clone();
        if matches!(copy.processes, Some(ProcessPoll::All(None))) { copy.fds.sort_unstable(); }
        copy
    }

    fn ready_at(&self, now: std::time::Instant) -> Option<std::time::Instant> {
        if let Some(end) = self.deadline.filter(|&end| end <= now) { return Some(end); }
        crate::subprocess::poll_now(&self.fds).is_ok_and(|events| events.iter().any(|&event| event != 0)).then_some(now)
    }

    pub(crate) fn selecting(mut self, named: Option<RawFd>, just_this: bool) -> Self {
        self.processes = if just_this { named.map(ProcessPoll::Only) } else { Some(ProcessPoll::All(named)) };
        self
    }
}

pub(super) struct ParkedTurn {
    pub(super) mutator: Mutator,
    pub(super) rest: MutatorRest,
    bindings: ParkedBindings,
    loader: LoadActive,
    pub(super) queues: Option<Box<crate::autoload::parked::ParkedQueues>>,
    macros: MacroActive,
    input: CommandKeys,
    typing: Vec<crate::typing::Active>,
    command_variables: CommandVariables,
    owner: Option<Value>,
    current: Value,
    quit_flag: Value,
    /// Physical presses routed to this turn before its one host wake.
    pub(super) quit_presses: u8,
    wait: Option<WaitRecord>,
    /// Dynamic binding indices for filters and sentinels, including nested
    /// callbacks. The process objects stay rooted in the exchanged bindings.
    callbacks: Vec<usize>,
    /// A blocked drain or callback owes a status notification on resume.
    pub(super) deferred_status: bool,
    /// When a fallback block saw its wait ready, which it then stayed buried
    /// under until resumed (`Vm::watch_buried`).
    ready_at: Option<std::time::Instant>,
    /// A turn parked at a wait (`park.rs`): the quit signal's busy state it
    /// ran in, which the host's own replaces until it resumes.
    pub(super) busy: Option<crate::quit::BusyState>,
    /// The window and frame it was selected in when it parked, its own again
    /// when it resumes (`turn_selection.rs`).
    pub(super) selection: Option<crate::turn_selection::Selection>,
    /// The deadline of the call it runs for, taken away while it is parked
    /// (`call_deadline::suspend`).
    pub(super) call_deadline: Option<crate::host::call_deadline::Suspended>,
}

impl Vm {
    /// The running turn's state taken out of the VM, a fresh pair in its
    /// place: mutator and rest, bindings, loader, macro, typing, keys and
    /// command context.
    pub(super) fn take_turn(&mut self, bindings: ParkedBindings, current: Value, command_variables: CommandVariables, wait: Option<&WaitRecord>) -> ParkedTurn {
        let mut next = Mutator::new();
        next.process_signals = false;
        next.current_stream = self.mutator.current_stream;
        self.mutator.backtrace.hand_off_tokens(&mut next.backtrace);
        let nested = self.owner_turns.spare.pop().unwrap_or_default();
        let mut input = CommandKeys::default();
        self.store_stream(Store::Park(&mut input, self.owner_turns.owner.and(self.running_turn())));
        ParkedTurn {
            callbacks: self.parked_callbacks(),
            queues: self.parked_queues(),
            mutator: std::mem::replace(&mut self.mutator, next),
            rest: std::mem::replace(&mut self.mutator_rest, nested),
            bindings, input,
            loader: self.loader.take_active(),
            macros: self.macro_record.take_active(),
            typing: self.typing.park_active(),
            command_variables,
            owner: self.owner_turns.owner.take(),
            current,
            quit_presses: 0,
            quit_flag: self.var(self.known_captured(Known::QuitFlag)),
            wait: wait.map(WaitRecord::for_peers),
            deferred_status: false,
            ready_at: None,
            busy: None,
            selection: self.selection_now(),
            call_deadline: None,
        }
    }

    fn parked_callbacks(&self) -> Vec<usize> {
        let Some(slot) = self.known_slot_peek(Known::RomacsFiltering) else { return Vec::new() };
        // HOST(dynamic:saved): only positions of exchanged callback bindings.
        self.mutator.dynamic.iter().enumerate().filter_map(|(i, binding)| (binding.0 == slot).then_some(i)).collect()
    }

    /// A fresh turn's command context: no quit, no command, no match data.
    pub(super) fn fresh_turn_context(&mut self) {
        self.set_var(self.known_captured(Known::QuitFlag), Value::NIL);
        let zero = Value::integer(0).unwrap_or(Value::NIL);
        let reset = self.restore_turn_command_variables([Value::NIL, Value::NIL, zero, Value::NIL, Value::NIL, Value::NIL, Value::NIL, Value::NIL, Value::NIL]);
        debug_assert!(reset.is_ok(), "a fresh turn's command context accepts its defaults");
        let slot = self.slot("#:vm2-match-buffer");
        self.set_var(slot, Value::NIL);
    }

    /// PARKED's state back in the VM, the pair it replaces among the spares
    /// (`take_turn`).
    pub(super) fn put_turn(&mut self, id: romacs_core::TurnId, mut parked: ParkedTurn) {
        if parked.deferred_status { self.subprocesses.tick += 1; }
        self.mutator.backtrace.hand_off_tokens(&mut parked.mutator.backtrace);
        self.mutator = parked.mutator;
        let rest = std::mem::replace(&mut self.mutator_rest, parked.rest);
        self.owner_turns.spare.push(rest);
        self.loader.restore_active(parked.loader);
        self.macro_record.restore_active(parked.macros);
        self.store_stream(Store::Resume(&mut parked.input, id));
        self.typing.restore_active(parked.typing);
        self.owner_turns.owner = parked.owner;
        self.set_var(self.known_captured(Known::QuitFlag), parked.quit_flag);
        if let Some(queues) = parked.queues { self.resume_queues(&queues); }
        assert!(self.restore_bindings(parked.bindings).is_ok(), "parked pair and bindings belong together");
        let restored = self.restore_turn_command_variables(parked.command_variables);
        debug_assert!(restored.is_ok(), "unwatched command cells accept the saved values");
    }

    pub(super) fn visit_turn_roots(&mut self, visit: &mut impl FnMut(&mut Value)) {
        if let Some(owner) = &mut self.owner_turns.owner { visit(owner); }
        for turn in self.owner_turns.all_mut() { turn.visit_roots(visit); }
    }

    pub(crate) fn buffer_current_in_parked_turn(&self, buffer: Value) -> bool {
        self.owner_turns.all().any(|turn| turn.current == buffer)
    }

    pub(crate) fn previous_command(&self) -> Option<&CommandKeys> {
        if self.owner_turns.owner.is_some() { return None; }
        let id = self.streams().pending_command(self.stream())?;
        self.owner_turns.waiting.get(&id).map(|turn| &turn.input)
    }

    pub(crate) fn note_command_owner(&mut self, buffer: Value) {
        // A minibuffer command runs inside its caller's command extent.
        if self.owner_turns.owner.is_none() {
            self.owner_turns.owner = Some(buffer);
            if self.owner_turns.publish_busy {
                self.mutator.quit.command_owner(self.busy_buffer_id(buffer), self.selected_root_id());
            }
        }
    }

    pub(super) fn clear_command_owner(&mut self) {
        self.owner_turns.owner = None;
        if self.owner_turns.publish_busy { self.mutator.quit.command_owner(None, 0); }
    }

    /// The command turn waiting at a park (`park.rs`) whose buffer BUFFER is.
    pub(crate) fn waiting_turn_of(&self, buffer: Value) -> Option<romacs_core::TurnId> {
        self.owner_turns.waiting.iter().find(|(_, turn)| turn.owner == Some(buffer)).map(|(&id, _)| id)
    }

    /// The same target for a queued quit and one arriving during a resume.
    pub(super) fn waiting_quit_target(&mut self, buffer: Value) -> Option<romacs_core::TurnId> {
        buffer.index(0).ok().and_then(|index| index.checked_sub(1))
            .and_then(|index| self.claim_holder(index))
            .filter(|holder| self.owner_turns.waiting.contains_key(holder))
            .or_else(|| self.waiting_turn_of(buffer))
    }

    /// C-g in BUFFER, a waiting command turn's (LAST its key): the host
    /// resumes with `Woke::Quit` (`Vm::take_turn_quits`) the turn writing
    /// it, else the first waiting for it. The keys queued behind it run
    /// after, as GNU's `cmd_error' leaves type-ahead alone (keyboard.c).
    pub(crate) fn route_waiting_quit(&mut self, buffer: Value, last: Value) -> bool {
        if self.parked_prompt().is_some() || last.integer_value() != Some(crate::QUIT_CHAR) { return false; }
        let Some(id) = self.waiting_quit_target(buffer) else { return false };
        let Some(turn) = self.owner_turns.waiting.get_mut(&id) else { return false };
        if turn.quit_presses == 0 { self.owner_turns.quits.push(id); }
        turn.quit_presses = turn.quit_presses.saturating_add(1);
        true
    }

    pub(crate) fn session_stopping_at_wait(&self) -> bool {
        (self.owner_turns.closed || self.terminal_stopping())
            && !self.mutator.quit_unwinding && !self.aftermath_held()
    }

    /// Stop at a host wait even if the close event has not been admitted yet.
    pub(crate) fn stop_at_wait(&mut self) -> std::result::Result<(), crate::prim::Fault> {
        if !self.session_stopping_at_wait() { return Ok(()); }
        if self.terminal_stopping() { self.note_owner_terminal_closed(); }
        self.mutator.mark_quit();
        Err(crate::prim::Fault::Signal(self.intern("quit"), Value::NIL))
    }

    pub(crate) fn terminal_stopping(&self) -> bool { self.mutator.quit.terminal_closed() }

    pub(crate) fn note_owner_terminal_closed(&mut self) {
        self.owner_turns.closed = true;
        self.mutator.quit.note_turn_exit();
    }

    /// The GUI has reached the last window's ordinary close handler.
    pub fn acknowledge_terminal_close(&self) { self.mutator.quit.clear_turn_exit(); }

    pub(super) fn finish_turn_exit(&mut self) {
        if std::mem::take(&mut self.owner_turns.closed) { self.mutator.quit.clear_turn_exit(); }
    }

    /// A host turn blocks on a wait at SITE in place, where it could not
    /// park: a fallback block, which no other turn runs beside.
    pub(crate) fn count_turn_block(&mut self, site: &'static str) {
        if !self.owner_turns.host_parks { return; }
        *self.owner_turns.blocks.entry(site).or_default() += 1;
        if let Some(turn) = self.running_turn() {
            *self.owner_turns.by_turn.entry(turn).or_default().entry(site).or_default() += 1;
        }
    }

    /// The running turn's fallback blocks since it last took them, by site.
    pub(crate) fn take_turn_blocks(&mut self) -> Vec<(&'static str, u64)> {
        let Some(turn) = self.running_turn() else { return Vec::new() };
        self.owner_turns.by_turn.remove(&turn).map(|sites| sites.into_iter().collect()).unwrap_or_default()
    }

    /// Turn ID ended: its blocks no one took go.
    pub(crate) fn end_turn_blocks(&mut self, id: romacs_core::TurnId) {
        self.owner_turns.by_turn.remove(&id);
    }

    /// The turns parked now, each with the live buffer whose claim it waits
    /// for, if that is its wait.
    pub(crate) fn turn_waits(&self) -> Vec<(u64, Option<Value>)> {
        let buffers: Vec<Value> = self.buffer_order().into_iter()
            .filter(|&buffer| self.buffer_state(buffer).is_ok_and(|state| state.live)).collect();
        self.owner_turns.waiting.iter().map(|(id, turn)| {
            let buffer = turn.wait_claim().and_then(|key| {
                let romacs_core::ClaimKey::Buffer(wanted) = key else { return None };
                buffers.iter().copied().find(|&buffer| self.busy_buffer_id(buffer) == Some(wanted.0))
            });
            (id.0, buffer)
        }).collect()
    }

    /// The fallback blocks so far, by site.
    pub(crate) fn turn_blocks(&self) -> Vec<(&'static str, u64)> {
        self.owner_turns.blocks.iter().map(|(&site, &n)| (site, n)).collect()
    }

    /// What a fallback block also watches, to see waiting turns become ready
    /// beneath it: the descriptors and the nearest deadline of each not yet
    /// seen ready. A claim's wait ends only between turns.
    pub(crate) fn watch_buried(&self) -> (Vec<(std::os::fd::RawFd, i16)>, Option<std::time::Instant>) {
        let reader = self.reads.first_prompt_key();
        let unseen = self.owner_turns.all().filter(|turn| reader || turn.ready_at.is_none())
            .filter_map(|turn| turn.wait.as_ref().filter(|wait| wait.claim.is_none()));
        unseen.fold((Vec::new(), None), |(mut fds, deadline), wait| {
            fds.extend_from_slice(&wait.fds);
            (fds, deadline.into_iter().chain(wait.deadline).min())
        })
    }

    /// Stamp each waiting turn whose wait is ready now, unseen so far.
    pub(crate) fn see_buried_ready(&mut self) {
        let now = crate::host::monotonic();
        for turn in self.owner_turns.all_mut().filter(|turn| turn.ready_at.is_none()) {
            let Some(wait) = turn.wait.as_ref().filter(|wait| wait.claim.is_none()) else { continue };
            turn.ready_at = wait.ready_at(now);
        }
    }

    /// The prompt briefly out of the VM while a ready peer runs.
    pub fn parked_prompt(&self) -> Option<romacs_core::TurnId> {
        self.owner_turns.input_owner
    }

    /// A resumed peer cannot take the next key, even via a direct read-event.
    pub(crate) fn check_input_owner(&self) -> crate::Result<()> {
        if self.parked_prompt().is_some() { return Err("Another command owns the minibuffer".into()); }
        Ok(())
    }

    /// Readiness is level-triggered. Another reader may already have drained
    /// the descriptor whose first wake we retained for the burial metric.
    pub(crate) fn prompt_peer_ready(&self) -> bool {
        self.claims_handed_pending() || self.owner_turns.all().any(|turn| {
            turn.ready_at.is_some() && turn.wait.as_ref().is_some_and(|wait| wait.ready_at(crate::host::monotonic()).is_some())
        })
    }

    /// TURN resumes: the time a fallback block kept it buried, if one saw it ready.
    pub(super) fn record_buried(&mut self, turn: &ParkedTurn) {
        let Some(ready) = turn.ready_at else { return };
        let buried = crate::host::monotonic().saturating_duration_since(ready);
        let (count, total, longest) = &mut self.owner_turns.buried;
        *count += 1;
        *total += buried;
        *longest = (*longest).max(buried);
    }

    /// Whether a parked turn reserves FD (`ProcessPoll::reserved`), so its
    /// output wakes the named waiters instead of going to an idle poll.
    pub(crate) fn held_by_parked_turn(&self, fd: std::os::fd::RawFd) -> bool {
        self.owner_turns.all().any(|turn| turn.process_poll().and_then(ProcessPoll::reserved) == Some(fd))
    }

    /// Waiting turns kept buried by a fallback block: how many, and the
    /// total and longest time from ready to resumed.
    pub(crate) fn turns_buried(&self) -> (u64, std::time::Duration, std::time::Duration) {
        self.owner_turns.buried
    }
}

impl ParkedTurn {
    pub(super) fn dispatching(&self, process: Value) -> bool {
        // HOST(dynamic:saved): park_bindings saved each callback's process.
        self.callbacks.iter().any(|&i| self.mutator.dynamic[i].1 == process)
    }

    /// The idle pass must not run a waiting command's callback outside
    /// its dynamic extent. An unnamed wait owns only inputs it polled,
    /// never a process started later by a peer.
    pub(super) fn reads_channel(&self, fd: RawFd) -> bool {
        let Some(wait) = &self.wait else { return false };
        match wait.processes {
            Some(ProcessPoll::All(None)) => wait.fds.binary_search_by_key(&fd, |&(channel, _)| channel).is_ok(),
            named => named.and_then(ProcessPoll::reserved) == Some(fd),
        }
    }

    fn process_poll(&self) -> Option<ProcessPoll> {
        self.wait.as_ref()?.processes
    }

    pub(super) fn pumps_output(&self, channel: Option<RawFd>) -> bool {
        match self.process_poll() {
            Some(ProcessPoll::All(_)) => true,
            Some(ProcessPoll::Only(fd)) => channel == Some(fd),
            None => false,
        }
    }

    /// The buffer its command runs for, if a command's.
    pub(super) fn owner(&self) -> Option<Value> {
        self.owner
    }

    /// The buffer whose claim it waits for, if it parked on one.
    pub(super) fn wait_claim(&self) -> Option<romacs_core::ClaimKey> {
        self.wait.as_ref().and_then(|wait| wait.claim)
    }

    fn visit_roots(&mut self, visit: &mut impl FnMut(&mut Value)) {
        self.input.visit_values(visit);
        self.command_variables.iter_mut().for_each(&mut *visit);
        visit(&mut self.current);
        visit(&mut self.quit_flag);
        if let Some(queues) = &mut self.queues { queues.visit_roots(visit); }
        if let Some(owner) = &mut self.owner { visit(owner); }
        let mutator = &mut self.mutator;
        visit(&mut mutator.command_point.1);
        mutator.external_roots.iter_mut().for_each(&mut *visit);
        mutator.parked_bases.iter_mut().flatten().for_each(&mut *visit);
        // HOST(dynamic:saved): parked bindings are traced as the active ones are
        for (slot, value, owner, _) in &mut mutator.dynamic {
            visit(value);
            visit(owner);
            visit(&mut Value::reference(*slot + 1, 7));
        }
        if let Some(escape) = &mut mutator.propagated_escape { escape.visit_values(visit); }
        for handler in &mut mutator.signal_handlers { handler.visit_values(visit); }
        mutator.backtrace.visit_values(visit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_assigned_owner_id_leaves_the_buffer_clean() {
        let mut vm = Vm::new();
        let buffer = vm.create_named_buffer("owner-read", false).unwrap();
        let id = vm.assign_busy_buffer_id(buffer).unwrap();
        let index = buffer.index(0).unwrap() - 1;
        vm.objects.forget_store(index);
        assert!(!vm.objects.stored_into(index));
        assert_eq!(vm.busy_buffer_id(buffer), Some(id));
        assert!(!vm.objects.stored_into(index));
    }
}

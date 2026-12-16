//! What prims/process_wait.rs reads of the VM by slot: the variables and
//! symbols of its `WAIT_NAMES', and a process's bytes read.
use super::*;
use crate::subprocess::Slot;
use std::os::fd::AsRawFd;

impl Leaf<'_> {
    /// Do not reenter another turn's parked callback from the idle loop.
    /// The callback's own nested reads run after it has left the wait set.
    fn callback_holder(&self, proc: Value) -> Option<romacs_core::TurnId> {
        self.vm.owner_turns.waiting.iter().find_map(|(&id, turn)| turn.dispatching(proc).then_some(id))
    }

    /// Incidental reads also leave the default filter's bytes in the pipe
    /// while a turn holds the destination without pumping that channel.
    pub(super) fn output_holder(&mut self, proc: Value, idle: bool) -> Option<romacs_core::TurnId> {
        if self.vm.owner_turns.waiting.is_empty() { return None; }
        let channel = self.process_read_fd(proc);
        for (&id, turn) in &self.vm.owner_turns.waiting {
            if turn.dispatching(proc) || (idle && channel.is_some_and(|fd| turn.reads_channel(fd))) {
                return Some(id);
            }
        }
        let filter = self.known_symbol(crate::Known::InternalDefaultProcessFilter);
        let process = self.process(proc).ok()?;
        if process.get(Slot::Filter) != filter { return None; }
        let buffer = process.get(Slot::Buffer);
        let holder = self.vm.claim_holder(buffer.index(0).ok()?.checked_sub(1)?)?;
        (!self.vm.owner_turns.waiting.get(&holder)?.pumps_output(channel)).then_some(holder)
    }

    /// GNU p->tick = ++process_tick.
    pub(crate) fn process_tick(&mut self, proc: Value) {
        self.vm.subprocesses.tick += 1;
        let tick = self.vm.subprocesses.tick;
        self.process_mut(proc).tick = tick;
    }
    /// status_notify's per-process test: true, and acknowledged, when PROC's
    /// tick moved.
    pub(crate) fn process_changed(&mut self, proc: Value, reader: Value) -> bool {
        let p = self.process_mut(proc);
        if p.tick == p.update_tick || (reader != Value::NIL && self.defer_notification(proc, reader)) {
            return false;
        }
        let p = self.process_mut(proc);
        p.update_tick = p.tick;
        true
    }
    pub(crate) fn process_ticks_pending(&self) -> bool {
        self.vm.subprocesses.tick != self.vm.subprocesses.update_tick
    }
    pub(crate) fn process_ticks_acknowledge(&mut self) {
        self.vm.subprocesses.update_tick = self.vm.subprocesses.tick;
    }
    /// Make the global tick pending again, no process's own tick moved.
    pub(crate) fn process_ticks_raise(&mut self) {
        self.vm.subprocesses.tick += 1;
    }

    /// Reaping can close the only descriptor that would wake a select.
    /// Count that wake and leave notification to the next round.
    pub(crate) fn reaped_status(&mut self) -> bool {
        let tick = self.vm.subprocesses.tick;
        self.reap_children();
        if self.vm.subprocesses.tick == tick { return false; }
        self.vm.subprocesses.activity += 1;
        true
    }

    /// The status pass drains the pipe before calling the sentinel.
    /// Keep both pending without making idle polls wake on the same tick.
    /// An explicit reader may drain its own process even into a claimed
    /// buffer, but its sentinel must still follow a parked filter.
    pub(crate) fn defer_notification(&mut self, proc: Value, reader: Value) -> bool {
        let id = if reader == proc { self.callback_holder(proc) } else { self.output_holder(proc, self.vm.process_turn()) };
        let Some(holder) = id.and_then(|id| self.vm.owner_turns.waiting.get_mut(&id)) else { return false };
        holder.deferred_status = true;
        true
    }

    /// Output held in the pipe cannot delay another process's sentinel.
    pub(crate) fn process_input_pending(&mut self) -> std::result::Result<bool, Fault> {
        let mut fds = Vec::new();
        for proc in self.process_values() {
            if self.output_holder(proc, self.vm.process_turn()).is_some() { continue; }
            let Some(channel) = self.channel_mut(proc).filter(|c| c.reading) else { continue };
            if channel.tls.as_deref_mut().is_some_and(|s| s.active && s.plaintext_pending()) {
                return Ok(true);
            }
            if let Some(fd) = &channel.infd { fds.push((fd.as_raw_fd(), libc::POLLIN)); }
        }
        let revents = crate::subprocess::poll_now(&fds).map_err(|e| self.file_errno("Failed select", &e))?;
        Ok(revents.iter().any(|&r| r != 0))
    }

    /// The value of the wait's variable K (prims/process_wait.rs), nil
    /// while void.
    pub(crate) fn wait_value(&mut self, k: crate::Known) -> std::result::Result<Value, Fault> {
        let value = self.vm.variable_value(self.vm.known_captured(k)).map_err(Fault::Error)?;
        Ok(if value == Value::UNBOUND { Value::NIL } else { value })
    }
    /// The wait's symbol K (prims/process_wait.rs).
    pub(crate) fn wait_symbol(&self, k: crate::Known) -> Value {
        Value::reference(self.vm.known_captured(k) + 1, 7)
    }
    /// A named wait that parks may share PROC's output wake. A wait
    /// that blocks in place leaves it to the parked turns.
    pub(crate) fn parked_process_fd(&self, proc: Value) -> Option<std::os::fd::RawFd> {
        let fd = self.process_read_fd(proc)?;
        (self.vm.may_park() && self.vm.turn_blocks_at().is_none()).then_some(fd)
    }
    /// PROC's `nbytes-read'.
    pub(crate) fn process_nbytes(&self, proc: Value) -> std::result::Result<i64, Fault> {
        Ok(i64::try_from(self.process(proc)?.nbytes_read).unwrap_or(i64::MAX))
    }
}

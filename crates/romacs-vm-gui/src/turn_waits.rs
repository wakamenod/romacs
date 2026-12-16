//! Command turns parked at their waits (`Vm::run_command_turn`): the host
//! keeps what each waits on, waits on them with its own input, and resumes
//! whichever is ready, in any order.
use std::collections::BTreeMap;
use std::os::fd::RawFd;
use std::time::Instant;

use romacs_core::{ClaimKey, TurnId, Wait, Woke};

#[derive(Default)]
pub struct TurnWaits {
    next: u64,
    waits: BTreeMap<TurnId, Wait>,
    /// The waiting turns that are not commands (timers): resumed as Lisp
    /// turns, with no command's end.
    lisp: std::collections::BTreeSet<TurnId>,
}

impl TurnWaits {
    /// Finish the ready pass with the prompt. Its reader may block waiting
    /// for the next key, so all peers already due must have run first.
    pub fn take_turns(&mut self, vm: &mut romacs_vm::Vm, now: Instant) -> Vec<(TurnId, Woke)> {
        let mut ready = self.take_ready(now, &vm.take_turn_quits(), &vm.take_handed_turns());
        if let Some(reader) = vm.parked_prompt()
            && let Some(at) = ready.iter().position(|&(id, _)| id == reader) {
            ready[at..].rotate_left(1);
        }
        ready
    }

    /// A fresh id for the next command's turn.
    pub fn next_id(&mut self) -> TurnId {
        self.next += 1;
        TurnId(self.next)
    }

    /// Turn ID parked at WAIT.
    pub fn park(&mut self, id: TurnId, wait: Wait) {
        self.waits.insert(id, wait);
    }

    /// Turn ID, not a command, parked at WAIT.
    pub fn park_lisp(&mut self, id: TurnId, wait: Wait) {
        self.lisp.insert(id);
        self.park(id, wait);
    }

    /// Whether ID, taken out ready, is a Lisp turn rather than a command.
    pub fn take_lisp(&mut self, id: TurnId) -> bool {
        self.lisp.remove(&id)
    }

    pub fn is_empty(&self) -> bool {
        self.waits.is_empty()
    }

    /// One poll entry per descriptor, even when several commands wait
    /// on the same process. Each must see the same sample before any reads.
    pub fn fds(&self) -> Vec<(RawFd, i16)> {
        let mut masks = BTreeMap::new();
        for wait in self.waits.values() {
            if let Wait::Poll { fds, .. } = wait {
                for &(fd, mask) in fds { *masks.entry(fd).or_default() |= mask; }
            }
        }
        masks.into_iter().collect()
    }

    fn poll(&self) -> BTreeMap<RawFd, i16> {
        let fds = self.fds();
        if fds.is_empty() { return BTreeMap::new(); }
        let events = romacs_vm::poll_now(&fds).unwrap_or_else(|_| vec![libc::POLLERR; fds.len()]);
        fds.into_iter().map(|(fd, _)| fd).zip(events).collect()
    }

    /// The earliest deadline among the waits.
    pub fn deadline(&self) -> Option<Instant> {
        self.waits.values().filter_map(|wait| match wait {
            Wait::Poll { deadline, .. } => *deadline,
            Wait::Claim(_) => None,
        }).min()
    }

    /// The turns ready at NOW, taken out with what woke each: QUITS (C-g
    /// in their buffers) first, then those HANDED the resource they wait for,
    /// in that order, then each whose descriptors have events or whose
    /// deadline has passed. A handed turn waiting on no such claim is a
    /// stale handoff, and ignored.
    pub fn take_ready(&mut self, now: Instant, quits: &[TurnId], handed: &[(TurnId, ClaimKey)]) -> Vec<(TurnId, Woke)> {
        let claimed = handed.iter().filter(|(id, buffer)| self.waits.get(id) == Some(&Wait::Claim(*buffer)))
            .map(|&(id, buffer)| (id, Woke::Claimed(buffer)));
        let quit = self.waits.keys().filter(|id| quits.contains(id)).map(|&id| (id, Woke::Quit));
        let mut ready: Vec<(TurnId, Woke)> = quit.collect();
        ready.extend(claimed.filter(|(id, _)| !quits.contains(id)));
        let sample = self.poll();
        ready.extend(self.waits.iter().filter_map(|(&id, wait)| {
            if quits.contains(&id) { return None; }
            let Wait::Poll { fds, deadline } = wait else { return None };
            let always = libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;
            let events: Vec<_> = fds.iter().map(|(fd, mask)| sample[fd] & (mask | always)).collect();
            (events.iter().any(|&event| event != 0) || deadline.is_some_and(|deadline| deadline <= now))
                .then_some((id, Woke::Polled(events)))
        }));
        for (id, _) in &ready { self.waits.remove(id); }
        ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn shared_process_readiness_reaches_each_turn_in_its_own_descriptor_order() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;
        let (reader, mut writer) = UnixStream::pair().unwrap();
        let fd = reader.as_raw_fd();
        let mut waits = TurnWaits::default();
        let (a, b) = (waits.next_id(), waits.next_id());
        let read = (fd, libc::POLLIN);
        let write = (fd, libc::POLLOUT);
        waits.park(a, Wait::Poll { fds: vec![read], deadline: None });
        waits.park(b, Wait::Poll { fds: vec![write, read], deadline: None });
        assert_eq!(waits.fds(), vec![(fd, libc::POLLIN | libc::POLLOUT)]);
        assert_eq!(waits.take_ready(Instant::now(), &[], &[]), vec![(b, Woke::Polled(vec![libc::POLLOUT, 0]))]);
        waits.park(b, Wait::Poll { fds: vec![write, read], deadline: None });
        writer.write_all(b"x").unwrap();
        assert_eq!(waits.take_ready(Instant::now(), &[], &[]), vec![
            (a, Woke::Polled(vec![libc::POLLIN])),
            (b, Woke::Polled(vec![libc::POLLOUT, libc::POLLIN])),
        ]);
    }

    #[test]
    fn a_claim_wakes_only_the_turn_waiting_for_that_buffer_in_handed_order() {
        let mut waits = TurnWaits::default();
        let now = Instant::now();
        let (a, b, c) = (waits.next_id(), waits.next_id(), waits.next_id());
        let (x, y) = (ClaimKey::Buffer(romacs_core::BufferId(7)), ClaimKey::Feature(7));
        waits.park(a, Wait::Poll { fds: Vec::new(), deadline: None });
        waits.park(b, Wait::Claim(x));
        waits.park(c, Wait::Claim(x));
        let handed = [(c, x), (b, ClaimKey::Buffer(romacs_core::BufferId(8))), (b, y), (a, x)];
        assert_eq!(waits.take_ready(now, &[], &handed), vec![(c, Woke::Claimed(x))],
            "a stale handoff and a poll's turn stay");
        assert_eq!(waits.take_ready(now, &[b], &[]), vec![(b, Woke::Quit)]);
        assert_eq!(waits.take_ready(now, &[a], &[]), vec![(a, Woke::Quit)]);
        assert!(waits.is_empty());
    }

    #[test]
    fn a_turn_is_ready_at_its_deadline_or_quit_and_taken_once() {
        let mut waits = TurnWaits::default();
        let now = Instant::now();
        let (a, b, c) = (waits.next_id(), waits.next_id(), waits.next_id());
        waits.park(a, Wait::Poll { fds: Vec::new(), deadline: Some(now) });
        waits.park(b, Wait::Poll { fds: Vec::new(), deadline: Some(now + Duration::from_mins(1)) });
        waits.park(c, Wait::Poll { fds: Vec::new(), deadline: None });
        assert_eq!(waits.deadline(), Some(now));
        assert_eq!(waits.take_ready(now, &[c], &[]), vec![(c, Woke::Quit), (a, Woke::Polled(Vec::new()))]);
        assert!(waits.take_ready(now, &[c], &[]).is_empty(), "each is taken once");
        assert_eq!(waits.take_ready(now + Duration::from_mins(1), &[], &[]), vec![(b, Woke::Polled(Vec::new()))]);
        assert!(waits.is_empty());
    }
}

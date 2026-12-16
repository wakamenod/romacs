//! An autoload undo queue rolls back only its own writes. GNU's straight-line
//! queue saves whole definitions and feature lists. Across a wait, keep the
//! definitions a peer replaced and carry its new features into the rollback.
use crate::{NameMap, NameSet, Value, Vm};

pub(crate) struct ParkedQueues {
    features: Value,
    definitions: NameMap<usize, (u64, Value)>,
    displaced: Vec<Value>,
    marks: Vec<usize>,
}

impl ParkedQueues {
    pub(crate) fn visit_roots(&mut self, visit: &mut impl FnMut(&mut Value)) {
        visit(&mut self.features);
        for (_, record) in self.definitions.values_mut() { visit(record); }
        for record in &mut self.displaced { visit(record); }
    }
}

impl Vm {
    /// After binding exchange each queue lives in the saved slot of its
    /// dynamic binding. Keep the oldest undo for each uninterrupted write.
    pub(crate) fn parked_queues(&self) -> Option<Box<ParkedQueues>> {
        if self.mutator_rest.walks.is_empty() { return None; }
        let mut definitions = NameMap::default();
        let mut displaced = Vec::new();
        let mut marks = Vec::new();
        for walk in &self.mutator_rest.walks {
            let Some(mark) = walk.queue_mark() else { continue };
            // HOST(dynamic:saved): the queue swapped out by park_bindings
            let mut queue = self.mutator.dynamic[mark].1;
            if queue == Value::TRUE { continue; }
            marks.push(mark);
            while let Ok((record, next)) = self.cons_pair(queue) {
                queue = next;
                let Ok((head, _)) = self.cons_pair(record) else { continue };
                let (sym, _) = self.undo_link(head);
                if sym == Value::NIL {
                    displaced.push(record);
                } else if let Some(slot) = sym.index_if(7).and_then(|i| i.checked_sub(1)) {
                    definitions.insert(slot, (self.slots[slot].version, record));
                }
            }
        }
        if marks.is_empty() { return None; }
        let features = self.var(self.names["features"]);
        Some(Box::new(ParkedQueues { features, definitions, displaced, marks }))
    }

    /// The ordinary record is (symbol . old). A load replacing a parked
    /// definition also links its undo to the record that installed it.
    pub(super) fn definition_record(&mut self, slot: usize, old: Value) -> Value {
        let symbol = Value::reference(slot + 1, 7);
        let previous = self.owner_turns.all().find_map(|turn| {
            let &(version, record) = turn.queues.as_ref()?.definitions.get(&slot)?;
            (version == self.slots[slot].version).then_some(record)
        });
        let head = previous.map_or(symbol, |record| self.alloc_cons(symbol, record));
        self.alloc_cons(head, old)
    }

    fn undo_link(&self, head: Value) -> (Value, Value) {
        self.cons_pair_if(head).unwrap_or((head, Value::NIL))
    }

    /// A displaced record has nil in place of its symbol. Mark it t if
    /// its own load failed, so a later rollback skips that definition.
    fn mark_undo(&mut self, record: Value, state: Value, previous: Value) {
        if let Some(index) = record.index_if(3) {
            let link = self.alloc_cons(state, previous);
            self.conses.set_car(index, link);
        }
    }

    /// Mark the whole level before undoing any write. A more recent
    /// definition can link back through a failed peer to our own first one.
    pub(super) fn fail_displaced(&mut self, mut tail: Value) {
        for _ in 0..self.list_limit() {
            let Some((record, next)) = self.cons_pair_if(tail) else { break };
            tail = next;
            if let Some((head, _)) = self.cons_pair_if(record)
                && let Some((Value::NIL, previous)) = self.cons_pair_if(head) {
                self.mark_undo(record, Value::TRUE, previous);
            }
        }
    }

    pub(super) fn undo_definition(&mut self, head: Value, mut old: Value) -> Option<(usize, Value)> {
        let (symbol, mut previous) = self.undo_link(head);
        let slot = symbol.index_if(7)?.checked_sub(1)?;
        while let Some((prior, original)) = self.cons_pair_if(previous) {
            let (state, next) = self.undo_link(prior);
            if state != Value::TRUE {
                self.restore_owner(slot, previous, next);
                break;
            }
            old = original;
            previous = next;
        }
        Some((slot, old))
    }

    /// The caller is about to republish this predecessor. Only that exact
    /// record regains ownership, even if a peer installed an equal value.
    fn restore_owner(&mut self, slot: usize, record: Value, previous: Value) {
        let version = self.slots[slot].version + 1;
        let mut revive = false;
        for parked in self.owner_turns.all_mut().filter_map(|turn| turn.queues.as_mut()) {
            if let Some((stamp, saved)) = parked.definitions.get_mut(&slot)
                && *saved == record {
                *stamp = version;
                return;
            }
            if parked.displaced.contains(&record) {
                parked.definitions.insert(slot, (version, record));
                revive = true;
                break;
            }
        }
        if revive { self.mark_undo(record, Value::reference(slot + 1, 7), previous); }
    }

    pub(crate) fn resume_queues(&mut self, parked: &ParkedQueues) {
        let now = self.var(self.names["features"]);
        let peers: NameSet<_> = parked.definitions.iter().filter_map(|(&slot, &(v, _))| {
            (self.slots[slot].version != v).then_some(slot)
        }).collect();
        if peers.is_empty() && now == parked.features { return; }
        for &mark in &parked.marks {
            // HOST(dynamic:saved): edit only the private queue of this parked load
            let queue = self.mutator.dynamic[mark].1;
            let updated = self.rebase_queue(queue, &peers, parked.features, now);
            // HOST(dynamic:saved): restore_bindings installs this adjusted queue
            self.mutator.dynamic[mark].1 = updated;
        }
    }

    fn rebase_queue(&mut self, mut queue: Value, peers: &NameSet<usize>, before: Value, now: Value) -> Value {
        let mut records = Vec::new();
        let mut features = None;
        while let Ok((record, next)) = self.cons_pair(queue) {
            queue = next;
            let Ok((head, old)) = self.cons_pair(record) else { continue };
            if head.integer_value() == Some(0) {
                features = Some((head, old));
                continue;
            }
            let (sym, prev) = self.undo_link(head);
            if sym.index_if(7).and_then(|i| i.checked_sub(1)).is_some_and(|i| peers.contains(&i)) {
                self.mark_undo(record, Value::NIL, prev);
            }
            records.push(record);
        }
        if let Some((head, old)) = features {
            let adjusted = self.rollback_features(before, now, old);
            records.push(self.alloc_cons(head, adjusted));
        }
        debug_assert!(!records.is_empty());
        self.list_value(&records)
    }

    fn rollback_features(&mut self, before: Value, mut now: Value, old: Value) -> Value {
        if before == now { return old; }
        // A provide prepends one cons. Reuse the pre-load tail exactly,
        // visiting only features added during this wait.
        let current = now;
        let mut added = Vec::new();
        while now != before && added.len() < self.list_limit() {
            let Ok((feature, rest)) = self.cons_pair(now) else { break };
            added.push(feature);
            now = rest;
        }
        if now == before {
            return added.into_iter().rev().fold(old, |tail, item| self.alloc_cons(item, tail));
        }
        // A peer removed a feature or rolled back its own require.
        // Preserve the peer's additions and removals even when the shared
        // tail was rebuilt. No collection occurs while comparing identities.
        let (Ok(before), Ok(current_list), Ok(old)) =
            (self.list_values(before), self.list_values(current), self.list_values(old)) else { return current };
        let prior: NameSet<_> = before.iter().map(|symbol| symbol.0).collect();
        let kept: NameSet<_> = current_list.iter().map(|symbol| symbol.0).collect();
        let mut features: Vec<_> = current_list.into_iter().filter(|symbol| !prior.contains(&symbol.0)).collect();
        features.extend(old.into_iter().filter(|symbol| kept.contains(&symbol.0)));
        self.list_value(&features)
    }
}

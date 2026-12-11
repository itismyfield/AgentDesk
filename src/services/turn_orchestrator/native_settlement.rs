mod phase;
mod retention;
#[cfg(test)]
mod settlement_tests;

use std::collections::BTreeMap;

pub use phase::{
    AttemptPhase, Barrier, Command, Control, Disposition, Frame, Outcome, Receipt, ReceiptKind,
    Refusal, SourceHandle, SourceId,
};
pub use retention::{Budget, Provenance};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AttemptId {
    pub namespace: String,
    pub key: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub input: u64,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub ticket: Ticket,
    pub phase: AttemptPhase,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettlementEvent {
    Plan {
        attempt: AttemptId,
        ticket: Ticket,
        frame: Frame,
    },
    Attempt {
        attempt: AttemptId,
        command: Command,
    },
    CloseSource {
        ordinal: u64,
    },
}

type RowKey = (SourceId, ReceiptKind, u64);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct State {
    revision: u64,
    attempts: BTreeMap<AttemptId, Attempt>,
    rows: BTreeMap<RowKey, AttemptId>,
    floor: retention::Floor,
}

#[derive(Debug)]
pub struct ChannelSettlement {
    channel: u64,
    epoch: u64,
    budget: Budget,
    committed: State,
    pending: Option<State>,
}

impl ChannelSettlement {
    pub fn new(channel: u64, epoch: u64, budget: Budget) -> Self {
        Self {
            channel,
            epoch,
            budget,
            committed: State::default(),
            pending: None,
        }
    }

    pub fn revision(&self) -> u64 {
        self.committed.revision
    }

    pub fn attempt(&self, id: &AttemptId) -> Option<&Attempt> {
        self.committed.attempts.get(id)
    }

    pub fn apply(&mut self, epoch: u64, event: SettlementEvent) -> Result<Option<u64>, Refusal> {
        if self.pending.is_some() {
            return Err(Refusal::CommitPending);
        }
        if epoch != self.epoch {
            return Err(Refusal::StaleEpoch);
        }
        let mut next = self.committed.clone();
        let changed = match event {
            SettlementEvent::Plan {
                attempt,
                ticket,
                frame,
            } => self.plan(&mut next, attempt, ticket, frame)?,
            SettlementEvent::Attempt { attempt, command } => {
                self.transition(&mut next, attempt, &command)?
            }
            SettlementEvent::CloseSource { ordinal } => next.floor.close(ordinal),
        };
        if !changed {
            return Ok(None);
        }
        next.revision += 1;
        self.budget.prune(&mut next);
        let revision = next.revision;
        self.pending = Some(next);
        Ok(Some(revision))
    }

    pub fn commit_ack(&mut self, revision: u64) -> bool {
        match self.pending.take() {
            Some(next) if next.revision == revision => {
                self.committed = next;
                true
            }
            other => {
                self.pending = other;
                false
            }
        }
    }

    pub fn commit_failed(&mut self, revision: u64) -> bool {
        let matches = self
            .pending
            .as_ref()
            .is_some_and(|next| next.revision == revision);
        if matches {
            self.pending = None;
        }
        matches
    }

    pub fn input_not_sent(&self, input: u64) -> bool {
        let siblings: Vec<&AttemptPhase> = self
            .committed
            .attempts
            .values()
            .filter(|attempt| attempt.ticket.input == input)
            .map(|attempt| &attempt.phase)
            .collect();
        siblings
            .iter()
            .any(|phase| matches!(phase, AttemptPhase::NotSent { .. }))
            && siblings.iter().all(|phase| {
                matches!(
                    phase,
                    AttemptPhase::NotSent { .. } | AttemptPhase::Abandoned { .. }
                )
            })
    }

    pub fn provenance(&self, source: &SourceId, kind: ReceiptKind, row: u64) -> Provenance {
        if let Some(owner) = self.committed.rows.get(&(source.clone(), kind, row)) {
            return Provenance::Attempt(owner.clone());
        }
        if self.committed.floor.covers_source(source) {
            Provenance::BelowFloor
        } else {
            Provenance::Unknown
        }
    }

    fn plan(
        &self,
        next: &mut State,
        attempt: AttemptId,
        ticket: Ticket,
        frame: Frame,
    ) -> Result<bool, Refusal> {
        let planned = Attempt {
            ticket,
            phase: AttemptPhase::Planned { frame },
        };
        if let Some(existing) = next.attempts.get(&attempt) {
            return if *existing == planned {
                Ok(false)
            } else {
                Err(Refusal::AttemptExists)
            };
        }
        if !self.budget.admits(next) {
            return Err(Refusal::AdmissionHeld);
        }
        next.attempts.insert(attempt, planned);
        Ok(true)
    }

    fn transition(
        &self,
        next: &mut State,
        id: AttemptId,
        command: &Command,
    ) -> Result<bool, Refusal> {
        let current = next
            .attempts
            .get(&id)
            .ok_or(Refusal::UnknownAttempt)?
            .phase
            .clone();
        match command {
            Command::BindSource(handle) => {
                if handle.owner != self.channel {
                    return Err(Refusal::ForeignSource);
                }
            }
            Command::RecordReceipt(receipt) => {
                let key = (receipt.source.clone(), receipt.kind, receipt.row);
                match next.rows.get(&key) {
                    Some(owner) if *owner == id => return Ok(false),
                    Some(owner) => return Err(Refusal::RowOwned(owner.key.clone())),
                    None => {}
                }
                if let Some(source) = current.source() {
                    let [start, end] = source.range;
                    if receipt.source != source.source
                        || receipt.generation != source.generation
                        || !(start..end).contains(&receipt.row)
                    {
                        return Err(Refusal::ForeignSource);
                    }
                }
                if let Some(rival) = rival(next, &id, &current, receipt) {
                    return Err(Refusal::Contested(rival.key.clone()));
                }
            }
            _ => {}
        }
        let Some(phase) = current.apply(command)? else {
            return Ok(false);
        };
        if let Command::BindSource(handle) = command {
            next.floor.register(&handle.source, handle.ordinal);
        }
        if let Command::RecordReceipt(receipt) = command {
            next.rows.insert(
                (receipt.source.clone(), receipt.kind, receipt.row),
                id.clone(),
            );
        }
        if let Some(attempt) = next.attempts.get_mut(&id) {
            attempt.phase = phase;
        }
        Ok(true)
    }
}

fn rival<'a>(
    state: &'a State,
    id: &AttemptId,
    current: &AttemptPhase,
    receipt: &Receipt,
) -> Option<&'a AttemptId> {
    let frame = current.frame()?;
    state.attempts.iter().find_map(|(other_id, other)| {
        let other_frame = other.phase.frame()?;
        let same_source = other
            .phase
            .source()
            .is_none_or(|source| source.source == receipt.source);
        (other_id != id
            && other.phase.unresolved()
            && other_frame.hash == frame.hash
            && other_frame.offset <= receipt.row
            && same_source)
            .then_some(other_id)
    })
}

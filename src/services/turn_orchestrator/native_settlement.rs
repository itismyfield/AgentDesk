mod evidence;
mod migration_evidence;
mod phase;
mod retention;
#[cfg(test)]
mod settlement_tests;
mod store;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use migration_evidence::{Attribution, LegacyEvidence};
pub use phase::{
    AttemptPhase, Barrier, Command, Control, Disposition, Frame, Outcome, Receipt, ReceiptKind,
    Receipts, Refusal, SourceHandle, SourceId, Supersession,
};
use retention::Obligation;
pub use retention::{Budget, Provenance};
pub use store::{ChannelStore, StoreError};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AttemptId {
    pub namespace: String,
    pub key: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    pub input: u64,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub ticket: Ticket,
    pub phase: AttemptPhase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<Box<Attribution>>,
}

impl Attempt {
    fn inputs(&self) -> impl Iterator<Item = u64> + '_ {
        let sources = self.attribution.iter().flat_map(|a| &a.identity.sources);
        std::iter::once(self.ticket.input).chain(
            sources
                .map(|s| s.message_id)
                .filter(|&input| input != self.ticket.input),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettlementEvent {
    ImportEvidence(Vec<LegacyEvidence>),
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

enum ReceiptOrigin {
    Claim,
    VerifiedHistory,
}

type RowKey = (SourceId, ReceiptKind, u64);

fn row_key(receipt: &Receipt) -> RowKey {
    (receipt.source.clone(), receipt.kind, receipt.row)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct InputRecord {
    planned: u32,
    no_key: u32,
    not_sent: bool,
    may_have_sent: bool,
    delivered: Option<AttemptId>,
}

impl InputRecord {
    fn observe(&mut self, id: &AttemptId, phase: &AttemptPhase) {
        self.may_have_sent |= phase.may_have_sent();
        if phase.receipts().is_some_and(|rows| !rows.is_empty()) {
            self.delivered = Some(id.clone());
        }
        match phase {
            AttemptPhase::NotSent { .. } => {
                self.no_key += 1;
                self.not_sent = true;
            }
            AttemptPhase::Abandoned { .. } => self.no_key += 1,
            _ => {}
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct State {
    revision: u64,
    #[serde(with = "store::pairs")]
    attempts: BTreeMap<AttemptId, Attempt>,
    inputs: BTreeMap<u64, InputRecord>,
    input_fence: u64,
    #[serde(with = "store::pairs")]
    rows: BTreeMap<RowKey, AttemptId>,
    floor: retention::Floor,
}

impl State {
    fn fenced(&self, input: u64) -> bool {
        input <= self.input_fence && !self.inputs.contains_key(&input)
    }

    fn input(&self, input: u64) -> InputRecord {
        let mut record = self.inputs.get(&input).cloned().unwrap_or_default();
        for (id, attempt) in &self.attempts {
            if attempt.inputs().skip(1).any(|other| other == input) {
                record.planned += 1;
                record.observe(id, &attempt.phase);
            }
        }
        record
    }
}

#[derive(Debug)]
pub struct ChannelSettlement {
    channel: u64,
    epoch: u64,
    budget: Budget,
    issued: u64,
    committed: State,
    pending: Option<State>,
}

impl ChannelSettlement {
    pub fn new(channel: u64, epoch: u64, budget: Budget) -> Self {
        Self {
            channel,
            epoch,
            budget,
            issued: 0,
            committed: State::default(),
            pending: None,
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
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
        let admitting = matches!(
            &event,
            SettlementEvent::Plan { .. } | SettlementEvent::ImportEvidence(_)
        );
        let changed = match event {
            SettlementEvent::ImportEvidence(records) => self
                .import_evidence(&mut next, records)
                .map_err(|_| Refusal::ImportBlocked)?,
            SettlementEvent::Plan {
                attempt,
                ticket,
                frame,
            } => Self::plan(&mut next, attempt, ticket, frame, None)?,
            SettlementEvent::Attempt { attempt, command } => {
                self.transition(&mut next, attempt, &command, ReceiptOrigin::Claim)?
            }
            SettlementEvent::CloseSource { ordinal } => close_source(&mut next, ordinal)?,
        };
        if !changed {
            return Ok(None);
        }
        if admitting && !self.budget.admits(&next) {
            return Err(Refusal::AdmissionHeld);
        }
        self.issued += 1;
        next.revision = self.issued;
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
        let record = self.committed.input(input);
        record.not_sent
            && !record.may_have_sent
            && record.delivered.is_none()
            && record.no_key == record.planned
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
        next: &mut State,
        attempt: AttemptId,
        ticket: Ticket,
        frame: Frame,
        attribution: Option<Box<Attribution>>,
    ) -> Result<bool, Refusal> {
        let planned = Attempt {
            ticket,
            phase: AttemptPhase::Planned { frame },
            attribution,
        };
        if let Some(existing) = next.attempts.get(&attempt) {
            return if *existing == planned {
                Ok(false)
            } else {
                Err(Refusal::AttemptExists)
            };
        }
        if planned.inputs().any(|input| next.fenced(input)) {
            return Err(Refusal::BelowFloor);
        }
        next.attempts.insert(attempt, planned);
        next.inputs.entry(ticket.input).or_default().planned += 1;
        Ok(true)
    }

    fn transition(
        &self,
        next: &mut State,
        id: AttemptId,
        command: &Command,
        origin: ReceiptOrigin,
    ) -> Result<bool, Refusal> {
        let attempt = next.attempts.get(&id).ok_or(Refusal::UnknownAttempt)?;
        let (input, current) = (attempt.ticket.input, attempt.phase.clone());
        match command {
            Command::BindSource(handle) => {
                if handle.owner != self.channel {
                    return Err(Refusal::ForeignSource);
                }
                if !next.floor.admits(handle.ordinal) || !next.floor.admits_source(&handle.source) {
                    return Err(Refusal::BelowFloor);
                }
            }
            Command::RecordReceipt(receipt) => {
                match next.rows.get(&row_key(receipt)) {
                    Some(owner) if *owner == id => return Ok(false),
                    Some(owner) => return Err(Refusal::RowOwned(owner.key.clone())),
                    None => {}
                }
                if !next.floor.admits_source(&receipt.source) {
                    return Err(Refusal::BelowFloor);
                }
                delivered_elsewhere(next, attempt, &id)?;
                if let Some(source) = current.source() {
                    let [start, end] = source.range;
                    if receipt.source != source.source
                        || receipt.generation != source.generation
                        || !(start..end).contains(&receipt.row)
                    {
                        return Err(Refusal::ForeignSource);
                    }
                }
                if matches!(origin, ReceiptOrigin::Claim)
                    && let Some(rival) = rival(next, &id, &current, receipt)
                {
                    return Err(Refusal::Contested(rival.key.clone()));
                }
            }
            Command::RecordBarrier(Barrier {
                superseded_by: Some(supersession),
            }) => {
                let held = next
                    .attempts
                    .get(&supersession.by)
                    .and_then(|owner| owner.phase.receipts())
                    .and_then(|receipts| receipts.get(&supersession.receipt.kind));
                if supersession.by == id || held != Some(&supersession.receipt) {
                    return Err(Refusal::UnprovenSupersession);
                }
            }
            Command::MarkKeyed
                if matches!(
                    current,
                    AttemptPhase::Planned { .. } | AttemptPhase::Bound { .. }
                ) =>
            {
                delivered_elsewhere(next, attempt, &id)?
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
            next.rows.insert(row_key(receipt), id.clone());
        }
        next.inputs.entry(input).or_default().observe(&id, &phase);
        if matches!(phase, AttemptPhase::Retired { .. }) {
            for other in attempt.inputs().skip(1) {
                next.inputs.entry(other).or_default().observe(&id, &phase);
            }
        }
        if let Some(attempt) = next.attempts.get_mut(&id) {
            attempt.phase = phase;
        }
        Ok(true)
    }
}

fn delivered_elsewhere(state: &State, attempt: &Attempt, id: &AttemptId) -> Result<(), Refusal> {
    for input in attempt.inputs() {
        if let Some(owner) = state.input(input).delivered
            && owner != *id
        {
            return Err(Refusal::InputDelivered(owner.key));
        }
    }
    Ok(())
}

fn close_source(state: &mut State, ordinal: u64) -> Result<bool, Refusal> {
    let live = state.attempts.values().any(|attempt| {
        attempt
            .phase
            .source()
            .is_some_and(|source| source.ordinal == ordinal)
            && retention::obligation(&state.floor, &attempt.phase) == Obligation::Debt
    });
    if live {
        return Err(Refusal::SourceLive);
    }
    Ok(state.floor.close(ordinal))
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

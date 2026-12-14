#[cfg(unix)]
pub mod boot;
mod control;
mod effects;
mod evidence;
mod phase;
mod retention;
#[cfg(test)]
mod settlement_tests;
mod source;
mod store;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use control::NativeControls;
pub use control::{
    ClearAck, ClearEpisode, ClearEvent, ClearFence, ClearHostResult, ClearHostTarget, ClearPermit,
    ClearProgress, ClearTargets, SelectorExpectation, SelectorResult,
};
pub use control::{
    ControlFence, NativeControlEvent, NativeControlKind, NativeControlPermit, NativeControlResult,
};
pub use effects::{
    EffectCapture, EffectClaim, EffectConfirmation, EffectDebt, EffectEvent, EffectReason,
    EffectStep,
};
pub use evidence::Attribution;
#[cfg(unix)]
pub use evidence::{HistoryRecord, Membership};
pub use phase::{
    AttemptPhase, Barrier, Command, Control, Disposition, Frame, FrameHash, Outcome, Receipt,
    ReceiptKind, Receipts, Refusal, SourceHandle, SourceId, Supersession,
};
use retention::Obligation;
pub use retention::{Budget, Provenance};
pub use source::{SourceBinding, SourceGrant, SourceRelease, SourceRoute, SourceSeal};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<Box<Attribution>>,
    pub phase: AttemptPhase,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettlementEvent {
    Plan {
        attempt: AttemptId,
        ticket: Ticket,
        frame: Frame,
        attribution: Option<Box<Attribution>>,
    },
    #[cfg(unix)]
    Restore(evidence::HistoryBatch),
    Attempt {
        attempt: AttemptId,
        command: Command,
    },
    CloseSource {
        ordinal: u64,
    },
    Effect(EffectEvent),
    Clear(ClearEvent),
    NativeControl(NativeControlEvent),
    #[cfg(unix)]
    RevertNoKeyAcknowledged(AttemptId),
    CompactDrain,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    migration_drain: Option<MigrationDrain>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        with = "store::pairs"
    )]
    effects: BTreeMap<AttemptId, EffectDebt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    clear: Option<ClearProgress>,
    #[serde(default, skip_serializing_if = "NativeControls::is_empty")]
    controls: NativeControls,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct MigrationDrain {
    inputs: BTreeSet<u64>,
    attempts: BTreeSet<AttemptId>,
    #[serde(with = "store::pairs")]
    sources: BTreeMap<SourceId, u64>,
    normalized_bytes: u64,
    quota: u64,
}

impl MigrationDrain {
    fn freeze(state: &State, normalized_bytes: usize) -> Result<Self, String> {
        let mut frozen = Self {
            inputs: state.inputs.keys().copied().collect(),
            attempts: state.attempts.keys().cloned().collect(),
            sources: state.floor.sources.clone(),
            normalized_bytes: normalized_bytes as u64,
            quota: u64::MAX,
        };
        let metadata = serde_json::to_vec(&frozen).map_err(|error| error.to_string())?;
        let envelope_and_counters = 128 + 21 * frozen.sources.len() as u128;
        let total = normalized_bytes as u128
            + metadata.len() as u128
            + envelope_and_counters
            + frozen.completion_reserve(state)?;
        frozen.quota = u64::try_from(total).map_err(|error| error.to_string())?;
        Ok(frozen)
    }

    fn permits(&self, state: &State, event: &SettlementEvent) -> bool {
        match event {
            SettlementEvent::Plan {
                attempt, ticket, ..
            } => {
                self.inputs.contains(&ticket.input)
                    && self.attempts.contains(attempt)
                    && state.attempts.contains_key(attempt)
            }
            SettlementEvent::Attempt { attempt, command } => {
                state.attempts.get(attempt).is_some_and(|held| {
                    self.attempts.contains(attempt)
                        && self.inputs.contains(&held.ticket.input)
                        && match command {
                            Command::BindSource(handle) => {
                                matches!(held.phase, AttemptPhase::Keyed { source: None, .. })
                                    && self.sources.get(&handle.source) == Some(&handle.ordinal)
                            }
                            Command::MarkKeyed => held.phase.may_have_sent(),
                            Command::RecordReceipt(row) => self.sources.contains_key(&row.source),
                            _ => true,
                        }
                })
            }
            SettlementEvent::CloseSource { ordinal } => self.sources.values().any(|n| n == ordinal),
            SettlementEvent::Effect(event) => self.attempts.contains(event.attempt()),
            #[cfg(unix)]
            SettlementEvent::RevertNoKeyAcknowledged(id) => self.attempts.contains(id),
            SettlementEvent::Clear(_) | SettlementEvent::NativeControl(_) => true,
            SettlementEvent::CompactDrain => true,
            #[cfg(unix)]
            SettlementEvent::Restore(_) => false,
        }
    }
}

#[derive(Debug)]
pub struct ChannelSettlement {
    channel: u64,
    epoch: u64,
    activated: bool,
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
            activated: false,
            budget,
            issued: 0,
            committed: State::default(),
            pending: None,
        }
    }

    pub fn channel(&self) -> u64 {
        self.channel
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn revert_obligations(&self) -> bool {
        self.activated && store::revert_obligations(&self.committed)
    }

    pub fn revision(&self) -> u64 {
        self.committed.revision
    }

    pub fn attempts(&self) -> impl Iterator<Item = (&AttemptId, &Attempt)> {
        self.committed.attempts.iter()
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
        if self
            .committed
            .migration_drain
            .as_ref()
            .is_some_and(|drain| !drain.permits(&self.committed, &event))
        {
            return Err(Refusal::AdmissionHeld);
        }
        let compact = matches!(event, SettlementEvent::CompactDrain);
        #[cfg(unix)]
        let initial_import =
            self.committed.revision == 0 && matches!(event, SettlementEvent::Restore(_));
        #[cfg(not(unix))]
        let initial_import = false;
        let mut next = self.committed.clone();
        let changed = match event {
            SettlementEvent::Plan {
                attempt,
                ticket,
                frame,
                attribution,
            } => {
                let changed = Self::plan(&mut next, attempt, ticket, frame, attribution)?;
                if changed && !self.budget.admits(&next) {
                    return Err(Refusal::AdmissionHeld);
                }
                changed
            }
            #[cfg(unix)]
            SettlementEvent::Restore(records) => {
                if !self.restore(&mut next, records)? {
                    return Ok(None);
                }
                if !initial_import && !self.budget.normal(&next, 0) {
                    return Err(Refusal::AdmissionHeld);
                }
                true
            }
            SettlementEvent::Attempt { attempt, command } => {
                self.transition(&mut next, &attempt, &command, Origin::Live)?
            }
            SettlementEvent::CloseSource { ordinal } => close_source(&mut next, ordinal)?,
            SettlementEvent::Effect(event) => self.apply_effect(&mut next, event)?,
            SettlementEvent::Clear(event) => self.apply_clear(&mut next, event)?,
            SettlementEvent::NativeControl(event) => self.apply_native_control(&mut next, event)?,
            #[cfg(unix)]
            SettlementEvent::RevertNoKeyAcknowledged(id) => {
                let input = next.attempts.get_mut(&id).ok_or(Refusal::UnknownAttempt)?;
                if !self.activated
                    || !matches!(
                        input.phase,
                        AttemptPhase::NotSent { .. } | AttemptPhase::Abandoned { .. }
                    )
                {
                    return Err(Refusal::EffectMismatch);
                }
                input
                    .attribution
                    .as_mut()
                    .and_then(|attr| attr.live.as_mut())
                    .ok_or(Refusal::EffectMismatch)?
                    .queue_refusal
                    .take()
                    .is_some()
            }
            SettlementEvent::CompactDrain => {
                next.migration_drain.is_some()
                    && next
                        .attempts
                        .values()
                        .any(|a| retention::obligation(&next.floor, a) == Obligation::Compressible)
            }
        };
        if !changed {
            return Ok(None);
        }
        if !initial_import {
            self.budget.prune(&mut next, 0);
        }
        if compact && next == self.committed && !self.budget.admits(&next) {
            return Ok(None);
        }
        self.issued = self.issued.checked_add(1).ok_or(Refusal::OverBudget)?;
        next.revision = self.issued;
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
        let Some(record) = self.committed.inputs.get(&input) else {
            return false;
        };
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
        if let Some(native) = &attribution {
            native.validate(&attempt, ticket)?;
        }
        let planned = Attempt {
            ticket,
            attribution,
            phase: AttemptPhase::Planned { frame },
        };
        if let Some(existing) = next.attempts.get(&attempt) {
            return if *existing == planned {
                Ok(false)
            } else {
                Err(Refusal::AttemptExists)
            };
        }
        for input in planned.originals() {
            next.check_floor(input)?;
            next.inputs.entry(input).or_default().planned += 1;
        }
        next.attempts.insert(attempt, planned);
        Ok(true)
    }

    fn transition(
        &self,
        next: &mut State,
        id: &AttemptId,
        command: &Command,
        origin: Origin,
    ) -> Result<bool, Refusal> {
        let attempt = next.attempts.get(id).ok_or(Refusal::UnknownAttempt)?;
        let current = attempt.phase.clone();
        if origin == Origin::Live
            && matches!(command, Command::MarkNotSent | Command::MarkAbandoned)
            && next.clear.as_ref().is_some_and(|clear| {
                !clear.confirmed() && clear.fence().targets.reservations.contains(id)
            })
        {
            return Err(Refusal::ControlMismatch);
        }
        if origin != Origin::Effect
            && next
                .effects
                .get(id)
                .is_some_and(|debt| debt.next().is_some())
            && matches!(
                command,
                Command::AckCleanup | Command::AckWithdrawalNotice | Command::Retire
            )
        {
            return Err(Refusal::EffectMismatch);
        }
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
                    Some(owner) if owner == id => {
                        if current.receipts().and_then(|rows| rows.get(&receipt.kind))
                            == Some(receipt)
                        {
                            return Ok(false);
                        }
                        if origin == Origin::Live {
                            return Err(Refusal::ReceiptConflict);
                        }
                        let held = next.attempts.get_mut(id).ok_or(Refusal::UnknownAttempt)?;
                        if let AttemptPhase::Receipted { receipts, .. }
                        | AttemptPhase::Barriered { receipts, .. } = &mut held.phase
                            && let Some(row) = receipts.get_mut(&receipt.kind)
                        {
                            return row.complete(receipt);
                        }
                        return Err(Refusal::ReceiptConflict);
                    }
                    Some(owner) => return Err(Refusal::RowOwned(owner.key.clone())),
                    None => {}
                }
                if !next.floor.admits_source(&receipt.source) {
                    return Err(Refusal::BelowFloor);
                }
                next.delivered_elsewhere(attempt, id)?;
                if let Some(source) = current.source() {
                    let [start, end] = source.range;
                    if receipt.source != source.source
                        || receipt.generation != source.generation
                        || receipt.row < start
                        || receipt.row >= receipt.end
                        || receipt.end > end
                    {
                        return Err(Refusal::ForeignSource);
                    }
                }
                if origin == Origin::Live
                    && let Some(rival) = rival(next, id, &current, receipt)
                {
                    return Err(Refusal::Contested(rival.key.clone()));
                }
            }
            Command::RecordBarrier(barrier) => {
                barrier.validate(next, id)?;
                if origin != Origin::Live && current.barrier().is_some() {
                    let held = next.attempts.get_mut(id).ok_or(Refusal::UnknownAttempt)?;
                    if let AttemptPhase::Barriered { barrier: old, .. } = &mut held.phase {
                        return old.complete(barrier);
                    }
                    return Err(Refusal::OutcomeFixed);
                }
            }
            Command::CommitSuperseded { .. } => {
                if let AttemptPhase::Barriered {
                    barrier: barrier @ Barrier::Superseded(Supersession::NativeReceipt { .. }),
                    ..
                } = &current
                {
                    barrier.validate(next, id)?;
                }
            }
            Command::MarkKeyed
                if matches!(
                    current,
                    AttemptPhase::Planned { .. } | AttemptPhase::Bound { .. }
                ) =>
            {
                next.delivered_elsewhere(attempt, id)?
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
        for input in attempt.originals() {
            let record = next.inputs.entry(input).or_default();
            match (&phase, command) {
                (_, Command::RecordReceipt(_)) => record.delivered = Some(id.clone()),
                (AttemptPhase::NotSent { .. }, _) => {
                    record.no_key += 1;
                    record.not_sent = true;
                }
                (AttemptPhase::Abandoned { .. }, _) => record.no_key += 1,
                (AttemptPhase::Keyed { .. }, _) => record.may_have_sent = true,
                _ => {}
            }
        }
        if matches!(phase, AttemptPhase::Retired { .. }) {
            next.effects.remove(id);
            next.controls.retire(id);
        }
        if let Some(attempt) = next.attempts.get_mut(id) {
            attempt.phase = phase;
        }
        Ok(true)
    }
}

#[derive(PartialEq, Eq)]
enum Origin {
    Live,
    Effect,
    #[cfg(unix)]
    VerifiedHistory,
}

impl Attempt {
    fn originals(&self) -> impl Iterator<Item = u64> + '_ {
        std::iter::once(self.ticket.input).chain(
            self.attribution
                .iter()
                .flat_map(|a| a.originals())
                .filter(move |&input| input != self.ticket.input),
        )
    }
}

impl State {
    fn check_floor(&self, input: u64) -> Result<(), Refusal> {
        if self.controls.cancelled(input)
            || self
                .clear
                .as_ref()
                .is_some_and(|clear| clear.protects_input(input))
            || input <= self.input_fence && !self.inputs.contains_key(&input)
        {
            return Err(Refusal::BelowFloor);
        }
        Ok(())
    }

    fn delivered_elsewhere(&self, attempt: &Attempt, id: &AttemptId) -> Result<(), Refusal> {
        for input in attempt.originals() {
            self.check_floor(input)?;
            if let Some(owner) = self
                .inputs
                .get(&input)
                .and_then(|record| record.delivered.as_ref())
                && owner != id
            {
                return Err(Refusal::InputDelivered(owner.key.clone()));
            }
        }
        Ok(())
    }
}

fn close_source(state: &mut State, ordinal: u64) -> Result<bool, Refusal> {
    let live = state.attempts.values().any(|attempt| {
        attempt
            .phase
            .source()
            .is_some_and(|source| source.ordinal == ordinal)
            && retention::obligation(&state.floor, attempt) == Obligation::Debt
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
            && other_frame.hash.could_match(frame.hash)
            && other_frame.offset <= receipt.row
            && same_source)
            .then_some(other_id)
    })
}

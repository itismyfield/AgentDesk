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
    Attempt {
        attempt: AttemptId,
        command: Command,
    },
    #[cfg(unix)]
    ConfirmNativeRefusal(NativeRefusal),
    #[cfg(unix)]
    AckNativeRefusal(AttemptId),
    #[cfg(unix)]
    AbandonNativeUnkeyed(NativeUnissued),
    #[cfg(unix)]
    StageSourceGrant {
        attempt: AttemptId,
        grant: SourceGrant,
    },
    #[cfg(unix)]
    BindExactSource {
        attempt: AttemptId,
        handle: SourceHandle,
        source: crate::domain::human_input::native_source::Source,
        authority: Option<Box<(SourceBinding, Option<SourceRelease>)>>,
    },
    #[cfg(unix)]
    SealSource {
        source: SourceId,
        seal: SourceSeal,
    },
    #[cfg(unix)]
    ReleaseSource {
        source: SourceId,
        release: SourceRelease,
    },
    #[cfg(unix)]
    RecordExactMembership {
        attempt: AttemptId,
        receipt: Receipt,
        uuid: String,
        through: u64,
    },
    #[cfg(unix)]
    RecordObservedBarrier {
        attempt: AttemptId,
        proof: Barrier,
        through: u64,
    },
    #[cfg(unix)]
    AdvanceExactSource {
        attempt: AttemptId,
        through: u64,
    },
    CloseSource {
        ordinal: u64,
    },
    Effect(EffectEvent),
    Clear(ClearEvent),
    NativeControl(NativeControlEvent),
    CompactDrain,
}

#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeRefusal {
    attempt: AttemptId,
    reason: String,
}

#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeUnissued {
    attempt: AttemptId,
    restored: bool,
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
            SettlementEvent::Clear(_) | SettlementEvent::NativeControl(_) => true,
            #[cfg(unix)]
            SettlementEvent::RecordObservedBarrier { attempt, .. } => {
                self.attempts.contains(attempt)
            }
            SettlementEvent::CompactDrain => true,
            #[cfg(unix)]
            SettlementEvent::StageSourceGrant { .. }
            | SettlementEvent::BindExactSource { .. }
            | SettlementEvent::SealSource { .. }
            | SettlementEvent::ReleaseSource { .. }
            | SettlementEvent::RecordExactMembership { .. }
            | SettlementEvent::AdvanceExactSource { .. }
            | SettlementEvent::ConfirmNativeRefusal(_)
            | SettlementEvent::AckNativeRefusal(_)
            | SettlementEvent::AbandonNativeUnkeyed(_) => false,
        }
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

    pub fn channel(&self) -> u64 {
        self.channel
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

    pub fn attempts(&self) -> impl Iterator<Item = (&AttemptId, &Attempt)> {
        self.committed.attempts.iter()
    }

    pub fn episode_pending(&self, input: u64, generation: u64, nonce: &str) -> Option<bool> {
        self.committed
            .attempts
            .values()
            .filter(|attempt| {
                attempt
                    .attribution
                    .as_ref()
                    .and_then(|a| a.owning_episode.as_ref())
                    .is_some_and(|episode| {
                        episode.user_message_id == input
                            && episode.generation == generation
                            && episode.turn_nonce == nonce
                    })
            })
            .map(|attempt| attempt.phase.unresolved())
            .reduce(|left, right| left || right)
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
            SettlementEvent::Attempt { attempt, command } => {
                self.transition(&mut next, &attempt, &command, Origin::Live)?
            }
            #[cfg(unix)]
            SettlementEvent::ConfirmNativeRefusal(NativeRefusal { attempt, reason }) => {
                let reason = evidence::NoKeyQueueDebt::Refused(reason);
                let current = next.attempts.get(&attempt).ok_or(Refusal::UnknownAttempt)?;
                let live = current
                    .attribution
                    .as_ref()
                    .and_then(|a| a.live.as_ref())
                    .ok_or(Refusal::UnknownAttempt)?;
                if let Some(old) = &live.queue_refusal {
                    return if old == &reason {
                        Ok(None)
                    } else {
                        Err(Refusal::OutcomeFixed)
                    };
                }
                let changed = if let AttemptPhase::Keyed { frame, .. } = &current.phase {
                    if next.effects.contains_key(&attempt) {
                        return Err(Refusal::EffectMismatch);
                    }
                    let originals: Vec<_> = current.originals().collect();
                    let frame_hash = frame.hash;
                    for input in originals {
                        let may_have_sent = next.attempts.iter().any(|(id, old)| {
                            id != &attempt
                                && old.phase.may_have_sent()
                                && old.originals().any(|old| old == input)
                        });
                        let record = next.inputs.get_mut(&input).ok_or(Refusal::UnknownAttempt)?;
                        if record.delivered.is_some() {
                            return Err(Refusal::ReceiptConflict);
                        }
                        record.may_have_sent = may_have_sent;
                        record.no_key += 1;
                        record.not_sent = true;
                    }
                    next.attempts
                        .get_mut(&attempt)
                        .ok_or(Refusal::UnknownAttempt)?
                        .phase = AttemptPhase::NotSent { frame_hash };
                    true
                } else {
                    self.transition(&mut next, &attempt, &Command::MarkNotSent, Origin::Live)?
                };
                if changed {
                    let live = next
                        .attempts
                        .get_mut(&attempt)
                        .and_then(|a| a.attribution.as_mut())
                        .and_then(|a| a.live.as_mut())
                        .ok_or(Refusal::UnknownAttempt)?;
                    live.queue_refusal = Some(reason);
                }
                changed
            }
            #[cfg(unix)]
            SettlementEvent::AbandonNativeUnkeyed(NativeUnissued { attempt, restored }) => {
                let current = next.attempts.get(&attempt).ok_or(Refusal::UnknownAttempt)?;
                let live = current
                    .attribution
                    .as_ref()
                    .and_then(|a| a.live.as_ref())
                    .ok_or(Refusal::UnknownAttempt)?;
                let previous_epoch = live.planned_epoch != 0 && live.planned_epoch < epoch;
                if previous_epoch != restored
                    || next.clear.as_ref().is_some_and(|clear| {
                        clear.withholds_wake(&attempt)
                            || current.originals().any(|input| clear.protects_input(input))
                    })
                    || next.controls.has_intent(&attempt)
                    || current
                        .originals()
                        .any(|input| next.controls.cancelled(input))
                {
                    return Err(Refusal::ControlMismatch);
                }
                let changed =
                    self.transition(&mut next, &attempt, &Command::MarkAbandoned, Origin::Live)?;
                if changed {
                    let live = next
                        .attempts
                        .get_mut(&attempt)
                        .and_then(|a| a.attribution.as_mut())
                        .and_then(|a| a.live.as_mut())
                        .ok_or(Refusal::UnknownAttempt)?;
                    live.queue_refusal = Some(evidence::NoKeyQueueDebt::Interrupted);
                }
                changed
            }
            #[cfg(unix)]
            SettlementEvent::AckNativeRefusal(attempt) => {
                let current = next
                    .attempts
                    .get_mut(&attempt)
                    .ok_or(Refusal::UnknownAttempt)?;
                if !matches!(
                    current.phase,
                    AttemptPhase::NotSent { .. } | AttemptPhase::Abandoned { .. }
                ) {
                    return Err(Refusal::EffectMismatch);
                }
                current
                    .attribution
                    .as_mut()
                    .and_then(|a| a.live.as_mut())
                    .ok_or(Refusal::UnknownAttempt)?
                    .queue_refusal
                    .take()
                    .is_some()
            }
            #[cfg(unix)]
            SettlementEvent::StageSourceGrant { attempt, grant } => {
                let row = next
                    .attempts
                    .get_mut(&attempt)
                    .ok_or(Refusal::UnknownAttempt)?;
                let live = row
                    .attribution
                    .as_mut()
                    .and_then(|a| a.live.as_mut())
                    .ok_or(Refusal::ForeignSource)?;
                if live.source_grant.as_ref() == Some(&grant) {
                    return Ok(None);
                }
                let to = &grant.release.to;
                if !grant.release.valid()
                    || grant.release.to_attempt != attempt
                    || live.ticket.channel_id != to.channel
                    || to.file != grant.source.file
                    || to.start != grant.source.offset
                    || to.session != grant.source.session_id
                    || grant.source.target["owner"] != to.logical
                    || grant.source.target["execution_nonce"] != to.nonce
                    || live.ticket.source.is_some()
                    || !row.phase.unresolved()
                    || grant
                        .source
                        .validate_stored_identity(&live.ticket.key)
                        .is_err()
                {
                    return Err(Refusal::ForeignSource);
                }
                match &live.source_grant {
                    Some(_) => return Err(Refusal::ForeignSource),
                    None => {
                        live.source_grant = Some(grant);
                        true
                    }
                }
            }
            #[cfg(unix)]
            SettlementEvent::BindExactSource {
                attempt,
                handle,
                source,
                authority,
            } => {
                let current = next.attempts.get(&attempt).ok_or(Refusal::UnknownAttempt)?;
                let live = current
                    .attribution
                    .as_ref()
                    .and_then(|a| a.live.as_ref())
                    .ok_or(Refusal::ForeignSource)?;
                source
                    .validate_stored_identity(&live.ticket.key)
                    .map_err(|_| Refusal::ForeignSource)?;
                if handle.owner != live.ticket.channel_id
                    || handle.source.path
                        != source.transcript.to_str().ok_or(Refusal::ForeignSource)?
                    || handle.source.ino != source.file[1]
                    || handle.range[0] != source.offset
                    || handle.range[1] < source.offset
                    || handle.generation
                        != live
                            .ticket
                            .owning_episode
                            .as_ref()
                            .map_or(current.ticket.generation, |e| e.generation)
                    || handle.ordinal == 0
                {
                    return Err(Refusal::ForeignSource);
                }
                let old_ticket_source = live.ticket.source.clone();
                let bound = current.phase.source().cloned();
                let closed_unissued_grant = live.source_grant.is_some()
                    && matches!(
                        current.phase,
                        AttemptPhase::NotSent { .. } | AttemptPhase::Abandoned { .. }
                    );
                let authority_changed = if let Some(authority) = authority {
                    let (binding, from) = *authority;
                    if !binding.names(&attempt, &source, &handle)
                        || live.source_grant.as_ref().is_some_and(|grant| {
                            grant.source != source || Some(&grant.release) != from.as_ref()
                        })
                    {
                        return Err(Refusal::ForeignSource);
                    }
                    source::bind(&mut next, &attempt, &handle, binding, from)?
                } else {
                    false
                };
                if let Some(old) = old_ticket_source {
                    let bound = bound.ok_or(Refusal::Unbound)?;
                    if old != source
                        || bound.owner != handle.owner
                        || bound.source != handle.source
                        || bound.generation != handle.generation
                        || bound.ordinal != handle.ordinal
                        || bound.range[0] != handle.range[0]
                    {
                        return Err(Refusal::ForeignSource);
                    }
                    Self::advance_source(&mut next, &attempt, handle.range[1])? || authority_changed
                } else if closed_unissued_grant {
                    let live = next
                        .attempts
                        .get_mut(&attempt)
                        .and_then(|row| row.attribution.as_mut())
                        .and_then(|attr| attr.live.as_mut())
                        .ok_or(Refusal::ForeignSource)?;
                    live.source_grant = None;
                    true
                } else {
                    let changed = self.transition(
                        &mut next,
                        &attempt,
                        &Command::BindSource(handle),
                        Origin::Live,
                    )?;
                    let live = next
                        .attempts
                        .get_mut(&attempt)
                        .and_then(|a| a.attribution.as_mut())
                        .and_then(|a| a.live.as_mut())
                        .ok_or(Refusal::UnknownAttempt)?;
                    live.ticket.source = Some(source);
                    live.source_grant = None;
                    changed
                }
            }
            #[cfg(unix)]
            SettlementEvent::RecordExactMembership {
                attempt,
                receipt,
                uuid,
                through,
            } => {
                if uuid.trim().is_empty()
                    || next
                        .attempts
                        .values()
                        .filter_map(|a| a.attribution.as_ref()?.live.as_ref())
                        .any(|a| {
                            a.receipts
                                .iter()
                                .any(|(old, row)| old == &uuid && row != &receipt)
                        })
                {
                    return Err(Refusal::ReceiptConflict);
                }
                let current = next.attempts.get(&attempt).ok_or(Refusal::UnknownAttempt)?;
                let live = current
                    .attribution
                    .as_ref()
                    .and_then(|a| a.live.as_ref())
                    .ok_or(Refusal::ForeignSource)?;
                if live.ticket.source.is_none()
                    || live
                        .receipts
                        .iter()
                        .any(|(old, row)| row == &receipt && old != &uuid)
                {
                    return Err(Refusal::ReceiptConflict);
                }
                if receipt.end > through {
                    return Err(Refusal::ForeignSource);
                }
                let advanced = Self::advance_source(&mut next, &attempt, through)?;
                let changed = self.transition(
                    &mut next,
                    &attempt,
                    &Command::RecordReceipt(receipt.clone()),
                    Origin::Live,
                )?;
                if changed {
                    let live = next
                        .attempts
                        .get_mut(&attempt)
                        .and_then(|a| a.attribution.as_mut())
                        .and_then(|a| a.live.as_mut())
                        .ok_or(Refusal::UnknownAttempt)?;
                    live.receipts.push((uuid, receipt));
                }
                changed || advanced
            }
            #[cfg(unix)]
            SettlementEvent::AdvanceExactSource { attempt, through } => {
                Self::advance_source(&mut next, &attempt, through)?
            }
            #[cfg(unix)]
            SettlementEvent::RecordObservedBarrier {
                attempt,
                proof,
                through,
            } => {
                let changed = Self::advance_source(&mut next, &attempt, through)?;
                if next
                    .attempts
                    .get(&attempt)
                    .and_then(|entry| entry.phase.barrier())
                    == Some(&proof)
                {
                    changed
                } else {
                    self.transition(
                        &mut next,
                        &attempt,
                        &Command::RecordBarrier(proof),
                        Origin::Live,
                    )?
                }
            }
            #[cfg(unix)]
            SettlementEvent::SealSource { source: id, seal } => source::seal(&mut next, &id, seal)?,
            #[cfg(unix)]
            SettlementEvent::ReleaseSource {
                source: id,
                release,
            } => source::close(&mut next, &id, release)?,
            SettlementEvent::CloseSource { ordinal } => close_source(&mut next, ordinal)?,
            SettlementEvent::Effect(event) => self.apply_effect(&mut next, event)?,
            SettlementEvent::Clear(event) => self.apply_clear(&mut next, event)?,
            SettlementEvent::NativeControl(event) => self.apply_native_control(&mut next, event)?,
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
        self.budget.prune(&mut next, 0);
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

    #[cfg(unix)]
    fn advance_source(
        state: &mut State,
        attempt: &AttemptId,
        through: u64,
    ) -> Result<bool, Refusal> {
        let phase = &mut state
            .attempts
            .get_mut(attempt)
            .ok_or(Refusal::UnknownAttempt)?
            .phase;
        let source = match phase {
            AttemptPhase::Bound { source, .. }
            | AttemptPhase::Receipted { source, .. }
            | AttemptPhase::Barriered { source, .. }
            | AttemptPhase::Keyed {
                source: Some(source),
                ..
            } => source,
            _ => return Err(Refusal::Unbound),
        };
        if through < source.range[0] {
            return Err(Refusal::ForeignSource);
        }
        if through <= source.range[1] {
            return Ok(false);
        }
        source.range[1] = through;
        Ok(true)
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

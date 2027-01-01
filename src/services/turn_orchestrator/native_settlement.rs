#[cfg(unix)]
pub mod boot;
mod control;
mod effects_and_delivery;
#[path = "native_settlement/state.rs"]
mod phase;
#[cfg(test)]
mod settlement_tests;
mod store;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

#[cfg(unix)]
use super::queued_head::v2_types::ReplayEvidence;
use super::queued_head::{QueueIdentity, v2_types::AttemptRef};
use crate::domain::human_input::native_source::{Source, SourceTarget};
use crate::services::tui_input::input_key::is_synthetic_headless_message_id_raw;
pub use control::{
    ClearAck, ClearEpisode, ClearEvent, ClearFence, ClearHostResult, ClearHostTarget, ClearPermit,
    ClearProgress, ClearTargets, SelectorExpectation, SelectorResult,
};
use control::{ClearHostResult::Ended, ClearHostResult::ExactEnd, NativeControls};
pub use control::{
    ControlFence, NativeControlEvent, NativeControlKind, NativeControlPermit, NativeControlResult,
};
pub use effects_and_delivery::{
    Delivery, DeliveryEvent, EffectCapture, EffectClaim, EffectConfirmation, EffectDebt,
    EffectEvent, EffectReason, EffectStep,
};
use phase::Obligation;
pub use phase::{
    AttemptPhase, Attribution, Barrier, Command, Control, Disposition, Frame, FrameHash,
    OriginalGroup, Outcome, Receipt, ReceiptKind, Receipts, Refusal, SourceBinding, SourceGrant,
    SourceHandle, SourceId, SourceRelease, SourceRoute, SourceSeal, Supersession,
};
pub use phase::{Budget, Provenance};
pub use store::{ChannelStore, StoreError};

pub type IdleResult = Result<Vec<IdleOutcome>, IdleFailure>;

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IdleOutcome {
    Stayed { stayed: u64 },
    Cleared(Option<Box<ClearHostTarget>>),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IdleFailure {
    Partial(bool),
    Blocked(IdleBlock),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveInput {
    pub source: String,
    pub channel: u64,
    pub message: u64,
    pub position: usize,
    pub count: usize,
    pub digest: [u8; 32],
}

#[derive(Debug, Serialize, Deserialize, thiserror::Error)]
#[error("node move blocked (channel {channel}, {reason}, partial={partial})")]
pub struct IdleBlock {
    pub channel: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Box<MoveInput>>,
    #[serde(default)]
    pub partial: bool,
    #[serde(default)]
    pub reason: String,
}

impl IdleFailure {
    pub fn at(self, channel: u64) -> IdleBlock {
        match self {
            Self::Blocked(at) => at,
            Self::Partial(partial) => IdleBlock {
                partial,
                ..IdleBlock::new(channel, "clear_failed")
            },
        }
    }
}

impl IdleBlock {
    pub fn new(channel: u64, reason: &'static str) -> Self {
        tracing::warn!(channel_id = channel, reason, "node move blocked");
        let reason = reason.to_owned();
        Self {
            channel,
            waiting: None,
            reason,
            partial: false,
        }
    }
}

impl From<bool> for IdleFailure {
    fn from(partial: bool) -> Self {
        Self::Partial(partial)
    }
}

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
    Delivery(DeliveryEvent),
    Effect(EffectEvent),
    Clear(ClearEvent),
    NativeControl(NativeControlEvent),
    CompactDrain,
    #[cfg(unix)]
    SweepReplays(ReplayEvidence),
}

#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeRefusal {
    attempt: AttemptId,
    debt: phase::NoKeyQueueDebt,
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

impl InputRecord {
    fn sent(&self) -> bool {
        self.may_have_sent || self.delivered.is_some()
    }
}

#[derive(Serialize, Deserialize)]
struct Format4 {
    revision: u64,
    #[serde(with = "store::pairs")]
    attempts: BTreeMap<AttemptId, Attempt>,
    inputs: BTreeMap<u64, InputRecord>,
    input_fence: u64,
    #[serde(with = "store::pairs")]
    rows: BTreeMap<RowKey, AttemptId>,
    floor: phase::Floor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    migration_drain: Option<MigrationDrain>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        with = "store::pairs"
    )]
    effects: BTreeMap<AttemptId, EffectDebt>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    deliveries: BTreeMap<u64, effects_and_delivery::PendingDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    clear: Option<ClearProgress>,
    #[serde(default, skip_serializing_if = "NativeControls::is_empty")]
    controls: NativeControls,
}

impl Format4 {
    fn restore(self) -> Result<State, StoreError> {
        let mut input_fence = self.input_fence;
        if is_synthetic_headless_message_id_raw(input_fence) {
            let mut newest_first = self.inputs.keys().rev().copied();
            input_fence = newest_first
                .find(|&input| !is_synthetic_headless_message_id_raw(input))
                .unwrap_or(0);
        }
        let mut state = State {
            revision: self.revision,
            attempts: self.attempts,
            inputs: self.inputs,
            input_fence,
            rows: self.rows,
            floor: self.floor,
            migration_drain: self.migration_drain,
            deliveries: self.deliveries,
            clear: self.clear,
            controls: self.controls,
        };
        for (id, debt) in self.effects {
            state
                .attempts
                .get_mut(&id)
                .ok_or_else(|| StoreError::Corrupt("orphan native effect".into()))?
                .phase
                .set_effect(debt)
                .map_err(|_| StoreError::Corrupt("native effect outcome mismatch".into()))?;
        }
        let mut origins = std::collections::HashSet::new();
        for attempt in state.attempts.values_mut() {
            if let Some(live) = attempt.attribution.as_deref_mut() {
                for source in live.sources_mut() {
                    if let Some(origin) = origins.get(&source.origin) {
                        share_origin(source, origin);
                    } else {
                        origins.insert(source.origin.clone());
                    }
                }
            }
        }
        Ok(state)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct State {
    revision: u64,
    attempts: BTreeMap<AttemptId, Attempt>,
    inputs: BTreeMap<u64, InputRecord>,
    input_fence: u64,
    rows: BTreeMap<RowKey, AttemptId>,
    floor: phase::Floor,
    migration_drain: Option<MigrationDrain>,
    deliveries: BTreeMap<u64, effects_and_delivery::PendingDelivery>,
    clear: Option<ClearProgress>,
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

    pub fn native_retry_pending(&self) -> bool {
        self.pending.is_some()
            || self.clear_fence().is_some_and(|clear| !clear.confirmed())
            || self.attempts().any(|(_, attempt)| {
                phase::obligation(&self.committed.floor, attempt) == Obligation::Debt
            })
    }

    pub fn user_receipt(&self, id: &AttemptId) -> Option<&(String, Receipt)> {
        let rows = &self.attempt(id)?.attribution.as_ref()?.receipts;
        rows.iter().find(|(_, r)| r.kind == ReceiptKind::User)
    }

    pub fn attempt(&self, id: &AttemptId) -> Option<&Attempt> {
        self.committed.attempts.get(id)
    }

    pub fn attempts(&self) -> impl Iterator<Item = (&AttemptId, &Attempt)> {
        self.committed.attempts.iter()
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
            SettlementEvent::ConfirmNativeRefusal(NativeRefusal { attempt, debt }) => {
                let current = next.attempts.get(&attempt).ok_or(Refusal::UnknownAttempt)?;
                let live = current.live().ok_or(Refusal::UnknownAttempt)?;
                if let Some(old) = &live.queue_refusal {
                    return if old == &debt {
                        Ok(None)
                    } else {
                        Err(Refusal::OutcomeFixed)
                    };
                }
                let restart = matches!(
                    debt,
                    phase::NoKeyQueueDebt::Restart | phase::NoKeyQueueDebt::Resumed(_)
                );
                let changed = if let AttemptPhase::Keyed { frame, .. }
                | AttemptPhase::Receipted { frame, .. } = &current.phase
                {
                    if !restart && !matches!(current.phase, AttemptPhase::Keyed { .. }) {
                        return Err(Refusal::ReceiptConflict);
                    }
                    if next.clear.as_ref().is_some_and(|clear| {
                        !clear.confirmed()
                            && (clear.covers(&attempt)
                                || current.originals().any(|input| clear.protects_input(input)))
                    }) {
                        return Err(Refusal::ControlMismatch);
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
                        if restart && record.delivered.as_ref() == Some(&attempt) {
                            record.delivered = None;
                        }
                        if record.delivered.is_some() {
                            return Err(Refusal::ReceiptConflict);
                        }
                        record.may_have_sent = may_have_sent;
                        record.no_key += 1;
                        record.not_sent |= !restart;
                    }
                    let row = next
                        .attempts
                        .get_mut(&attempt)
                        .ok_or(Refusal::UnknownAttempt)?;
                    row.phase = if restart {
                        AttemptPhase::Abandoned { frame_hash }
                    } else {
                        AttemptPhase::NotSent { frame_hash }
                    };
                    true
                } else {
                    self.transition(&mut next, &attempt, &Command::MarkNotSent, Origin::Live)?
                };
                if changed {
                    let live = next.live_mut(&attempt).ok_or(Refusal::UnknownAttempt)?;
                    live.queue_refusal = Some(debt);
                }
                changed
            }
            #[cfg(unix)]
            SettlementEvent::AbandonNativeUnkeyed(NativeUnissued { attempt, restored }) => {
                let current = next.attempts.get(&attempt).ok_or(Refusal::UnknownAttempt)?;
                let live = current.live().ok_or(Refusal::UnknownAttempt)?;
                let previous_epoch = live.planned_epoch != 0 && live.planned_epoch < epoch;
                if previous_epoch != restored || self.control_holds_input(&attempt, current) {
                    return Err(Refusal::ControlMismatch);
                }
                let changed =
                    self.transition(&mut next, &attempt, &Command::MarkAbandoned, Origin::Live)?;
                if changed {
                    let live = next.live_mut(&attempt).ok_or(Refusal::UnknownAttempt)?;
                    live.queue_refusal = Some(phase::NoKeyQueueDebt::Interrupted);
                }
                changed
            }
            #[cfg(unix)]
            SettlementEvent::AckNativeRefusal(attempt) => {
                let current = next.attempts.get(&attempt).ok_or(Refusal::UnknownAttempt)?;
                if current.phase.may_have_sent() || current.phase.unresolved() {
                    return Err(Refusal::EffectMismatch);
                }
                let live = next.live_mut(&attempt).ok_or(Refusal::UnknownAttempt)?;
                live.queue_refusal.take().is_some()
            }
            #[cfg(unix)]
            SettlementEvent::StageSourceGrant { attempt, mut grant } => {
                self.committed.share_source(&mut grant.source);
                let row = next
                    .attempts
                    .get_mut(&attempt)
                    .ok_or(Refusal::UnknownAttempt)?;
                let live = row
                    .attribution
                    .as_mut()
                    .filter(|a| a.channel.is_some())
                    .ok_or(Refusal::ForeignSource)?;
                if live.source_grant.as_ref() == Some(&grant) {
                    return Ok(None);
                }
                let to = &grant.release.to;
                if !grant.release.valid()
                    || grant.release.to_attempt != attempt
                    || live.channel != Some(to.channel)
                    || to.file != grant.source.file
                    || to.start != grant.source.offset
                    || to.session != grant.source.session_id
                    || grant.source.target["owner"] != to.logical
                    || grant.source.target["execution_nonce"] != to.nonce
                    || live.source.is_some()
                    || !row.phase.unresolved()
                    || grant
                        .source
                        .validate_stored_identity(
                            &serde_json::to_value(&live.key)
                                .map_err(|_| Refusal::ForeignSource)?
                                .into(),
                        )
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
                mut source,
                authority,
            } => {
                let current = next.attempts.get(&attempt).ok_or(Refusal::UnknownAttempt)?;
                let live = current.live().ok_or(Refusal::ForeignSource)?;
                source
                    .validate_stored_identity(
                        &serde_json::to_value(&live.key)
                            .map_err(|_| Refusal::ForeignSource)?
                            .into(),
                    )
                    .map_err(|_| Refusal::ForeignSource)?;
                if Some(handle.owner) != live.channel
                    || handle.source.path
                        != source.transcript.to_str().ok_or(Refusal::ForeignSource)?
                    || handle.source.ino != source.file[1]
                    || handle.range[0] != source.offset
                    || handle.range[1] < source.offset
                    || handle.generation
                        != live
                            .owning_episode
                            .as_ref()
                            .map_or(current.ticket.generation, |e| e.generation)
                    || handle.ordinal == 0
                {
                    return Err(Refusal::ForeignSource);
                }
                let old_ticket_source = live.source.clone();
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
                    phase::bind_route(&mut next, &attempt, &handle, binding, from)?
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
                    let live = next.live_mut(&attempt).ok_or(Refusal::ForeignSource)?;
                    live.source_grant = None;
                    true
                } else {
                    let changed = self.transition(
                        &mut next,
                        &attempt,
                        &Command::BindSource(handle),
                        Origin::Live,
                    )?;
                    let live = next.live_mut(&attempt).ok_or(Refusal::UnknownAttempt)?;
                    self.committed.share_source(&mut source);
                    live.source = Some(source);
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
                        .floor
                        .notices
                        .iter()
                        .any(|(_, rows)| rows.contains_key(&uuid))
                    || next
                        .attempts
                        .values()
                        .filter_map(|a| a.attribution.as_ref())
                        .any(|a| {
                            a.receipts
                                .iter()
                                .any(|(old, row)| old == &uuid && row != &receipt)
                        })
                {
                    return Err(Refusal::ReceiptConflict);
                }
                let current = next.attempts.get(&attempt).ok_or(Refusal::UnknownAttempt)?;
                let live = current.live().ok_or(Refusal::ForeignSource)?;
                if live.source.is_none()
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
                    let live = next.live_mut(&attempt).ok_or(Refusal::UnknownAttempt)?;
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
            SettlementEvent::SealSource { source: id, seal } => {
                phase::seal_route(&mut next, &id, seal)?
            }
            #[cfg(unix)]
            SettlementEvent::ReleaseSource {
                source: id,
                release,
            } => phase::release_route(&mut next, &id, release)?,
            SettlementEvent::CloseSource { ordinal } => close_source(&mut next, ordinal)?,
            SettlementEvent::Delivery(event) => next.delivery_event(self.channel, event)?,
            SettlementEvent::Effect(event) => self.apply_effect(&mut next, event)?,
            SettlementEvent::Clear(event) => self.apply_clear(&mut next, event)?,
            SettlementEvent::NativeControl(event) => self.apply_native_control(&mut next, event)?,
            #[cfg(unix)]
            SettlementEvent::SweepReplays(evidence) => {
                let mut restored = false;
                for (id, input) in &mut next.attempts {
                    if let Some((raw, digest, class)) = evidence.pastes.get(&id.key)
                        && let AttemptPhase::Keyed { frame, .. } = &mut input.phase
                        && frame.hash == FrameHash::Sha256(*raw)
                        && let Some(live) = &mut input.attribution
                        && live.planned_epoch < epoch
                        && matches!(live.key.attempt.provider.as_str(), "claude" | "codex")
                        && live.exact_frame_hash == hex::encode(raw)
                    {
                        frame.hash = FrameHash::Sha256(*digest);
                        live.exact_frame_hash = hex::encode(digest);
                        live.frame_class_hash.clone_from(class);
                        restored = true;
                    }
                }
                let draining = next.migration_drain.is_some();
                let State {
                    inputs, controls, ..
                } = &mut next;
                controls.sweep(&evidence, draining, |input| {
                    is_synthetic_headless_message_id_raw(*input) && !inputs.contains_key(input)
                }) || restored
            }
            SettlementEvent::CompactDrain => {
                next.migration_drain.is_some()
                    && next
                        .attempts
                        .values()
                        .any(|a| phase::obligation(&next.floor, a) == Obligation::Compressible)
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
        for (id, old) in &self.committed.attempts {
            if matches!(old.phase, AttemptPhase::Keyed { .. })
                && let Some(entry) = next.attempts.get(id)
                && let Some(outcome) = entry.phase.outcome()
                && let Some(live) = entry.live()
                && live.receipts.is_empty()
                && live.absorbed_membership.is_none()
            {
                if let Some(clear) = &next.clear
                    && let Some(episode) = &clear.fence().episode
                    && matches!(entry.phase.control(), Some(Control::Cancelled { .. }))
                    && (!clear.confirmed() && clear.covers(id)
                        || matches!(clear.host_result(), Some(Ended(_) | ExactEnd(_)))
                            && episode.target == live.key.attempt.target)
                {
                    tracing::debug!(channel_id = self.channel, user_msg_id = entry.ticket.input, status = ?outcome.disposition, "native membership receipt held");
                } else {
                    tracing::warn!(channel_id = self.channel, user_msg_id = entry.ticket.input, status = ?outcome.disposition, "native membership receipt held");
                }
            }
        }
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

    #[cfg(unix)]
    pub fn closed_notice(
        &self,
        origin: &crate::services::tui_o::writer::input_notices::NoticeOrigin,
        input: &str,
        command: Option<&str>,
    ) -> Result<bool, Refusal> {
        let current = &origin.record.source;
        for (source, rows) in &self.committed.floor.notices {
            if source.target["owner"] != origin.logical_session
                || source.target["execution_nonce"] != origin.execution_nonce
                || source.session_id != current.session_id
                || source.transcript != current.path
            {
                continue;
            }
            if source.file != [current.dev, current.ino] {
                return Err(Refusal::ForeignSource);
            }
            if std::iter::once(input).chain(command).any(|uuid| {
                rows.get(uuid)
                    .is_some_and(|offset| *offset <= origin.record.start)
            }) {
                return Ok(true);
            }
        }
        Ok(false)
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
        mut attribution: Option<Box<Attribution>>,
    ) -> Result<bool, Refusal> {
        if let Some(native) = &mut attribution {
            native.validate(&attempt, ticket)?;
            for source in native.sources_mut() {
                next.share_source(source);
            }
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
            && attempt
                .phase
                .effect()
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
            Command::CommitControl(Control::ClosedEpisode { .. })
                if next.controls.has_intent(id) =>
            {
                return Err(Refusal::ControlMismatch);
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
        #[cfg(unix)]
        let exact_cancel = self.native_control_result(id) == Some(NativeControlResult::Ended)
            || next.clear.as_ref().is_some_and(|clear| {
                !clear.confirmed()
                    && clear.fence().host.is_some()
                    && clear
                        .fence()
                        .episode
                        .as_ref()
                        .is_some_and(|episode| &episode.attempt == id)
            });
        #[cfg(not(unix))]
        let exact_cancel = false;
        let Some(phase) = current.apply(command, exact_cancel)? else {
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
            next.controls.retire(id);
        }
        let closed = matches!(phase, AttemptPhase::Retired { .. })
            .then(|| phase.source().map(|source| source.source.clone()))
            .flatten();
        if let Some(attempt) = next.attempts.get_mut(id) {
            attempt.phase = phase;
        }
        if let Some(source) = closed {
            phase::close_sealed_route(next, &source);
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
    fn live(&self) -> Option<&Attribution> {
        self.attribution.as_deref().filter(|a| a.channel.is_some())
    }

    fn originals(&self) -> impl Iterator<Item = u64> + '_ {
        std::iter::once(self.ticket.input).chain(
            self.attribution
                .iter()
                .flat_map(|a| a.originals())
                .filter(move |&input| input != self.ticket.input),
        )
    }
}

fn share_origin(
    source: &mut Source,
    origin: &std::sync::Arc<crate::domain::human_input::native_source::SourceOrigin>,
) {
    if matches!(source.target, SourceTarget::Known { .. })
        && source.transcript.as_os_str() == origin.transcript.as_os_str()
    {
        source.origin = origin.clone();
    }
}

impl Attribution {
    fn sources_mut(&mut self) -> impl Iterator<Item = &mut Source> {
        self.source
            .iter_mut()
            .chain(self.source_grant.iter_mut().map(|grant| &mut grant.source))
    }
}

impl State {
    fn share_source(&self, source: &mut Source) {
        let mut origins = self
            .attempts
            .values()
            .filter_map(Attempt::live)
            .flat_map(|live| {
                live.source
                    .iter()
                    .chain(live.source_grant.iter().map(|grant| &grant.source))
            });
        if let Some(held) = origins.find(|held| held.origin == source.origin) {
            share_origin(source, &held.origin);
        }
    }

    #[cfg(unix)]
    fn live_mut(&mut self, id: &AttemptId) -> Option<&mut Attribution> {
        let attribution = self.attempts.get_mut(id)?.attribution.as_mut()?;
        attribution.channel.is_some().then_some(attribution)
    }

    fn replays<'a>(
        &'a self,
        key: &'a AttemptRef,
        followers: &'a [QueueIdentity],
    ) -> impl Iterator<Item = (u64, Refusal)> + 'a {
        let members = std::iter::once(&key.identity).chain(followers);
        let originals = members.flat_map(|m| m.sources.iter().map(|s| s.message_id));
        originals.filter_map(|input| {
            let refusal = match self.check_floor(input) {
                Err(refusal) => refusal,
                Ok(()) if self.inputs.get(&input).is_some_and(InputRecord::sent) => {
                    Refusal::KeyAlreadyIssued
                }
                Ok(()) => return None,
            };
            Some((input, refusal))
        })
    }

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
            && phase::obligation(&state.floor, attempt) == Obligation::Debt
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

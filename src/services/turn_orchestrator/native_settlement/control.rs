use super::*;
use crate::domain::human_input::native_source::Episode;
use crate::services::turn_orchestrator::queued_head::v2_types::TargetIdentity;
use serde_json::Value;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearEpisode {
    pub attempt: AttemptId,
    pub episode: Episode,
    pub target: TargetIdentity,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearTargets {
    pub originals: BTreeSet<u64>,
    pub reservations: BTreeSet<AttemptId>,
    pub markers: BTreeSet<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SelectorExpectation {
    VerifiedAbsent,
    Captured(Value),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SelectorResult {
    Reset,
    VerifiedAbsent,
    Superseded,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClearHostResult {
    Ended(ClearEpisode),
    VerifiedAbsent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearFence {
    pub request: Uuid,
    pub epoch: u64,
    pub revision: u64,
    pub episode: Option<ClearEpisode>,
    pub targets: ClearTargets,
    pub selector: SelectorExpectation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearProgress {
    fence: ClearFence,
    published_revision: u64,
    cancelled: bool,
    removed: Option<ClearTargets>,
    selector: Option<SelectorResult>,
    host: Option<ClearHostResult>,
}

impl ClearProgress {
    pub fn fence(&self) -> &ClearFence {
        &self.fence
    }
    pub fn discarded(&self) -> Option<&BTreeSet<u64>> {
        self.removed.as_ref().map(|targets| &targets.originals)
    }

    pub fn selector_result(&self) -> Option<SelectorResult> {
        self.selector
    }

    pub fn confirmed(&self) -> bool {
        self.removed.is_some() && self.selector.is_some() && self.host.is_some()
    }

    pub(super) fn covers(&self, attempt: &AttemptId) -> bool {
        self.fence
            .episode
            .as_ref()
            .is_some_and(|owner| &owner.attempt == attempt)
            || self.fence.targets.reservations.contains(attempt)
    }

    pub(super) fn cancellation_won(&self, attempt: &AttemptId) -> bool {
        self.cancelled
            && self
                .fence
                .episode
                .as_ref()
                .is_some_and(|owner| &owner.attempt == attempt)
    }

    pub(super) fn withholds_wake(&self, attempt: &AttemptId) -> bool {
        !self.confirmed() || self.covers(attempt)
    }

    pub(super) fn protects_input(&self, input: u64) -> bool {
        self.fence.targets.originals.contains(&input)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClearPermit {
    request: Uuid,
    epoch: u64,
    published_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClearAck {
    Cancelled,
    Removed(ClearTargets),
    Selector(SelectorResult),
    Host(ClearHostResult),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClearEvent {
    Fence(Box<ClearFence>),
    Ack(ClearPermit, ClearAck),
}

impl ChannelSettlement {
    pub fn clear_fence(&self) -> Option<&ClearProgress> {
        self.committed.clear.as_ref()
    }

    pub fn clear_permit(&self) -> Option<ClearPermit> {
        self.clear_fence().map(|clear| ClearPermit {
            request: clear.fence.request,
            epoch: self.epoch,
            published_revision: clear.published_revision,
        })
    }

    pub fn clear_removal_ready(&self) -> bool {
        let Some(clear) = self.clear_fence() else {
            return false;
        };
        let Some(owner) = &clear.fence.episode else {
            return true;
        };
        let Some(input) = self.attempt(&owner.attempt) else {
            return false;
        };
        match &input.phase {
            AttemptPhase::OutcomeCommitted { outcome, .. }
                if outcome.disposition == Disposition::Executed =>
            {
                self.committed
                    .effects
                    .get(&owner.attempt)
                    .is_some_and(|debt| {
                        matches!(debt.next(), None | Some(EffectStep::QueueEligible))
                    })
            }
            AttemptPhase::OutcomeCommitted { outcome, .. }
                if outcome.disposition == Disposition::Cancelled =>
            {
                clear.cancelled
            }
            AttemptPhase::CleanupDone { .. } | AttemptPhase::Retired { .. } => true,
            _ => false,
        }
    }

    pub(super) fn apply_clear(&self, next: &mut State, event: ClearEvent) -> Result<bool, Refusal> {
        match event {
            ClearEvent::Fence(fence) => {
                if let Some(current) = &next.clear {
                    if current.fence.request == fence.request {
                        return if current.fence == *fence {
                            Ok(false)
                        } else {
                            Err(Refusal::ControlMismatch)
                        };
                    }
                    if !current.confirmed() {
                        return Err(Refusal::ControlMismatch);
                    }
                }
                if fence.request.is_nil()
                    || fence.epoch != self.epoch
                    || fence.revision != self.revision()
                    || fence.targets.originals.contains(&0)
                    || fence.targets.markers.contains(&0)
                {
                    return Err(Refusal::ControlMismatch);
                }
                if let Some(owner) = &fence.episode {
                    let attempt = next
                        .attempts
                        .get(&owner.attempt)
                        .ok_or(Refusal::UnknownAttempt)?;
                    if !attempt.attribution.as_deref().is_some_and(|attribution| {
                        attribution.owning_episode.as_ref() == Some(&owner.episode)
                            && attribution.key.attempt.target == owner.target
                            && !owner.target.execution_nonce.is_empty()
                    }) || attempt
                        .originals()
                        .any(|id| fence.targets.originals.contains(&id))
                        || fence.targets.reservations.contains(&owner.attempt)
                    {
                        return Err(Refusal::ControlMismatch);
                    }
                }
                if fence.episode.is_none()
                    && next.attempts.values().any(|input| {
                        input
                            .attribution
                            .as_ref()
                            .is_some_and(|a| a.owning_episode.is_some())
                            && input.phase.may_have_sent()
                            && (input.phase.unresolved()
                                || matches!(input.phase, AttemptPhase::OutcomeCommitted { .. }))
                    })
                {
                    return Err(Refusal::ControlMismatch);
                }
                for id in &fence.targets.reservations {
                    if !next.attempts.get(id).is_some_and(|input| {
                        matches!(
                            input.phase,
                            AttemptPhase::Planned { .. } | AttemptPhase::Bound { .. }
                        ) && input
                            .originals()
                            .all(|source| fence.targets.originals.contains(&source))
                    }) {
                        return Err(Refusal::ControlMismatch);
                    }
                }
                next.clear = Some(ClearProgress {
                    fence: *fence,
                    published_revision: self.issued.checked_add(1).ok_or(Refusal::OverBudget)?,
                    cancelled: false,
                    removed: None,
                    selector: None,
                    host: None,
                });
                Ok(true)
            }
            ClearEvent::Ack(permit, ack) => {
                if self.clear_permit() != Some(permit) {
                    return Err(Refusal::ControlMismatch);
                }
                let clear = next.clear.as_mut().ok_or(Refusal::ControlMismatch)?;
                match ack {
                    ClearAck::Cancelled => {
                        let exact = clear
                            .fence
                            .episode
                            .as_ref()
                            .and_then(|owner| self.attempt(&owner.attempt))
                            .is_some_and(|attempt| {
                                matches!(attempt.phase.control(), Some(Control::Cancelled { .. }))
                            });
                        if !exact {
                            return Err(Refusal::ControlMismatch);
                        }
                        Ok(!std::mem::replace(&mut clear.cancelled, true))
                    }
                    ClearAck::Removed(targets) => {
                        if targets != clear.fence.targets || !self.clear_removal_ready() {
                            return Err(Refusal::ControlMismatch);
                        }
                        record(&mut clear.removed, targets)
                    }
                    ClearAck::Selector(result) => {
                        if !self.clear_removal_ready()
                            || !matches!(
                                (&clear.fence.selector, result),
                                (
                                    SelectorExpectation::VerifiedAbsent,
                                    SelectorResult::VerifiedAbsent
                                ) | (
                                    SelectorExpectation::Captured(_),
                                    SelectorResult::Reset | SelectorResult::Superseded
                                )
                            )
                        {
                            return Err(Refusal::ControlMismatch);
                        }
                        record(&mut clear.selector, result)
                    }
                    ClearAck::Host(result) => {
                        if !match (&clear.fence.episode, &result) {
                            (None, ClearHostResult::VerifiedAbsent) => true,
                            (Some(expected), ClearHostResult::Ended(actual)) => expected == actual,
                            _ => false,
                        } {
                            return Err(Refusal::ControlMismatch);
                        }
                        record(&mut clear.host, result)
                    }
                }
            }
        }
    }
}

impl ChannelStore {
    pub async fn commit_clear(&mut self, event: ClearEvent) -> Result<Option<u64>, StoreError> {
        self.commit_event(SettlementEvent::Clear(event)).await
    }
}

fn record<T: PartialEq>(slot: &mut Option<T>, value: T) -> Result<bool, Refusal> {
    match slot {
        None => {
            *slot = Some(value);
            Ok(true)
        }
        Some(previous) if *previous == value => Ok(false),
        Some(_) => Err(Refusal::ControlMismatch),
    }
}

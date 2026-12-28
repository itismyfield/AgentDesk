use super::*;
use crate::domain::human_input::native_source::{Episode, Execution};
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
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub settled: BTreeSet<String>,
    pub markers: BTreeSet<u64>,
}

impl ClearTargets {
    pub fn idle_block(&self, queue: Option<(usize, bool)>, cancel_token: bool, episode: bool) -> Option<&'static str> {
        [
            (cancel_token, "cancel_token"),
            (queue != Some((0, false)), "v2_queue"),
            (episode, "episode"),
            (!self.originals.is_empty(), "originals"),
            (!self.markers.is_empty(), "markers"),
            (!self.reservations.is_empty(), "reservations"),
        ]
        .into_iter()
        .find_map(|(blocked, reason)| blocked.then_some(reason))
    }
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
    Ended(Box<ClearEpisode>),
    VerifiedAbsent,
    ExactEnd(Box<ClearHostTarget>),
    Superseded,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearHostTarget {
    pub locator: String,
    pub row: i64,
    pub execution: crate::db::dispatched_sessions::hosted_execution::HostedExecution,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearFence {
    pub request: Uuid,
    pub epoch: u64,
    pub revision: u64,
    pub episode: Option<ClearEpisode>,
    pub targets: ClearTargets,
    pub selector: SelectorExpectation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<crate::services::turn_orchestrator::queued_head::NativeQueueClear>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<ClearHostTarget>,
}

impl ClearFence {
    pub fn cancel_after_host(&self) -> bool {
        self.queue.is_some()
            && self.host.is_some()
            && self.episode.as_ref().is_some_and(|owner| {
                matches!(owner.target.execution(), Some(Execution::Hosted(_)))
                    && owner.episode.extra.contains_key("execution")
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearProgress {
    fence: ClearFence,
    published_revision: u64,
    cancelled: bool,
    removed: Option<ClearTargets>,
    selector: Option<SelectorResult>,
    host: Option<ClearHostResult>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    memory_applied: bool,
    #[serde(default)]
    effects_finished: bool,
}

impl ClearProgress {
    pub fn fence(&self) -> &ClearFence {
        &self.fence
    }
    pub fn discarded(&self) -> Option<&BTreeSet<u64>> {
        self.removed.as_ref().map(|targets| &targets.originals)
    }

    pub fn discarded_waiting(&self) -> Option<BTreeSet<u64>> {
        let discarded = self.discarded()?;
        Some(match &self.fence.queue {
            Some(queue) => queue.waiting(),
            None => discarded.clone(),
        })
    }

    pub fn host_result(&self) -> Option<&ClearHostResult> {
        self.host.as_ref()
    }

    pub fn memory_applied(&self) -> bool {
        self.memory_applied
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled
    }

    #[cfg(unix)]
    pub(super) fn validate_selector_scope(
        &self,
        namespace: &str,
        channel: u64,
    ) -> Result<(), &'static str> {
        use crate::db::dispatched_sessions::rotation_selector::SelectorSnapshot;
        let SelectorExpectation::Captured(value) = &self.fence.selector else {
            return Ok(());
        };
        let selector = serde_json::from_value::<SelectorSnapshot>(value.clone())
            .map_err(|_| "native boot selector invalid")?;
        match namespace.split_once('/') {
            Some((provider, token)) if selector.matches_scope(provider, token, channel) => Ok(()),
            _ => Err("native boot selector scope mismatch"),
        }
    }

    pub fn selector_result(&self) -> Option<SelectorResult> {
        self.selector
    }

    pub fn confirmed(&self) -> bool {
        self.removed.is_some()
            && self.selector.is_some()
            && self.host.is_some()
            && (self.fence.queue.is_none()
                || self.memory_applied && (self.fence.episode.is_none() || self.effects_finished))
    }

    fn owns_episode(&self, attempt: &AttemptId) -> bool {
        self.fence
            .episode
            .as_ref()
            .is_some_and(|owner| &owner.attempt == attempt)
    }

    pub(super) fn covers(&self, attempt: &AttemptId) -> bool {
        self.owns_episode(attempt) || self.fence.targets.reservations.contains(attempt)
    }

    pub(super) fn cancellation_won(&self, attempt: &AttemptId) -> bool {
        self.cancelled && self.owns_episode(attempt)
    }

    pub(super) fn holds_cancel_effect(&self, attempt: &AttemptId) -> bool {
        self.fence.queue.is_some() && !self.memory_applied && self.owns_episode(attempt)
    }

    pub(super) fn finished_effects(&mut self, attempt: &AttemptId) {
        self.effects_finished |= self.owns_episode(attempt);
    }

    pub(super) fn withholds_wake(&self, attempt: &AttemptId) -> bool {
        !self.confirmed() || self.covers(attempt)
    }

    pub(super) fn protects_input(&self, input: u64) -> bool {
        !self.confirmed() && self.fence.targets.originals.contains(&input)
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
    MemoryApplied,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClearEvent {
    Fence(Box<ClearFence>),
    Ack(ClearPermit, ClearAck),
}

impl ChannelSettlement {
    pub fn held_recovery_candidates(&self, kind: &str) -> Vec<(AttemptId, OriginalGroup, bool)> {
        self.attempts()
            .filter_map(|(id, input)| {
                let attr = input.attribution.as_ref()?;
                attr.key.attempt.target.execution()?;
                let cancel = match input.phase {
                    AttemptPhase::Keyed { .. } => true,
                    AttemptPhase::Receipted { .. } if attr.owning_episode.is_none() => true,
                    AttemptPhase::OutcomeCommitted { .. } => false,
                    _ => return None,
                };
                (attr.key.attempt.provider == kind)
                    .then(|| (id.clone(), attr.original_group(), cancel))
            })
            .collect()
    }

    pub fn clear_fence(&self) -> Option<&ClearProgress> {
        self.committed.clear.as_ref()
    }

    pub(super) fn unconfirmed_clear(&self) -> Option<&ClearProgress> {
        self.clear_fence().filter(|clear| !clear.confirmed())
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
            phase if phase.unresolved() && phase.may_have_sent() => clear.fence.cancel_after_host(),
            AttemptPhase::OutcomeCommitted { outcome, .. } if outcome.disposition.ran() => input
                .phase
                .effect()
                .is_some_and(|debt| matches!(debt.next(), None | Some(EffectStep::QueueEligible))),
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
                    || fence.queue.as_ref().is_some_and(|queue| {
                        queue.originals() != fence.targets.originals
                            || queue.markers() != fence.targets.markers
                    })
                    || fence.host.as_ref().is_some_and(|host| {
                        host.row <= 0
                            || host.locator.is_empty()
                            || host.execution.owner.channel_id != self.channel.to_string()
                            || fence.episode.as_ref().is_some_and(|episode| {
                                host.execution.execution_nonce != episode.target.execution_nonce
                            })
                    })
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
                            && input.phase.awaits_native_clear()
                    })
                {
                    return Err(Refusal::ControlMismatch);
                }
                for nonce in &fence.targets.settled {
                    let proven = next.attempts.iter().any(|(id, a)| {
                        id.key == *nonce
                            && matches!(
                                a.phase,
                                AttemptPhase::CleanupDone { .. } | AttemptPhase::Retired { .. }
                            )
                            && a.attribution
                                .as_ref()
                                .zip(fence.queue.as_ref())
                                .is_some_and(|(attr, q)| q.captures(&attr.original_group()))
                    });
                    if !proven {
                        return Err(Refusal::ControlMismatch);
                    }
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
                    memory_applied: false,
                    effects_finished: false,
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
                        if !record(&mut clear.removed, targets.clone())? {
                            return Ok(false);
                        }
                        for id in &targets.reservations {
                            self.transition(next, id, &Command::MarkAbandoned, Origin::Effect)?;
                        }
                        next.controls.exact_queued_cancel.extend(targets.originals);
                        Ok(true)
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
                            (None, ClearHostResult::VerifiedAbsent) => clear.fence.host.is_none(),
                            (Some(expected), ClearHostResult::Ended(actual)) => {
                                expected == actual.as_ref() && clear.fence.host.is_none()
                            }
                            (_, ClearHostResult::ExactEnd(host)) => {
                                clear.selector != Some(SelectorResult::Superseded)
                                    && clear.fence.host.as_ref() == Some(host.as_ref())
                            }
                            (_, ClearHostResult::Superseded) => {
                                clear.selector == Some(SelectorResult::Superseded)
                                    && clear.fence.host.is_some()
                            }
                            _ => false,
                        } {
                            return Err(Refusal::ControlMismatch);
                        }
                        record(&mut clear.host, result)
                    }
                    ClearAck::MemoryApplied => {
                        if clear.fence.queue.is_none()
                            || clear.host.is_none()
                            || clear.removed.is_none()
                            || clear.selector.is_none()
                        {
                            return Err(Refusal::ControlMismatch);
                        }
                        Ok(!std::mem::replace(&mut clear.memory_applied, true))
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
mod stop_contract {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    use serde::{Deserialize, Serialize};

    use super::super::{
        AttemptId, AttemptPhase, ChannelSettlement, ChannelStore, Command, Origin, Refusal,
        SettlementEvent, State, StoreError, Ticket,
    };
    use crate::domain::human_input::native_source::Episode;
    use crate::services::provider::CancelToken;
    #[cfg(unix)]
    use crate::services::turn_orchestrator::queued_head::v2_types::ReplayEvidence;
    use crate::services::turn_orchestrator::{
        ChannelMailboxSnapshot, queued_head::v2_types::AttemptRef,
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub enum NativeControlKind {
        Cancel,
        Stop,
        Terminate,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub enum NativeControlResult {
        InterruptAccepted,
        Ended,
        ProviderAlive,
        Unconfirmed,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ControlFence {
        channel: u64,
        attempt: AttemptId,
        ticket: Ticket,
        binding: AttemptRef,
        episode: Option<Episode>,
    }

    impl ControlFence {
        pub fn execution_nonce(&self) -> &str {
            &self.binding.attempt.target.execution_nonce
        }

        pub fn episode(&self) -> Option<&Episode> {
            self.episode.as_ref()
        }

        fn actor<'a>(
            &self,
            snapshot: &'a ChannelMailboxSnapshot,
        ) -> Option<Option<&'a Arc<CancelToken>>> {
            let Some(actor) = snapshot.cancel_token.as_ref() else {
                return snapshot.active_user_message_id.is_none().then_some(None);
            };
            let episode = self.episode()?;
            let nonce = Some(episode.turn_nonce.as_str());
            (snapshot.active_user_message_id.map(|id| id.get()) == Some(episode.user_message_id)
                && snapshot.active_turn_nonce.as_deref() == nonce
                && actor.turn_nonce() == nonce)
                .then_some(Some(actor))
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct NativeIntent {
        fence: ControlFence,
        kind: NativeControlKind,
        claim: Option<(u64, u64)>,
        result: Option<NativeControlResult>,
    }

    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub(crate) struct NativeControls {
        pub(super) exact_queued_cancel: BTreeSet<u64>,
        #[serde(with = "super::super::store::pairs")]
        active: BTreeMap<AttemptId, NativeIntent>,
    }

    impl NativeControls {
        pub fn is_empty(&self) -> bool {
            self.active.is_empty() && self.exact_queued_cancel.is_empty()
        }

        pub fn cancelled(&self, input: u64) -> bool {
            self.exact_queued_cancel.contains(&input)
        }

        pub fn refuse_replay(&mut self, input: u64) {
            self.exact_queued_cancel.insert(input);
        }

        #[cfg(unix)]
        pub fn sweep(
            &mut self,
            evidence: &ReplayEvidence,
            draining: bool,
            swept: impl Fn(&u64) -> bool,
        ) -> bool {
            let held = self.exact_queued_cancel.len();
            self.exact_queued_cancel
                .retain(|id| !swept(id) || evidence.held.contains(id));
            let kept = self.exact_queued_cancel.len();
            if !draining {
                let delivered = evidence.settled.iter().copied().filter(swept);
                self.exact_queued_cancel.extend(delivered);
            }
            kept != held || self.exact_queued_cancel.len() != kept
        }

        pub(in crate::services::turn_orchestrator::native_settlement) fn has_intent(
            &self,
            attempt: &AttemptId,
        ) -> bool {
            self.active.contains_key(attempt)
        }

        pub fn retire(&mut self, attempt: &AttemptId) {
            self.active.remove(attempt);
        }

        pub fn size(&self) -> usize {
            if self.is_empty() {
                return 0;
            }
            serde_json::to_vec(self).map_or(usize::MAX, |encoded| encoded.len())
        }

        pub fn retain(
            &mut self,
            input_fence: u64,
            live_input: impl Fn(u64) -> bool,
            live_attempt: impl Fn(&AttemptId) -> bool,
        ) {
            self.exact_queued_cancel
                .retain(|&id| id > input_fence || live_input(id));
            self.active.retain(|attempt, _| live_attempt(attempt));
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct NativeControlEvent(Transition);

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Transition {
        Queue {
            attempt: AttemptId,
            reservation: AttemptRef,
            originals: BTreeSet<u64>,
            revision: u64,
        },
        Intent {
            fence: ControlFence,
            kind: NativeControlKind,
            revision: u64,
        },
        Claim {
            fence: ControlFence,
            revision: u64,
        },
        Result {
            fence: ControlFence,
            claim: (u64, u64),
            result: NativeControlResult,
        },
    }

    pub struct NativeControlPermit {
        fence: ControlFence,
        kind: NativeControlKind,
        claim: (u64, u64),
        actor: Option<Arc<CancelToken>>,
    }

    impl NativeControlPermit {
        pub fn authorize(
            &self,
            owner: &ChannelSettlement,
            observed: &ControlFence,
            current: &ChannelMailboxSnapshot,
        ) -> Result<(), Refusal> {
            (self.holds(owner, observed, current) && owner.pending.is_none())
                .then_some(())
                .ok_or(Refusal::ForeignSource)
        }

        fn holds(
            &self,
            owner: &ChannelSettlement,
            observed: &ControlFence,
            current: &ChannelMailboxSnapshot,
        ) -> bool {
            owner.unconfirmed_clear().is_none()
                && *observed == self.fence
                && self
                    .fence
                    .actor(current)
                    .is_some_and(|actor| match (actor, &self.actor) {
                        (Some(current), Some(claimed)) => Arc::ptr_eq(current, claimed),
                        (None, None) => true,
                        _ => false,
                    })
                && owner
                    .current_claim(&self.fence, self.claim)
                    .is_some_and(|intent| intent.kind == self.kind && intent.result.is_none())
        }

        pub fn confirm(self, result: NativeControlResult) -> SettlementEvent {
            SettlementEvent::NativeControl(NativeControlEvent(Transition::Result {
                fence: self.fence,
                claim: self.claim,
                result,
            }))
        }

        pub fn perform(
            self,
            owner: &ChannelSettlement,
            observed: &ControlFence,
            current: &ChannelMailboxSnapshot,
            foreground: impl FnOnce(&ControlFence) -> bool,
            effect: impl FnOnce(&ControlFence, NativeControlKind) -> NativeControlResult,
        ) -> Result<SettlementEvent, Refusal> {
            if !self.holds(owner, observed, current) {
                return Err(Refusal::ForeignSource);
            }
            let result = if owner.pending.is_some()
                || (self.kind == NativeControlKind::Stop && !foreground(&self.fence))
            {
                NativeControlResult::Unconfirmed
            } else {
                effect(&self.fence, self.kind)
            };
            Ok(self.confirm(result))
        }
    }

    impl ChannelStore {
        pub async fn commit_native_control(
            &mut self,
            event: SettlementEvent,
        ) -> Result<(), StoreError> {
            if !matches!(event, SettlementEvent::NativeControl(_)) {
                return Err(StoreError::Refused(Refusal::ControlMismatch));
            }
            self.commit_event(event).await.map(|_| ())
        }

        pub async fn claim_native_control(
            &mut self,
            fence: &ControlFence,
            current: &ChannelMailboxSnapshot,
        ) -> Result<NativeControlPermit, StoreError> {
            let refused = || StoreError::Refused(Refusal::ForeignSource);
            let owner = self.settlement();
            let actor = fence.actor(current).ok_or_else(refused)?.cloned();
            let active = &owner.committed.controls.active;
            let kind = active.get(&fence.attempt).ok_or_else(refused)?.kind;
            let epoch = owner.epoch();
            let event = NativeControlEvent(Transition::Claim {
                fence: fence.clone(),
                revision: owner.revision(),
            });
            self.commit_new(epoch, SettlementEvent::NativeControl(event))
                .await?;
            Ok(NativeControlPermit {
                fence: fence.clone(),
                kind,
                claim: (epoch, self.settlement().revision()),
                actor,
            })
        }
    }

    impl ChannelSettlement {
        pub fn control_fence(&self, id: &AttemptId) -> Option<ControlFence> {
            self.stop_fence(id).filter(|fence| fence.episode.is_some())
        }

        pub fn stop_fence(&self, id: &AttemptId) -> Option<ControlFence> {
            self.fence_in(&self.committed, id)
        }

        fn fence_in(&self, state: &State, id: &AttemptId) -> Option<ControlFence> {
            (self.fence_of(state, id)).filter(|_| state.attempts[id].phase.unresolved())
        }

        fn fence_of(&self, state: &State, id: &AttemptId) -> Option<ControlFence> {
            let attempt = state.attempts.get(id)?;
            let attr = attempt.attribution.as_ref()?;
            let target = &attr.key.attempt.target;
            let owned = match &attr.owning_episode {
                Some(e) => !e.turn_nonce.is_empty(),
                None => attr.key.attempt.provider == "codex" && !attr.receipts.is_empty(),
            };
            (owned
                && attempt.phase.may_have_sent()
                && !target.host.is_empty()
                && !target.owner.is_empty()
                && !target.root.is_empty()
                && !target.execution_nonce.is_empty())
            .then(|| ControlFence {
                channel: self.channel,
                attempt: id.clone(),
                ticket: attempt.ticket,
                binding: attr.key.clone(),
                episode: attr.owning_episode.clone(),
            })
        }

        fn claimed(&self, state: &State, fence: &ControlFence, claim: (u64, u64)) -> bool {
            claim.0 == self.epoch()
                && claim.1 <= state.revision
                && self.fence_of(state, &fence.attempt).as_ref() == Some(fence)
                && (state.controls.active.get(&fence.attempt))
                    .is_none_or(|held| held.fence == *fence && held.claim == Some(claim))
        }

        fn current_claim(&self, fence: &ControlFence, claim: (u64, u64)) -> Option<&NativeIntent> {
            let state = &self.committed;
            let held = state.controls.active.get(&fence.attempt)?;
            let live = state.attempts.get(&fence.attempt)?.phase.unresolved();
            (live && self.claimed(state, fence, claim)).then_some(held)
        }

        pub fn request_native_control(
            &self,
            fence: ControlFence,
            current: &ChannelMailboxSnapshot,
            kind: NativeControlKind,
        ) -> Result<SettlementEvent, Refusal> {
            fence.actor(current).ok_or(Refusal::ForeignSource)?;
            Ok(SettlementEvent::NativeControl(NativeControlEvent(
                Transition::Intent {
                    fence,
                    kind,
                    revision: self.revision(),
                },
            )))
        }

        pub fn cancel_queued_reservation(
            &self,
            attempt: AttemptId,
            reservation: AttemptRef,
            originals: BTreeSet<u64>,
        ) -> SettlementEvent {
            SettlementEvent::NativeControl(NativeControlEvent(Transition::Queue {
                attempt,
                reservation,
                originals,
                revision: self.revision(),
            }))
        }

        pub fn native_control_result(&self, id: &AttemptId) -> Option<NativeControlResult> {
            self.committed.controls.active.get(id)?.result
        }

        pub fn native_control_ends(&self, id: &AttemptId) -> bool {
            let active = &self.committed.controls.active;
            active.get(id).is_some_and(|held| match held.result {
                Some(result) => result == NativeControlResult::Ended,
                None => {
                    held.kind == NativeControlKind::Terminate
                        && held.claim.is_some_and(|(epoch, _)| epoch == self.epoch())
                }
            })
        }

        pub(in crate::services::turn_orchestrator::native_settlement) fn apply_native_control(
            &self,
            next: &mut State,
            event: NativeControlEvent,
        ) -> Result<bool, Refusal> {
            use NativeControlKind::{Cancel, Stop, Terminate};
            use NativeControlResult::{Ended, InterruptAccepted};
            use Transition::*;
            if next.clear.as_ref().is_some_and(|clear| !clear.confirmed())
                && !matches!(&event, NativeControlEvent(Result { .. }))
            {
                return Err(Refusal::ForeignSource);
            }
            match event.0 {
                Queue {
                    attempt,
                    reservation,
                    originals,
                    revision,
                } => {
                    let held = next.attempts.get(&attempt).ok_or(Refusal::UnknownAttempt)?;
                    let exact = held
                        .attribution
                        .as_ref()
                        .is_some_and(|attribution| attribution.key == reservation)
                        && held.originals().collect::<BTreeSet<_>>() == originals;
                    if !exact {
                        return Err(Refusal::ForeignSource);
                    }
                    if matches!(held.phase, AttemptPhase::Abandoned { .. })
                        && originals.iter().all(|&id| next.controls.cancelled(id))
                    {
                        return Ok(false);
                    }
                    if revision != next.revision
                        || !matches!(
                            held.phase,
                            AttemptPhase::Planned { .. } | AttemptPhase::Bound { .. }
                        )
                        || next.attempts.iter().any(|(other_id, other)| {
                            other_id != &attempt
                                && other.phase.may_have_sent()
                                && other.originals().any(|id| originals.contains(&id))
                        })
                    {
                        return Err(Refusal::ForeignSource);
                    }
                    self.transition(next, &attempt, &Command::MarkAbandoned, Origin::Live)?;
                    next.controls.exact_queued_cancel.extend(originals);
                    Ok(true)
                }
                Intent {
                    fence,
                    kind,
                    revision,
                } => {
                    if let Some(held) = next.controls.active.get(&fence.attempt) {
                        if held.fence == fence && held.kind == kind {
                            return Ok(false);
                        }
                        if held.fence != fence
                            || !matches!(
                                (held.kind, kind),
                                (Cancel, Stop | Terminate) | (Stop, Terminate)
                            )
                            || held.result == Some(Ended)
                        {
                            return Err(Refusal::ForeignSource);
                        }
                    }
                    if self.fence_in(next, &fence.attempt).as_ref() != Some(&fence)
                        || revision != next.revision
                        || (fence.episode.is_none() && kind != Stop)
                    {
                        return Err(Refusal::ForeignSource);
                    }
                    let id = fence.attempt.clone();
                    next.controls.active.insert(
                        id,
                        NativeIntent {
                            fence,
                            kind,
                            claim: None,
                            result: None,
                        },
                    );
                    Ok(true)
                }
                Claim { fence, revision } => {
                    if self.fence_in(next, &fence.attempt).as_ref() != Some(&fence)
                        || revision != next.revision
                    {
                        return Err(Refusal::ForeignSource);
                    }
                    let held = (next.controls.active.get_mut(&fence.attempt))
                        .ok_or(Refusal::UnknownAttempt)?;
                    if held.fence != fence
                        || held.kind == Cancel
                        || held.result == Some(Ended)
                        || (held.result.is_none()
                            && held.claim.is_some_and(|(epoch, _)| epoch == self.epoch()))
                    {
                        return Err(Refusal::ForeignSource);
                    }
                    held.claim = Some((
                        self.epoch(),
                        self.issued.checked_add(1).ok_or(Refusal::OverBudget)?,
                    ));
                    held.result = None;
                    Ok(true)
                }
                Result {
                    fence,
                    claim,
                    result,
                } => {
                    if !self.claimed(next, &fence, claim) {
                        return Err(Refusal::ForeignSource);
                    }
                    if !next.attempts[&fence.attempt].phase.unresolved() {
                        return Ok(false);
                    }
                    let held = (next.controls.active.get_mut(&fence.attempt))
                        .ok_or(Refusal::ForeignSource)?;
                    if held.result.is_none()
                        && matches!(
                            (held.kind, result),
                            (Cancel, _) | (Stop, Ended) | (Terminate, InterruptAccepted)
                        )
                    {
                        return Err(Refusal::ForeignSource);
                    }
                    super::record(&mut held.result, result).map_err(|_| Refusal::OutcomeFixed)
                }
            }
        }
    }
}

pub(super) use stop_contract::NativeControls;
pub use stop_contract::{
    ControlFence, NativeControlEvent, NativeControlKind, NativeControlPermit, NativeControlResult,
};

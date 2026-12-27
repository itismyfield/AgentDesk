use super::*;
use crate::domain::human_input::native_source::{Episode, Execution};
use crate::services::tui_input::input_key::is_real_discord_message_id_value;
use crate::services::turn_orchestrator::queued_head::v2_types::TargetIdentity;
use chrono::{DateTime, Utc};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffectReason {
    Outcome,
    ClassifierRefused {
        notice_key: String,
    },
    OperatorReleased {
        hold_bound_notice: Option<uuid::Uuid>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectCapture {
    pub row: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joined: Vec<AttemptId>,
    pub origins: Vec<String>,
    pub confirmed_at: DateTime<Utc>,
    pub reason: EffectReason,
}

fn delivery_primary(attr: &Attribution) -> Option<u64> {
    attr.owning_episode
        .as_ref()
        .map(|e| e.user_message_id)
        .or_else(|| {
            std::iter::once(attr.key.identity.primary)
                .chain(attr.originals())
                .find(|id| is_real_discord_message_id_value(*id))
        })
}

impl TargetIdentity {
    pub fn execution(&self) -> Option<Execution<'_>> {
        Execution::target(&self.host, Some(&self.owner), &self.execution_nonce)
    }
}

impl EffectCapture {
    fn stopped(&self, outcome: Outcome, cleared: bool) -> bool {
        matches!(
            outcome.disposition,
            Disposition::Cancelled | Disposition::Withdrawn
        ) && self.reason == EffectReason::Outcome
            && (cleared || self.proof.is_some())
    }

    fn validate(&self, channel: u64, input: &Attempt, outcome: Outcome) -> Result<(), Refusal> {
        let attribution = input.attribution.as_ref().ok_or(Refusal::EffectMismatch)?;
        match (&attribution.owning_episode, &self.row) {
            (Some(episode), Some(row)) => {
                let target = &attribution.key.attempt.target;
                if target
                    .execution()
                    .is_none_or(|execution| !execution.matches_row(row))
                    || row["provider"].as_str() != Some(attribution.key.attempt.provider.as_str())
                    || row["channel_id"].as_u64() != Some(channel)
                    || row["user_msg_id"].as_u64() != Some(episode.user_message_id)
                    || row["born_generation"].as_u64() != Some(episode.generation)
                    || row["turn_nonce"].as_str() != Some(episode.turn_nonce.as_str())
                    || (target.host == "tmux"
                        && attribution.source.as_ref().is_some_and(|source| {
                            row["session_id"] != source.session_id
                                || row["output_path"].as_str() != source.transcript.to_str()
                        }))
                    || row["save_generation"].as_u64().is_none()
                    || row["updated_at"].as_str().is_none_or(str::is_empty)
                {
                    return Err(Refusal::EffectMismatch);
                }
            }
            (Some(episode), None)
                if episode.user_message_id == attribution.key.identity.primary
                    && attribution.key.attempt.target.execution().is_some()
                    && match episode.extra.get("execution") {
                        Some(ctx) => {
                            ctx["started_at"].as_str().is_some_and(|s| !s.is_empty())
                                && ctx["input_origin_ids"].is_array()
                        }
                        None => {
                            outcome.disposition == Disposition::Cancelled && self.origins.is_empty()
                        }
                    } => {}
            (None, None) if self.origins.is_empty() => {}
            _ => return Err(Refusal::EffectMismatch),
        }
        if matches!(&self.reason, EffectReason::OperatorReleased { .. })
            && (outcome.disposition != Disposition::OperatorReleased || self.row.is_none())
        {
            return Err(Refusal::EffectMismatch);
        }
        if let EffectReason::ClassifierRefused { notice_key } = &self.reason
            && (attribution.key.attempt.provider != "claude"
                || outcome.disposition != Disposition::Cancelled
                || notice_key
                    .strip_suffix("#safety_classifier")
                    .is_none_or(str::is_empty))
        {
            return Err(Refusal::EffectMismatch);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffectStep {
    WithdrawalNotice,
    CloseRefusal,
    TerminalReceipt,
    Projection,
    ReleaseLease,
    QueueEligible,
    ObserveAck,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectConfirmation {
    Done,
    ProjectionRetired,
    ProjectionSuperseded,
    LeaseReleased,
    LeaseSuperseded,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    epoch: u64,
    revision: u64,
    digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectClaim {
    attempt: AttemptId,
    channel: u64,
    episode: Option<Episode>,
    ticket: Ticket,
    superseded: bool,
    target: TargetIdentity,
    step: EffectStep,
    outcome: Outcome,
    capture: EffectCapture,
    outcome_revision: u64,
    stamp: Stamp,
}

impl EffectClaim {
    pub fn attempt(&self) -> &AttemptId {
        &self.attempt
    }

    pub fn channel(&self) -> u64 {
        self.channel
    }

    pub fn episode(&self) -> Option<&Episode> {
        self.episode.as_ref()
    }

    pub fn target(&self) -> &TargetIdentity {
        &self.target
    }

    pub fn capture(&self) -> &EffectCapture {
        &self.capture
    }

    pub fn outcome(&self) -> Outcome {
        self.outcome
    }

    pub fn step(&self) -> EffectStep {
        self.step
    }

    pub fn ticket(&self) -> Ticket {
        self.ticket
    }

    pub fn superseded(&self) -> bool {
        self.superseded
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectDebt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capture: Option<EffectCapture>,
    capture_digest: String,
    reason: EffectReason,
    primary: bool,
    outcome: Outcome,
    outcome_revision: u64,
    next: Option<EffectStep>,
    claim: Option<Stamp>,
    superseded: bool,
}

impl EffectDebt {
    pub fn next(&self) -> Option<EffectStep> {
        self.next
    }

    fn digest(&self, id: &AttemptId, channel: u64, attempt: &Attempt) -> Result<String, Refusal> {
        let bytes = serde_json::to_vec(&(
            id,
            channel,
            &attempt.attribution,
            self.outcome,
            self.outcome_revision,
            &self.capture_digest,
        ))
        .map_err(|_| Refusal::EffectMismatch)?;
        Ok(blake3::hash(&bytes).to_hex().to_string())
    }
}

fn capture_digest(capture: &EffectCapture) -> Result<String, Refusal> {
    let bytes = serde_json::to_vec(capture).map_err(|_| Refusal::EffectMismatch)?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectEvent {
    Run {
        attempt: AttemptId,
        command: Command,
        capture: Box<EffectCapture>,
        peers: Vec<(AttemptId, Command, EffectCapture)>,
    },
    Outcome {
        attempt: AttemptId,
        command: Command,
        capture: Box<EffectCapture>,
    },
    Claim(AttemptId),
    Ack(Box<EffectClaim>, EffectConfirmation),
}

impl EffectEvent {
    pub(super) fn attempt(&self) -> &AttemptId {
        match self {
            Self::Run { attempt, .. } | Self::Outcome { attempt, .. } | Self::Claim(attempt) => {
                attempt
            }
            Self::Ack(claim, _) => claim.attempt(),
        }
    }
}

impl AttemptPhase {
    pub(super) fn effect(&self) -> Option<&EffectDebt> {
        match self {
            Self::OutcomeCommitted { effect, .. } | Self::CleanupDone { effect, .. } => {
                effect.as_deref()
            }
            _ => None,
        }
    }

    pub(super) fn set_effect(&mut self, debt: EffectDebt) -> Result<(), Refusal> {
        match self {
            Self::OutcomeCommitted {
                effect, outcome, ..
            }
            | Self::CleanupDone {
                effect, outcome, ..
            } if effect.is_none() && *outcome == debt.outcome => {
                *effect = Some(Box::new(debt));
                Ok(())
            }
            _ => Err(Refusal::EffectMismatch),
        }
    }
}

impl Attempt {
    fn effect_mut(&mut self) -> Result<&mut EffectDebt, Refusal> {
        match &mut self.phase {
            AttemptPhase::OutcomeCommitted {
                effect: Some(effect),
                ..
            } => Ok(effect),
            _ => Err(Refusal::EffectMismatch),
        }
    }
}

impl State {
    pub(super) fn effects(&self) -> impl Iterator<Item = (&AttemptId, &EffectDebt)> {
        self.attempts
            .iter()
            .filter_map(|(id, input)| Some((id, input.phase.effect()?)))
    }
}

impl ChannelSettlement {
    pub fn pending_effects(&self) -> impl Iterator<Item = (&AttemptId, &EffectDebt)> {
        self.committed
            .effects()
            .filter(|(_, debt)| debt.next.is_some())
    }

    pub(super) fn apply_effect(
        &self,
        next: &mut State,
        event: EffectEvent,
    ) -> Result<bool, Refusal> {
        let revision = self.issued.checked_add(1).ok_or(Refusal::OverBudget)?;
        match event {
            EffectEvent::Run {
                attempt,
                command,
                capture,
                peers,
            } => {
                if !capture.joined.iter().eq(peers.iter().map(|(id, _, _)| id)) {
                    return Err(Refusal::EffectMismatch);
                }
                let mut changed =
                    self.apply_outcome(next, attempt, command, *capture, revision, false)?;
                for (attempt, command, capture) in peers {
                    changed |=
                        self.apply_outcome(next, attempt, command, capture, revision, true)?;
                }
                Ok(changed)
            }
            EffectEvent::Outcome {
                attempt,
                command,
                capture,
            } => self.apply_outcome(next, attempt, command, *capture, revision, false),
            EffectEvent::Claim(attempt) => {
                if !self.effect_ready(&attempt) {
                    return Ok(false);
                }
                let input = next
                    .attempts
                    .get_mut(&attempt)
                    .ok_or(Refusal::UnknownAttempt)?;
                let debt = input.phase.effect().ok_or(Refusal::EffectMismatch)?;
                if debt.next.is_none()
                    || debt
                        .claim
                        .as_ref()
                        .is_some_and(|claim| claim.epoch == self.epoch)
                {
                    return Ok(false);
                }
                let stamp = Stamp {
                    epoch: self.epoch,
                    revision,
                    digest: debt.digest(&attempt, self.channel, input)?,
                };
                input.effect_mut()?.claim = Some(stamp);
                Ok(true)
            }
            EffectEvent::Ack(claim, confirmation) => {
                let id = &claim.attempt;
                if self.effect_claim(id).as_ref() != Some(claim.as_ref()) {
                    return Err(Refusal::EffectMismatch);
                }
                let debt = next
                    .attempts
                    .get_mut(id)
                    .ok_or(Refusal::UnknownAttempt)?
                    .effect_mut()?;
                use EffectConfirmation::*;
                use EffectStep::*;
                debt.next = match (claim.step, confirmation) {
                    (ObserveAck, Done) => None,
                    (QueueEligible, Done) => {
                        debt.superseded |= next
                            .clear
                            .as_ref()
                            .is_some_and(|clear| clear.withholds_wake(id));
                        None
                    }
                    (WithdrawalNotice | CloseRefusal, Done) => Some(if debt.primary {
                        TerminalReceipt
                    } else {
                        ObserveAck
                    }),
                    (TerminalReceipt, Done) => Some(Projection),
                    (Projection, ProjectionRetired | ProjectionSuperseded) => {
                        debt.superseded = confirmation == ProjectionSuperseded;
                        Some(ReleaseLease)
                    }
                    (ReleaseLease, LeaseReleased | LeaseSuperseded) => {
                        debt.superseded |= confirmation == LeaseSuperseded;
                        (!debt.superseded
                            && next
                                .clear
                                .as_ref()
                                .is_none_or(|clear| !clear.withholds_wake(id)))
                        .then_some(QueueEligible)
                    }
                    _ => return Err(Refusal::EffectMismatch),
                };
                debt.claim = None;
                let done = debt.next.is_none();
                if done {
                    debt.capture = None;
                }
                let ran = claim.outcome.disposition.ran();
                if matches!(claim.step, TerminalReceipt | ObserveAck) {
                    let primary = match claim.step {
                        TerminalReceipt => Some(
                            claim
                                .episode()
                                .ok_or(Refusal::EffectMismatch)?
                                .user_message_id,
                        ),
                        _ => next
                            .attempts
                            .get(id)
                            .and_then(|entry| delivery_primary(entry.attribution.as_ref()?)),
                    };
                    let delivery = primary
                        .and_then(|key| next.deliveries.get(&key))
                        .map(|debt| &debt.delivery)
                        .filter(|d| {
                            d.evidence == id.key && d.execution == claim.target.execution_nonce
                        });
                    if let Some(delivery) = delivery {
                        next.delivery_event(
                            self.channel,
                            DeliveryEvent::Receipt(delivery.clone()),
                        )?;
                    } else if ran && claim.step == TerminalReceipt {
                        return Err(Refusal::EffectMismatch);
                    }
                }
                if claim.step == WithdrawalNotice {
                    self.transition(next, id, &Command::AckWithdrawalNotice, Origin::Effect)?;
                }
                if done {
                    self.transition(next, id, &Command::AckCleanup, Origin::Effect)?;
                    if let Some(clear) = next.clear.as_mut() {
                        clear.finished_effects(id);
                    }
                }
                Ok(true)
            }
        }
    }

    fn apply_outcome(
        &self,
        next: &mut State,
        attempt: AttemptId,
        command: Command,
        capture: EffectCapture,
        revision: u64,
        covered_by_owner: bool,
    ) -> Result<bool, Refusal> {
        let outcome = command.outcome().ok_or(Refusal::InvalidOutcome)?;
        if let Some(existing) = next.attempts.get(&attempt).and_then(|a| a.phase.effect()) {
            if existing.capture_digest != capture_digest(&capture)? || existing.outcome != outcome {
                return Err(Refusal::EffectMismatch);
            }
            self.transition(next, &attempt, &command, Origin::Live)?;
            return Ok(false);
        }
        if let Some(clear) = &next.clear
            && clear.cancellation_won(&attempt)
            && outcome.disposition != Disposition::Cancelled
        {
            return Err(Refusal::OutcomeFixed);
        }
        self.transition(next, &attempt, &command, Origin::Live)?;
        let input = next.attempts.get(&attempt).ok_or(Refusal::UnknownAttempt)?;
        capture.validate(self.channel, input, outcome)?;
        let AttemptPhase::OutcomeCommitted {
            outcome: saved,
            withdrawal_notice_acked,
            ..
        } = input.phase
        else {
            return Err(Refusal::OutcomeFixed);
        };
        if saved != outcome {
            return Err(Refusal::EffectMismatch);
        }
        let absorbed_membership = capture.proof.as_ref().and_then(|proof| {
            let evidence = &proof["evidence"];
            let (start, end) =
                serde_json::from_value::<(u64, u64)>(evidence["absorbed_range"].clone()).ok()?;
            let live = input.attribution.as_ref()?;
            let source = live.source.as_ref()?;
            let closer = evidence["closer_range"].get(0)?.as_u64()?;
            (evidence["namespace"] == attempt.namespace
                && evidence["ticket"]["key"] == serde_json::to_value(&live.key).ok()?
                && matches!(
                    outcome.disposition,
                    Disposition::Executed | Disposition::Failed | Disposition::Cancelled
                )
                && source.offset <= start
                && start < end
                && end <= closer)
                .then_some((start, end))
        });
        let attr = input.attribution.as_ref().ok_or(Refusal::EffectMismatch)?;
        let primary = attr.owning_episode.is_some();
        let executed = outcome.disposition.ran();
        if (!capture.joined.is_empty() && (!primary || !executed))
            || (covered_by_owner && (primary || !executed))
        {
            return Err(Refusal::EffectMismatch);
        }
        let cleared =
            (next.clear.as_ref()).is_some_and(|clear| clear.holds_cancel_effect(&attempt));
        let stopped = capture.stopped(outcome, cleared);
        if (executed || stopped)
            && !covered_by_owner
            && let Some(message) = delivery_primary(attr)
        {
            let mut members = vec![attr];
            for id in &capture.joined {
                let other = next.attempts.get(id).ok_or(Refusal::UnknownAttempt)?;
                let joined = other.attribution.as_ref().ok_or(Refusal::EffectMismatch)?;
                if id.namespace != attempt.namespace
                    || joined.owning_episode.is_some()
                    || joined.key.attempt.target != attr.key.attempt.target
                    || joined.key.attempt.provider != attr.key.attempt.provider
                    || !matches!(other.phase, AttemptPhase::Receipted { .. })
                {
                    return Err(Refusal::EffectMismatch);
                }
                members.push(joined);
            }
            let delivery = Delivery {
                channel: self.channel,
                primary: message,
                execution: attr.key.attempt.target.execution_nonce.clone(),
                evidence: attempt.key.clone(),
                messages: members
                    .into_iter()
                    .flat_map(|member| member.originals())
                    .filter(|id| is_real_discord_message_id_value(*id))
                    .collect(),
                stopped,
            };
            next.delivery_event(self.channel, DeliveryEvent::Import(delivery))?;
        }
        let first = match (&capture.reason, outcome.disposition, primary) {
            (EffectReason::ClassifierRefused { .. }, _, _) => EffectStep::CloseRefusal,
            (_, Disposition::Withdrawn, _) if !withdrawal_notice_acked => {
                EffectStep::WithdrawalNotice
            }
            (_, _, true) => EffectStep::TerminalReceipt,
            _ => EffectStep::ObserveAck,
        };
        if let Some(range) = absorbed_membership
            && let Some(live) = next
                .attempts
                .get_mut(&attempt)
                .and_then(|input| input.attribution.as_mut())
        {
            live.absorbed_membership = Some(range);
        }
        next.attempts
            .get_mut(&attempt)
            .ok_or(Refusal::UnknownAttempt)?
            .phase
            .set_effect(EffectDebt {
                capture_digest: capture_digest(&capture)?,
                reason: capture.reason.clone(),
                primary,
                capture: Some(capture),
                outcome,
                outcome_revision: revision,
                next: Some(first),
                claim: None,
                superseded: false,
            })?;
        Ok(true)
    }

    pub fn effect_ready(&self, id: &AttemptId) -> bool {
        !self.committed.clear.as_ref().is_some_and(|clear| {
            clear.holds_cancel_effect(id)
                && self.committed.attempts.get(id).is_some_and(|attempt| {
                    matches!(attempt.phase.control(), Some(Control::Cancelled { .. }))
                })
        })
    }

    pub fn effect_claim(&self, id: &AttemptId) -> Option<EffectClaim> {
        let debt = self.attempt(id)?.phase.effect()?;
        let stamp = debt.claim.as_ref()?;
        let step = debt.next?;
        let input = self.committed.attempts.get(id)?;
        let attribution = input.attribution.as_ref()?;
        let capture = debt.capture.as_ref()?;
        (stamp.epoch == self.epoch
            && stamp.revision <= self.revision()
            && debt.digest(id, self.channel, input).ok().as_ref() == Some(&stamp.digest))
        .then(|| EffectClaim {
            attempt: id.clone(),
            channel: self.channel,
            episode: attribution.owning_episode.clone(),
            ticket: input.ticket,
            superseded: debt.superseded,
            target: attribution.key.attempt.target.clone(),
            step,
            outcome: debt.outcome,
            capture: capture.clone(),
            outcome_revision: debt.outcome_revision,
            stamp: stamp.clone(),
        })
    }

    pub fn queue_eligible(&self, attempt: &AttemptId) -> bool {
        self.attempt(attempt)
            .and_then(|a| a.phase.effect())
            .is_some_and(|debt| {
                debt.next.is_none()
                    && debt.primary
                    && !debt.superseded
                    && self
                        .committed
                        .clear
                        .as_ref()
                        .is_none_or(|clear| !clear.withholds_wake(attempt))
            })
    }
}

impl ChannelStore {
    pub async fn publish_run(
        &mut self,
        attempt: AttemptId,
        command: Command,
        capture: EffectCapture,
        peers: Vec<(AttemptId, Command, EffectCapture)>,
    ) -> Result<(), StoreError> {
        self.commit_event(SettlementEvent::Effect(EffectEvent::Run {
            attempt,
            command,
            capture: Box::new(capture),
            peers,
        }))
        .await
        .map(drop)
    }

    pub async fn publish_effect(
        &mut self,
        attempt: AttemptId,
        command: Command,
        capture: EffectCapture,
    ) -> Result<(), StoreError> {
        let event = EffectEvent::Outcome {
            attempt,
            command,
            capture: Box::new(capture),
        };
        self.commit_event(SettlementEvent::Effect(event)).await?;
        Ok(())
    }

    pub async fn retire_effect(&mut self, attempt: &AttemptId) -> Result<(), StoreError> {
        self.commit_event(SettlementEvent::Attempt {
            attempt: attempt.clone(),
            command: Command::Retire,
        })
        .await
        .map(|_| ())
    }

    pub async fn claim_effect(
        &mut self,
        attempt: &AttemptId,
    ) -> Result<Option<EffectClaim>, StoreError> {
        self.commit_event(SettlementEvent::Effect(EffectEvent::Claim(attempt.clone())))
            .await?;
        Ok(self.settlement().effect_claim(attempt))
    }

    pub async fn ack_effect(
        &mut self,
        claim: EffectClaim,
        confirmation: EffectConfirmation,
    ) -> Result<(), StoreError> {
        self.commit_event(SettlementEvent::Effect(EffectEvent::Ack(
            Box::new(claim),
            confirmation,
        )))
        .await?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub channel: u64,
    pub primary: u64,
    pub execution: String,
    pub evidence: String,
    pub messages: BTreeSet<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PendingDelivery {
    pub(super) delivery: Delivery,
    received: bool,
    pending: BTreeSet<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeliveryEvent {
    Import(Delivery),
    Receipt(Delivery),
    Ack(Delivery, u64),
}

impl State {
    pub(super) fn delivery_event(
        &mut self,
        channel: u64,
        event: DeliveryEvent,
    ) -> Result<bool, Refusal> {
        let delivery = match &event {
            DeliveryEvent::Import(d) | DeliveryEvent::Receipt(d) | DeliveryEvent::Ack(d, _) => d,
        };
        if delivery.channel != channel
            || delivery.primary == 0
            || delivery.execution.is_empty()
            || delivery.evidence.is_empty()
            || delivery.messages.contains(&0)
        {
            return Err(Refusal::EffectMismatch);
        }
        let key = delivery.primary;
        if let Some(old) = self.deliveries.get(&key) {
            if old.delivery != *delivery {
                return Err(Refusal::EffectMismatch);
            }
        } else if matches!(event, DeliveryEvent::Import(_)) {
            self.deliveries.insert(
                key,
                PendingDelivery {
                    delivery: delivery.clone(),
                    received: false,
                    pending: delivery.messages.clone(),
                },
            );
            return Ok(true);
        } else {
            return Err(Refusal::EffectMismatch);
        }
        let debt = self
            .deliveries
            .get_mut(&key)
            .ok_or(Refusal::EffectMismatch)?;
        let changed = match event {
            DeliveryEvent::Import(_) => false,
            DeliveryEvent::Receipt(_) => !std::mem::replace(&mut debt.received, true),
            DeliveryEvent::Ack(_, id) if debt.received && debt.delivery.messages.contains(&id) => {
                debt.pending.remove(&id)
            }
            _ => return Err(Refusal::EffectMismatch),
        };
        if debt.received && debt.pending.is_empty() {
            self.deliveries.remove(&key);
        }
        Ok(changed)
    }
}

impl ChannelStore {
    pub async fn delivery_event(&mut self, event: DeliveryEvent) -> Result<(), StoreError> {
        self.commit_event(SettlementEvent::Delivery(event))
            .await
            .map(|_| ())
    }

    pub fn awaits_receipt(&self, delivery: &Delivery) -> bool {
        self.settlement()
            .committed
            .deliveries
            .get(&delivery.primary)
            .is_some_and(|debt| debt.delivery == *delivery && !debt.received)
    }

    pub fn has_pending_reactions(&self) -> bool {
        self.settlement()
            .committed
            .deliveries
            .values()
            .any(|d| d.received && !d.pending.is_empty())
    }

    pub fn pending_reactions(&self) -> Vec<(Delivery, u64)> {
        self.settlement()
            .committed
            .deliveries
            .values()
            .filter(|d| d.received)
            .flat_map(|d| d.pending.iter().map(move |id| (d.delivery.clone(), *id)))
            .collect()
    }
}

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::services::turn_orchestrator::{
    EnqueueRefusalReason, INTERVENTION_DEDUP_WINDOW, Intervention, MAX_INTERVENTIONS_PER_CHANNEL,
};
use poise::serenity_prelude::{ChannelId, Message, MessageId};

use super::super::recovery_known_ids::RecoveryKnownIdArm;
use super::super::{MailboxEnqueueOutcome, router};
use super::classification::{CatchUpClassification, is_restart_gap_notice};
use super::frontier_evidence::FrontierEvidence;
use super::settled_frontier::{RetainedBarrier, clamp_retry_cursor, safe_durable_candidate};

pub(super) const MAX_AGE_SECS: i64 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase2PreGate {
    Skip,
    Duplicate,
    TooOld { age_secs: i64 },
    Proceed { age_secs: i64 },
}

pub(super) fn phase2_pre_gate(
    message: &Message,
    current_bot_user_id: Option<u64>,
    existing_ids: &HashSet<u64>,
    checkpoint: Option<u64>,
    age_reference: chrono::DateTime<chrono::Utc>,
) -> Phase2PreGate {
    if !router::should_process_turn_message(message.kind)
        || Some(message.author.id.get()) == current_bot_user_id
    {
        return Phase2PreGate::Skip;
    }
    let text = message.content.trim();
    if (text.is_empty() && (message.author.bot || !super::o_threads::has_attachments(message)))
        || is_restart_gap_notice(message.author.bot, text)
    {
        return Phase2PreGate::Skip;
    }
    let message_id = message.id.get();
    // Membership keeps its evidence-based frontier semantics before any age skip.
    if existing_ids.contains(&message_id) {
        return Phase2PreGate::Duplicate;
    }
    if checkpoint.is_some_and(|saved| message_id <= saved) {
        return Phase2PreGate::Skip;
    }
    let age_secs = age_reference
        .signed_duration_since(*message.id.created_at())
        .num_seconds();
    if age_secs > MAX_AGE_SECS {
        Phase2PreGate::TooOld { age_secs }
    } else {
        Phase2PreGate::Proceed { age_secs }
    }
}

pub(super) fn log_catch_up_phase2_age_out(
    channel_id: ChannelId,
    message_id: MessageId,
    age_secs: i64,
) {
    tracing::warn!(
        phase = "phase2",
        channel_id = channel_id.get(),
        message_id = message_id.get(),
        age_secs,
        max_age_secs = MAX_AGE_SECS,
        reason = "catch_up_age_out",
        "catch-up phase2 message aged out"
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase2EnqueueCommit {
    Accepted,
    /// `AlreadyActiveTurn` — the refusal names THIS message as the mailbox's
    /// active user turn, so a turn took it.
    DuplicateActiveTurn,
    /// `SourceIdAlreadyQueued` — the refusal names a queued entry holding this
    /// id, which says accepted, not dispatched. #5996 keeps it apart from the
    /// arm above for that reason alone; both still skip.
    DuplicateQueued,
    /// `AbsorbedByActiveTurn` — the id runs inside a turn that may still
    /// end undelivered, so the enqueue is skipped but the id stays open.
    /// `ClaimedSinceObservation` — a claim after the classifying snapshot may
    /// have taken the id; the retry re-classifies it from a fresh snapshot.
    NotYetEvidenced,
    LastItemDedup,
    Deferred,
}

pub(super) fn catch_up_enqueue_accepted(outcome: &MailboxEnqueueOutcome) -> bool {
    outcome.enqueued && outcome.persistence_error.is_none()
}

pub(super) fn classify_phase2_enqueue_commit(
    outcome: &MailboxEnqueueOutcome,
) -> Phase2EnqueueCommit {
    if catch_up_enqueue_accepted(outcome) {
        return Phase2EnqueueCommit::Accepted;
    }
    if outcome.persistence_error.is_none() {
        match outcome.refusal_reason {
            Some(EnqueueRefusalReason::AlreadyActiveTurn) => {
                return Phase2EnqueueCommit::DuplicateActiveTurn;
            }
            Some(EnqueueRefusalReason::SourceIdAlreadyQueued) => {
                return Phase2EnqueueCommit::DuplicateQueued;
            }
            Some(
                EnqueueRefusalReason::AbsorbedByActiveTurn
                | EnqueueRefusalReason::ClaimedSinceObservation,
            ) => {
                return Phase2EnqueueCommit::NotYetEvidenced;
            }
            _ => {}
        }
    }
    if outcome.persistence_error.is_none()
        && matches!(
            outcome.refusal_reason,
            Some(EnqueueRefusalReason::LastItemDedup)
        )
    {
        return Phase2EnqueueCommit::LastItemDedup;
    }
    Phase2EnqueueCommit::Deferred
}

pub(super) fn catch_up_remaining_queue_capacity(queue_len: usize) -> usize {
    MAX_INTERVENTIONS_PER_CHANNEL.saturating_sub(queue_len)
}

pub(super) fn advance_phase2_checkpoint(checkpoint: Option<u64>, message_id: u64) -> Option<u64> {
    Some(checkpoint.map_or(message_id, |saved| saved.max(message_id)))
}

/// Phase 2's frontier. The first id this scan leaves open is a barrier
/// like phase 1's, so no later accepted id carries the durable checkpoint or a
/// retry cursor past it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Phase2Frontier {
    phase1_barrier: Option<u64>,
    first_open: Option<u64>,
    max_recovered: Option<u64>,
    last_bot_response_id: u64,
}

impl Phase2Frontier {
    pub(super) fn new(phase1_barrier: Option<u64>, last_bot_response_id: u64) -> Self {
        Self {
            phase1_barrier,
            first_open: None,
            max_recovered: None,
            last_bot_response_id,
        }
    }

    fn barrier(&self) -> Option<u64> {
        match (self.phase1_barrier, self.first_open) {
            (Some(phase1), Some(open)) => Some(phase1.min(open)),
            (phase1, open) => phase1.or(open),
        }
    }

    /// Scan-local clamp only; the persisted checkpoint is never lowered.
    pub(super) fn scan_checkpoint(&self, live: Option<u64>) -> Option<u64> {
        live.map(|checkpoint| clamp_retry_cursor(checkpoint, self.barrier()))
    }

    pub(super) fn seal(&mut self, message_id: u64) {
        self.first_open = Some(
            self.first_open
                .map_or(message_id, |open| open.min(message_id)),
        );
    }

    pub(super) fn recovered(&mut self, message_id: u64) {
        self.max_recovered = advance_phase2_checkpoint(self.max_recovered, message_id);
    }

    /// A skip is retried on the next scan, an advance forecloses the id, so an
    /// id no arm claims resolves to no-advance.
    pub(super) fn after_membership_skip(
        &mut self,
        checkpoint: Option<u64>,
        known_arms: &HashMap<u64, RecoveryKnownIdArm>,
        message_id: u64,
    ) -> Option<u64> {
        let arm = known_arms.get(&message_id).copied();
        let evidence = FrontierEvidence::of_known(CatchUpClassification::Duplicate, arm);
        self.after_skip(evidence, checkpoint, message_id)
    }

    /// Only a refusal naming THIS message as the active turn advances.
    pub(super) fn after_duplicate_commit(
        &mut self,
        commit: Phase2EnqueueCommit,
        checkpoint: Option<u64>,
        message_id: u64,
    ) -> Option<u64> {
        let evidence = FrontierEvidence::of_commit(commit);
        self.after_skip(evidence, checkpoint, message_id)
    }

    /// The advance forecloses the message, so only `Dispatched` evidence does;
    /// an `Open` id past the checkpoint seals the frontier instead.
    fn after_skip(
        &mut self,
        evidence: FrontierEvidence,
        checkpoint: Option<u64>,
        message_id: u64,
    ) -> Option<u64> {
        match evidence {
            FrontierEvidence::Dispatched => advance_phase2_checkpoint(checkpoint, message_id),
            FrontierEvidence::Open if checkpoint.is_some_and(|saved| message_id <= saved) => {
                checkpoint
            }
            FrontierEvidence::Open => {
                self.seal(message_id);
                checkpoint
            }
        }
    }

    pub(super) fn retry_cursor(&self, checkpoint: Option<u64>) -> u64 {
        let recovered = self.max_recovered;
        let cursor =
            phase2_retry_after_checkpoint(recovered, checkpoint, self.last_bot_response_id);
        clamp_retry_cursor(cursor, self.barrier())
    }

    pub(super) fn durable(&self) -> Option<u64> {
        safe_durable_candidate(self.max_recovered, self.barrier())
    }

    pub(super) fn can_durably_settle(&self, message_id: u64) -> bool {
        safe_durable_candidate(Some(message_id), self.barrier()).is_some()
    }

    /// An id this scan left open is reread by the end-of-sweep retry arm.
    pub(super) fn retain_into(
        &self,
        barriers: &mut HashMap<ChannelId, RetainedBarrier>,
        channel_id: ChannelId,
        checkpoint: Option<u64>,
    ) {
        let Some(barrier) = self.first_open.and(self.barrier()) else {
            return;
        };
        let retry_after = self.retry_cursor(checkpoint);
        (barriers.entry(channel_id))
            .and_modify(|retained| {
                retained.barrier = retained.barrier.min(barrier);
                retained.retry_after = retained.retry_after.min(retry_after);
            })
            .or_insert(RetainedBarrier {
                barrier,
                retry_after,
                exhausted: false,
            });
    }
}

fn catch_up_message_id_gap(last_id: MessageId, current_id: MessageId) -> Option<Duration> {
    let last_created_at = last_id.created_at();
    let current_created_at = current_id.created_at();
    current_created_at
        .signed_duration_since(*last_created_at)
        .to_std()
        .ok()
}

pub(super) fn catch_up_last_item_dedup_is_checkpoint_safe(
    last: Option<&Intervention>,
    message_id: MessageId,
) -> bool {
    last.and_then(|last| catch_up_message_id_gap(last.message_id, message_id))
        .is_some_and(|gap| gap <= INTERVENTION_DEDUP_WINDOW)
}

pub(super) fn phase2_retry_after_checkpoint(
    max_recovered_id: Option<u64>,
    phase2_checkpoint: Option<u64>,
    last_bot_response_id: u64,
) -> u64 {
    match (max_recovered_id, phase2_checkpoint) {
        (Some(recovered), Some(checkpoint)) => recovered.max(checkpoint),
        (Some(recovered), None) => recovered,
        (None, Some(checkpoint)) => checkpoint,
        (None, None) => last_bot_response_id,
    }
}

pub(super) fn log_catch_up_enqueue_not_accepted(
    phase: &'static str,
    channel_id: ChannelId,
    message_id: MessageId,
    outcome: &MailboxEnqueueOutcome,
) {
    let ts = chrono::Local::now().format("%H:%M:%S");
    let refusal = outcome
        .refusal_reason
        .map(|reason| reason.as_str())
        .unwrap_or("none");
    let persistence_error = outcome.persistence_error.as_deref().unwrap_or("none");
    tracing::warn!(
        "  [{ts}] ⚠ catch-up {phase}: message {} in channel {} was not committed to queue (enqueued={} merged={} refusal={} persistence_error={})",
        message_id,
        channel_id,
        outcome.enqueued,
        outcome.merged,
        refusal,
        persistence_error
    );
}

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Phase2RecoveryStats {
    pub(super) returned: usize,
    pub(super) discovered: usize,
    pub(super) eligible: usize,
    pub(super) duplicate: usize,
    pub(super) skipped: usize,
    pub(super) enqueued: usize,
    pub(super) deferred: usize,
}

use std::collections::HashSet;
use std::time::Duration;

use crate::services::turn_orchestrator::{
    EnqueueRefusalReason, INTERVENTION_DEDUP_WINDOW, Intervention,
};
use poise::serenity_prelude::{ChannelId, Message, MessageId};

use super::super::MailboxEnqueueOutcome;
use super::restart_notice::is_restart_gap_notice;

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
    existing_ids: &HashSet<u64>,
    checkpoint: Option<u64>,
    age_reference: chrono::DateTime<chrono::Utc>,
) -> Phase2PreGate {
    let text = message.content.trim();
    if (text.is_empty() && !super::o_threads::has_attachments(message))
        || is_restart_gap_notice(text)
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
    Capacity,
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
    if outcome.persistence_error.is_some() {
        return Phase2EnqueueCommit::Deferred;
    }
    match outcome.refusal_reason {
        Some(EnqueueRefusalReason::RecoveryQueueFull) => Phase2EnqueueCommit::Capacity,
        Some(EnqueueRefusalReason::AlreadyActiveTurn) => Phase2EnqueueCommit::DuplicateActiveTurn,
        Some(EnqueueRefusalReason::SourceIdAlreadyQueued) => Phase2EnqueueCommit::DuplicateQueued,
        Some(
            EnqueueRefusalReason::AbsorbedByActiveTurn
            | EnqueueRefusalReason::ClaimedSinceObservation,
        ) => Phase2EnqueueCommit::NotYetEvidenced,
        Some(EnqueueRefusalReason::LastItemDedup) => Phase2EnqueueCommit::LastItemDedup,
        _ => Phase2EnqueueCommit::Deferred,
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

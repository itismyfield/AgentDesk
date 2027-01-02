use std::collections::HashSet;

use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::shared_state::ReceivedMessage;
use crate::services::turn_orchestrator::EnqueueRefusalReason;

use super::super::queue_dispatch::MailboxEnqueueOutcome;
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
    message: &ReceivedMessage<'_>,
    existing_ids: &HashSet<u64>,
    checkpoint: Option<u64>,
    age_reference: chrono::DateTime<chrono::Utc>,
) -> Phase2PreGate {
    let text = message.text.trim();
    if (text.is_empty() && !super::o_threads::has_attachments(message))
        || (message.turn.author_is_bot && is_restart_gap_notice(text))
    {
        return Phase2PreGate::Skip;
    }
    let message_id = message.turn.message.get();
    if existing_ids.contains(&message_id) {
        return Phase2PreGate::Duplicate;
    }
    if checkpoint.is_some_and(|saved| message_id <= saved) {
        return Phase2PreGate::Skip;
    }
    let age_secs = age_reference
        .signed_duration_since(message.turn.message.created_at())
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
    DuplicateQueued,
    NotYetEvidenced,
    Capacity,
    Deferred,
}

pub(super) fn classify_phase2_enqueue_commit(
    outcome: &MailboxEnqueueOutcome,
) -> Phase2EnqueueCommit {
    if outcome.persistence_error.is_some() {
        return Phase2EnqueueCommit::Deferred;
    }
    if outcome.enqueued {
        return Phase2EnqueueCommit::Accepted;
    }
    match outcome.refusal_reason {
        Some(EnqueueRefusalReason::RecoveryQueueFull) => Phase2EnqueueCommit::Capacity,
        Some(EnqueueRefusalReason::SourceIdAlreadyQueued) => Phase2EnqueueCommit::DuplicateQueued,
        Some(EnqueueRefusalReason::ClaimedSinceObservation) => Phase2EnqueueCommit::NotYetEvidenced,
        _ => Phase2EnqueueCommit::Deferred,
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

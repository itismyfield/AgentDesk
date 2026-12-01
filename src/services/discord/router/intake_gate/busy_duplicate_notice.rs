use crate::services::turn_orchestrator::EnqueueRefusalReason;
use std::fmt::Display;

pub(super) fn silence_if_already_queued(
    reason: Option<EnqueueRefusalReason>,
    message_id: impl Display,
    channel_id: impl Display,
) -> bool {
    if !should_silence(reason) {
        return false;
    }
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        reason = reason.map(|reason| reason.as_str()),
        "  [{ts}] ↪ BUSY-QUEUE: silently ignored already-active/queued source message {message_id} in channel {channel_id}"
    );
    true
}

fn should_silence(reason: Option<EnqueueRefusalReason>) -> bool {
    matches!(
        reason,
        Some(EnqueueRefusalReason::AlreadyActiveTurn)
            | Some(EnqueueRefusalReason::AbsorbedByActiveTurn)
            | Some(EnqueueRefusalReason::SourceIdAlreadyQueued)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silences_already_queued_source_id_duplicate_notice() {
        use EnqueueRefusalReason::*;

        for (reason, expected) in [
            (Some(SourceIdAlreadyQueued), true),
            (Some(AlreadyActiveTurn), true),
            (Some(AbsorbedByActiveTurn), true),
            (Some(LastItemDedup), false),
            (Some(ActorUnreachable), false),
            (Some(MailboxClosed), false),
            (None, false),
        ] {
            assert_eq!(should_silence(reason), expected, "{reason:?}");
        }
    }
}

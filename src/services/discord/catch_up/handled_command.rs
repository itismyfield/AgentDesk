use super::settled_frontier::SettledFrontier;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TextCommandEvidence {
    Unconsumed,
    Consumed,
    ReplierUnknown,
}

pub(super) fn defer_unrecognized_command(
    frontier: &mut SettledFrontier,
    scan_checkpoint: Option<u64>,
    message_id: u64,
) -> u64 {
    frontier.seal(message_id);
    tracing::warn!(
        message_id,
        "catch-up: own bot identity unavailable; text command deferred"
    );
    frontier.retry_after(scan_checkpoint, message_id)
}

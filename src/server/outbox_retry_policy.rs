const MESSAGE_OUTBOX_MAX_RETRY_COUNT: i64 = 4;
const MESSAGE_OUTBOX_RETRY_BACKOFF_SECS: [i64; 4] = [60, 300, 900, 3600];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MessageOutboxFailureAction {
    Retry { retry_count: i64, backoff_secs: i64 },
    Fail { retry_count: i64 },
}

pub(super) fn message_outbox_failure_action(retry_count: i64) -> MessageOutboxFailureAction {
    let next_retry_count = retry_count.saturating_add(1);
    if next_retry_count > MESSAGE_OUTBOX_MAX_RETRY_COUNT {
        return MessageOutboxFailureAction::Fail {
            retry_count: next_retry_count,
        };
    }

    let backoff_idx = (next_retry_count - 1) as usize;
    let backoff_secs = MESSAGE_OUTBOX_RETRY_BACKOFF_SECS
        .get(backoff_idx)
        .copied()
        .unwrap_or(3600);
    MessageOutboxFailureAction::Retry {
        retry_count: next_retry_count,
        backoff_secs,
    }
}

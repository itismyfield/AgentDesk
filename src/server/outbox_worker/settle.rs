use sqlx::PgPool;

use crate::db::message_outbox::{self, routine_incident::Lease};

#[derive(Clone, Debug)]
pub(in crate::server) struct PendingMessageOutboxRow {
    pub(in crate::server) id: i64,
    pub(in crate::server) target: String,
    pub(in crate::server) content: String,
    pub(in crate::server) bot: String,
    pub(in crate::server) source: String,
    pub(in crate::server) reason_code: Option<String>,
    pub(in crate::server) session_key: Option<String>,
    pub(in crate::server) setup_proof: Option<message_outbox::setup_notice::Proof>,
    pub(in crate::server) retry_count: i64,
    pub(in crate::server) claim_owner: String,
    pub(in crate::server) claimed_at: chrono::DateTime<chrono::Utc>,
}

impl PendingMessageOutboxRow {
    pub(in crate::server) fn lease(&self) -> Lease<'_> {
        Lease {
            id: self.id,
            claim_owner: &self.claim_owner,
            claimed_at: self.claimed_at,
        }
    }
}

const MESSAGE_OUTBOX_RETRY_BACKOFF_SECS: [i64; 4] = [60, 300, 900, 3600];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum MessageOutboxFailureAction {
    Retry { retry_count: i64, backoff_secs: i64 },
    Fail { retry_count: i64 },
    Hold,
}

pub(in crate::server) fn last_try(retry_count: i64) -> bool {
    matches!(
        message_outbox_failure_action(retry_count),
        MessageOutboxFailureAction::Fail { .. }
    )
}

pub(in crate::server) fn message_outbox_failure_action(
    retry_count: i64,
) -> MessageOutboxFailureAction {
    let backoff = usize::try_from(retry_count)
        .unwrap_or(0)
        .min(MESSAGE_OUTBOX_RETRY_BACKOFF_SECS.len());
    let retry_count = retry_count.saturating_add(1);
    match MESSAGE_OUTBOX_RETRY_BACKOFF_SECS.get(backoff) {
        Some(&backoff_secs) => MessageOutboxFailureAction::Retry {
            retry_count,
            backoff_secs,
        },
        None => MessageOutboxFailureAction::Fail { retry_count },
    }
}

pub(in crate::server) async fn settle_outbox_lease_pg(
    pool: &PgPool,
    row: &PendingMessageOutboxRow,
    failure: Option<(&str, MessageOutboxFailureAction)>,
) -> bool {
    let (status, error_text, retry_count, backoff_secs) = match failure {
        None => ("sent", None, 0, None),
        Some((error, MessageOutboxFailureAction::Hold)) => {
            ("held", Some(error), row.retry_count, None)
        }
        Some((error, MessageOutboxFailureAction::Fail { retry_count })) => {
            ("failed", Some(error), retry_count, None)
        }
        Some((
            error,
            MessageOutboxFailureAction::Retry {
                retry_count,
                backoff_secs,
            },
        )) => ("pending", Some(error), retry_count, Some(backoff_secs)),
    };
    let result = message_outbox::settle(
        pool,
        row.lease(),
        status,
        error_text,
        retry_count,
        backoff_secs,
    )
    .await;
    let held = matches!(result, Ok(true));
    if !held {
        tracing::warn!(
            outbox_id = row.id,
            claim_owner = %row.claim_owner,
            claimed_at = %row.claimed_at,
            status,
            error = ?result.err(),
            "[outbox] claimed row was not settled"
        );
    }
    held
}

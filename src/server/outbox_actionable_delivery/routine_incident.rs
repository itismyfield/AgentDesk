use sqlx::PgPool;

use super::super::{MessageOutboxFailureAction, PendingMessageOutboxRow};
use super::DeliveryAttempt;
use crate::services::message_outbox::routine_incident::{self, Lease};

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Ack(String),
    NotSent,
    MayHaveSent,
}

const PRE_POST_REFUSALS: [&str; 7] = [
    "400 Bad Request",
    "403 Forbidden",
    "404 Not Found",
    "409 Conflict",
    "422 Unprocessable Entity",
    "429 Too Many Requests",
    "retired_source",
];

fn outcome(source: &str, status: &str, body: &str) -> Outcome {
    if status == "200 OK" {
        let response = serde_json::from_str::<serde_json::Value>(body).ok();
        let skipped = response
            .as_ref()
            .and_then(|value| value.get("delivery"))
            .and_then(serde_json::Value::as_str)
            == Some("skipped");
        if source == routine_incident::DECISION_FOLLOWUP
            && !skipped
            && let Some(turn) = response
                .as_ref()
                .and_then(|value| value["turn_id"].as_str())
            && !turn.trim().is_empty()
        {
            return Outcome::Ack(format!("turn:{turn}"));
        }
        let message_id = response
            .as_ref()
            .and_then(|value| value.get("message_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()));
        return match message_id {
            Some(id) if !skipped => Outcome::Ack(id.to_string()),
            _ => Outcome::MayHaveSent,
        };
    }
    if PRE_POST_REFUSALS.contains(&status) {
        Outcome::NotSent
    } else {
        Outcome::MayHaveSent
    }
}

pub(in crate::server) async fn deliver<F, Fut, Attempt>(
    pool: &PgPool,
    row: &PendingMessageOutboxRow,
    send: F,
) where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Attempt>,
    Attempt: Into<DeliveryAttempt>,
{
    let lease = Lease {
        id: row.id,
        claim_owner: &row.claim_owner,
        claimed_at: row.claimed_at,
    };
    match routine_incident::begin_posting(pool, lease).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            tracing::warn!(outbox_id = row.id, %error, "[outbox] routine post fence not stored; send deferred");
            return;
        }
    }
    let delivery = send().await.into();
    let (status, body) = delivery.response();
    let classified = match delivery {
        DeliveryAttempt::BeforePost(..) => Outcome::NotSent,
        DeliveryAttempt::Attempted(..) => outcome(&row.source, status, body),
    };
    let (settled, closed) = match classified {
        Outcome::Ack(message_id) => match routine_incident::ack(pool, lease, &message_id).await {
            Ok(true) => (Ok(true), None),
            _ => (
                routine_incident::mark_unknown(pool, lease, "ack not stored after post").await,
                Some("unknown"),
            ),
        },
        Outcome::MayHaveSent => (
            routine_incident::mark_unknown(pool, lease, &format!("{status}: {body}")).await,
            Some("unknown"),
        ),
        Outcome::NotSent => {
            let retry = match super::failure_action(row, status) {
                MessageOutboxFailureAction::Retry {
                    retry_count,
                    backoff_secs,
                } => Some((retry_count, backoff_secs)),
                MessageOutboxFailureAction::Fail { .. } | MessageOutboxFailureAction::Hold => None,
            };
            let error = format!("{status}: {body}");
            (
                routine_incident::release_not_sent(pool, lease, &error, retry).await,
                retry.is_none().then_some("failed"),
            )
        }
    };
    match (&settled, closed) {
        (Ok(true), None) => {}
        (Ok(true), Some(closed)) => {
            tracing::warn!(outbox_id = row.id, %status, closed, "[outbox] routine delivery closed without a confirmed post");
            if closed == "failed" {
                super::super::outbox_delivery_alert::note_terminal_outbox_delivery_failure(
                    row,
                    &format!("{status}: {body}"),
                );
            }
        }
        _ => {
            tracing::warn!(outbox_id = row.id, %status, ?settled, "[outbox] routine delivery outcome not stored");
        }
    }
}

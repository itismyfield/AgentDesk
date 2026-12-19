use sqlx::PgPool;

use super::super::{MessageOutboxFailureAction, PendingMessageOutboxRow};
use super::DeliveryAttempt;
use crate::services::message_outbox::routine_incident::{self, Lease};

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Ack(String),
    /// Refused before any Discord request was made.
    NotSent,
    MayHaveSent,
}

/// Statuses the send path returns before it reaches Discord; 403 and 404 are its target and
/// source refusals, and Discord's own 403 or 404 creates no message either.
const PRE_POST_REFUSALS: [&str; 6] = [
    "400 Bad Request",
    "403 Forbidden",
    "404 Not Found",
    "409 Conflict",
    "retired_source",
    "invalid_attachment",
];

fn outcome(status: &str, body: &str) -> Outcome {
    if status == "200 OK" {
        let response = serde_json::from_str::<serde_json::Value>(body).ok();
        let skipped = response
            .as_ref()
            .and_then(|value| value.get("delivery"))
            .and_then(serde_json::Value::as_str)
            == Some("skipped");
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
        DeliveryAttempt::Attempted(..) => outcome(status, body),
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
                MessageOutboxFailureAction::Fail { .. } => None,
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
        // The row stays `posting`; the abandoned-posting sweep closes it as unknown.
        _ => {
            tracing::warn!(outbox_id = row.id, %status, ?settled, "[outbox] routine delivery outcome not stored");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Outcome, outcome};

    #[test]
    fn only_a_real_message_id_acks_and_only_pre_post_refusals_may_retry() {
        let ok = |body: &str| outcome("200 OK", body);
        assert_eq!(
            ok(r#"{"ok":true,"message_id":"1234"}"#),
            Outcome::Ack("1234".into())
        );
        assert_eq!(
            ok(r#"{"ok":true,"message_id":"1234","delivery":"duplicate"}"#),
            Outcome::Ack("1234".into())
        );
        for body in [
            r#"{"ok":true,"message_id":""}"#,
            r#"{"ok":true,"message_id":"","delivery":"skipped"}"#,
            r#"{"ok":true,"message_id":"1234","delivery":"skipped"}"#,
            r#"{"ok":true}"#,
            "not json",
        ] {
            assert_eq!(ok(body), Outcome::MayHaveSent, "{body}");
        }
        for status in [
            "400 Bad Request",
            "403 Forbidden",
            "404 Not Found",
            "409 Conflict",
        ] {
            assert_eq!(outcome(status, ""), Outcome::NotSent, "{status}");
        }
        for status in [
            "500 Internal Server Error",
            "503 Service Unavailable",
            "timeout",
        ] {
            assert_eq!(outcome(status, ""), Outcome::MayHaveSent, "{status}");
        }
    }
}

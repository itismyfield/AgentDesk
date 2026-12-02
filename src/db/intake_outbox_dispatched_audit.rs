//! Read-only inventory of `intake_outbox` rows in `dispatched`.

use super::intake_outbox_force_fail::force_fail_provider_ready;
use super::intake_outbox_status::IntakeOutboxStatus;
use chrono::{DateTime, Utc};
use sqlx::PgPool;

#[derive(Debug, sqlx::FromRow)]
struct DispatchedAuditProjection {
    id: i64,
    channel_id: String,
    user_msg_id: String,
    attempt_no: i32,
    parent_outbox_id: Option<i64>,
    dispatched_at: Option<DateTime<Utc>>,
    claim_owner: Option<String>,
    provider: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct DispatchedAuditRow {
    pub id: i64,
    pub channel_id: String,
    pub user_msg_id: String,
    pub attempt_no: i32,
    pub parent_outbox_id: Option<i64>,
    pub dispatched_at: Option<DateTime<Utc>>,
    pub claim_owner: Option<String>,
    pub provider: String,
    pub provider_nonempty: bool,
}

/// Lists every dispatched row without an explicit multi-statement transaction,
/// row lock, or advisory lock. Each SELECT runs in an implicit transaction and
/// takes an ACCESS SHARE relation lock; it is compatible with DML but can delay
/// ACCESS EXCLUSIVE DDL for the duration of the query.
pub async fn list_dispatched_audit(pool: &PgPool) -> Result<Vec<DispatchedAuditRow>, sqlx::Error> {
    let rows: Vec<DispatchedAuditProjection> = sqlx::query_as(
        "SELECT id, channel_id, user_msg_id, attempt_no, parent_outbox_id,
                dispatched_at, claim_owner, provider
           FROM public.intake_outbox
          WHERE status = $1
          ORDER BY dispatched_at ASC NULLS FIRST, id ASC",
    )
    .bind(IntakeOutboxStatus::Dispatched)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| DispatchedAuditRow {
            id: row.id,
            channel_id: row.channel_id,
            user_msg_id: row.user_msg_id,
            attempt_no: row.attempt_no,
            parent_outbox_id: row.parent_outbox_id,
            dispatched_at: row.dispatched_at,
            claim_owner: row.claim_owner,
            provider_nonempty: force_fail_provider_ready(&row.provider),
            provider: row.provider,
        })
        .collect())
}

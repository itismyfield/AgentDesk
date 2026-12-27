use super::intake_outbox_status::IntakeOutboxStatus;
use serde_json::Value;
use sqlx::PgPool;

#[cfg(any(test, feature = "test-support"))]
pub mod owner_fence_pg_tests;

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct IntakeOutboxRow {
    pub id: i64,
    pub target_instance_id: String,
    pub forwarded_by_instance_id: String,
    pub required_labels: Value,
    pub execution_requirements: Value,
    pub attachment_refs: Value,
    pub channel_id: String,
    pub user_msg_id: String,
    pub replay_source_message_ids: Option<Vec<String>>,
    pub request_owner_id: String,
    pub request_owner_name: Option<String>,
    pub user_text: String,
    pub reply_context: Option<String>,
    pub has_reply_boundary: bool,
    pub dm_hint: Option<bool>,
    pub turn_kind: String,
    pub merge_consecutive: bool,
    pub reply_to_user_message: bool,
    pub defer_watcher_resume: bool,
    pub wait_for_completion: bool,
    pub preserve_on_cancel: Option<bool>,
    pub agent_id: String,
    pub provider: String,
    pub status: IntakeOutboxStatus,
    #[allow(dead_code)]
    pub claim_owner: Option<String>,
    pub attempt_no: i32,
    pub parent_outbox_id: Option<i64>,
    #[allow(dead_code)]
    pub retry_count: i32,
    pub(crate) routing_plan: Option<Value>,
    pub owner_generation: Option<i64>,
    pub owner_instance_id: Option<String>,
    pub admission_kind: String,
}

#[derive(Clone, Debug)]
pub struct InsertPendingPayload {
    pub target_instance_id: String,
    pub forwarded_by_instance_id: String,
    pub required_labels: Value,
    pub execution_requirements: Value,
    pub attachment_refs: Value,
    pub channel_id: String,
    pub user_msg_id: String,
    pub replay_source_message_ids: Option<Vec<String>>,
    pub request_owner_id: String,
    pub request_owner_name: Option<String>,
    pub user_text: String,
    pub reply_context: Option<String>,
    pub has_reply_boundary: bool,
    pub dm_hint: Option<bool>,
    pub turn_kind: String,
    pub merge_consecutive: bool,
    pub reply_to_user_message: bool,
    pub defer_watcher_resume: bool,
    pub wait_for_completion: bool,
    pub preserve_on_cancel: bool,
    pub agent_id: String,
    pub provider: String,
}

const INSERT_PENDING_SQL: &str = r#"
        INSERT INTO intake_outbox (
            target_instance_id, forwarded_by_instance_id, required_labels,
            channel_id, user_msg_id, request_owner_id, request_owner_name,
            user_text, reply_context, has_reply_boundary, dm_hint, turn_kind,
            merge_consecutive, reply_to_user_message, defer_watcher_resume,
            wait_for_completion, preserve_on_cancel, agent_id, provider,
            status, attempt_no, parent_outbox_id, execution_requirements, attachment_refs,
            replay_source_message_ids
        ) VALUES (
            $1, $2, $3,
            $4, $5, $6, $7,
            $8, $9, $10, $11, $12,
            $13, $14, $15,
            $16, $17, $18, $19,
            $20, $21, $22, $23, $24,
            $25
        )
        RETURNING id
        "#;

pub async fn insert_pending(
    pool: &PgPool,
    payload: &InsertPendingPayload,
    attempt_no: i32,
    parent_outbox_id: Option<i64>,
) -> Result<i64, sqlx::Error> {
    let id: i64 = sqlx::query_scalar(INSERT_PENDING_SQL)
        .bind(&payload.target_instance_id)
        .bind(&payload.forwarded_by_instance_id)
        .bind(&payload.required_labels)
        .bind(&payload.channel_id)
        .bind(&payload.user_msg_id)
        .bind(&payload.request_owner_id)
        .bind(payload.request_owner_name.as_deref())
        .bind(&payload.user_text)
        .bind(payload.reply_context.as_deref())
        .bind(payload.has_reply_boundary)
        .bind(payload.dm_hint)
        .bind(&payload.turn_kind)
        .bind(payload.merge_consecutive)
        .bind(payload.reply_to_user_message)
        .bind(payload.defer_watcher_resume)
        .bind(payload.wait_for_completion)
        .bind(payload.preserve_on_cancel)
        .bind(&payload.agent_id)
        .bind(&payload.provider)
        .bind(IntakeOutboxStatus::Pending)
        .bind(attempt_no)
        .bind(parent_outbox_id)
        .bind(&payload.execution_requirements)
        .bind(&payload.attachment_refs)
        .bind(payload.replay_source_message_ids.as_deref())
        .fetch_one(pool)
        .await?;
    Ok(id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IntakeInsertConflict {
    DuplicateMessageAttempt,
    OpenRoutePerChannel,
}

pub(crate) fn classify_insert_pending_error(error: &sqlx::Error) -> Option<IntakeInsertConflict> {
    let db_error = error.as_database_error()?;
    let constraint = db_error.constraint()?;
    match constraint {
        "intake_outbox_unique_message_attempt" => {
            Some(IntakeInsertConflict::DuplicateMessageAttempt)
        }
        "intake_outbox_one_open_route_per_channel" => {
            Some(IntakeInsertConflict::OpenRoutePerChannel)
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailedPreAcceptSweepOutcome {
    Empty,
    Retried {
        source_id: i64,
        new_id: i64,
        attempt_no: i32,
    },
    NoCapableTarget {
        source_id: i64,
    },
    BudgetExhausted {
        source_id: i64,
        attempt_no: i32,
    },
}

pub(crate) mod pre_accept_sweep;
#[cfg(any(test, feature = "test-support"))]
pub use crate::services::cluster::pre_accept_sweep::{
    notify_exhausted_once, sweep_failed_pre_accept_once,
};

mod worker_status;
pub(crate) use worker_status::claim_pending_for_worker;
pub(crate) use worker_status::has_pending_worker_candidate;
#[cfg(any(test, feature = "test-support"))]
pub use worker_status::{claim_pending_for_target, claim_pending_for_target_except};
pub use worker_status::{
    mark_accepted, mark_done, mark_failed_post_accept, mark_failed_pre_accept, mark_spawned,
    return_claimed_to_pending, sweep_stale_pre_accept_claims,
};

pub async fn exhausted_notice_sent(
    pool: &PgPool,
    provider: &str,
    channel_id: u64,
    user_msg_id: u64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM intake_outbox
          WHERE channel_id = $1 AND user_msg_id = $2 AND provider = $3
            AND exhausted_notice_outbox_id > 0)",
    )
    .bind(channel_id.to_string())
    .bind(user_msg_id.to_string())
    .bind(provider)
    .fetch_one(pool)
    .await
}

#[cfg(test)]
mod postgres_tests;

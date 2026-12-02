use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
#[cfg(test)]
use crate::db::intake_outbox;
use crate::db::intake_outbox::InsertPendingPayload;
use sqlx::{Executor, Postgres};
#[cfg(test)]
use std::time::Duration;

pub fn is_replay_fence_refusal(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|error| error.constraint())
        == Some("replay_disposition_fence")
}

pub async fn setup() -> (TestPostgresDb, PgPool) {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate_with_max_connections(4).await;
    let version: String = sqlx::query_scalar("SELECT version()")
        .fetch_one(&pool)
        .await
        .expect("real PostgreSQL must answer before replay fence assertions");
    eprintln!("replay disposition real-PG fixture: {version}");
    (fixture, pool)
}

pub async fn finish(fixture: TestPostgresDb, pool: PgPool) {
    pool.close().await;
    fixture.drop().await;
}

pub async fn receipt_on<'e, E: Executor<'e, Database = Postgres>>(
    executor: E,
    channel: &str,
    provider: &str,
    sources: &[&str],
    disposition: &str,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO intake_outbox (
            target_instance_id, forwarded_by_instance_id, channel_id, user_msg_id,
            request_owner_id, user_text, turn_kind, agent_id, provider, status,
            replay_only, replay_disposition, replay_source_message_ids,
            replay_episode_nonce, replay_owner_incarnation, replay_request_hash,
            replay_request_key, replay_hold_reason, replay_preserved)
         VALUES ('worker-a', 'leader', $1, $2, 'user', 'original merged request',
                 'foreground', 'agent', $3, 'unknown', TRUE, $4, $5, 'episode-1',
                 'incarnation-1', 'hash', $6, 'activity or incomplete observation',
                 '{\"partial_body\":\"retained result\",\"delivery_owner\":\"owner\"}'::jsonb)
         RETURNING id",
    )
    .bind(channel)
    .bind(sources[sources.len() - 1])
    .bind(provider)
    .bind(disposition)
    .bind(sources)
    .bind(uuid::Uuid::new_v4().to_string())
    .fetch_one(executor)
    .await
}

pub async fn legacy_on<'e, E: Executor<'e, Database = Postgres>>(
    executor: E,
    channel: &str,
    provider: &str,
    message: &str,
    status: &str,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO intake_outbox (target_instance_id, forwarded_by_instance_id,
            channel_id, user_msg_id, request_owner_id, user_text, turn_kind,
            agent_id, provider, status)
         VALUES ('worker-a', 'leader', $1, $2, 'user', 'original request',
                 'foreground', 'agent', $3, $4) RETURNING id",
    )
    .bind(channel)
    .bind(message)
    .bind(provider)
    .bind(status)
    .fetch_one(executor)
    .await
}

pub fn assert_fenced<T: std::fmt::Debug>(result: Result<T, sqlx::Error>, operation: &str) {
    let error = result.expect_err(operation);
    assert!(is_replay_fence_refusal(&error), "{operation}: {error}");
}

pub async fn dispatch(pool: &PgPool, id: &str, receipt: i64, card: Option<&str>) {
    sqlx::query(
        "INSERT INTO task_dispatches (id, status, replay_receipt_id, kanban_card_id,
                                     result, claim_owner, claimed_at, claim_expires_at)
         VALUES ($1, 'dispatched', $2, $3, 'preserved output', 'old-node',
                 NOW() - INTERVAL '2 hours', NOW() - INTERVAL '1 hour')",
    )
    .bind(id)
    .bind(receipt)
    .bind(card)
    .execute(pool)
    .await
    .expect("seed dispatch projection");
}

pub fn payload(channel: &str, message: &str) -> InsertPendingPayload {
    InsertPendingPayload {
        target_instance_id: "worker-a".into(),
        forwarded_by_instance_id: "leader".into(),
        required_labels: serde_json::json!([]),
        execution_requirements: serde_json::json!({}),
        attachment_refs: serde_json::json!([]),
        channel_id: channel.into(),
        user_msg_id: message.into(),
        replay_source_message_ids: None,
        request_owner_id: "user".into(),
        request_owner_name: None,
        user_text: "original request".into(),
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: None,
        turn_kind: "foreground".into(),
        merge_consecutive: false,
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        preserve_on_cancel: false,
        agent_id: "agent".into(),
        provider: "claude".into(),
    }
}

#[cfg(test)]
#[path = "replay_disposition_tests/concurrency_tests.rs"]
mod concurrency_tests;

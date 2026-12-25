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

pub(in crate::db) const INSERT_PENDING_SQL: &str = r#"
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
#[cfg(test)]
use worker_status::confirm_claim;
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

pub async fn list_recent_rows(
    pool: &PgPool,
    channel_id_filter: Option<&str>,
    limit: i64,
) -> Result<Vec<IntakeOutboxRow>, sqlx::Error> {
    let limit = limit.max(1);
    if let Some(channel) = channel_id_filter {
        sqlx::query_as(
            "SELECT * FROM intake_outbox
             WHERE channel_id = $1
             ORDER BY created_at DESC
             LIMIT $2",
        )
        .bind(channel)
        .bind(limit)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query_as(
            "SELECT * FROM intake_outbox
             ORDER BY created_at DESC
             LIMIT $1",
        )
        .bind(limit)
        .fetch_all(pool)
        .await
    }
}
#[cfg(test)]
mod migration_pg_tests {
    use crate::db::intake_outbox_force_fail::{ForceFailError, force_fail_and_retry_as_new};
    use crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
    use crate::db::intake_outbox_status::{IntakeOutboxStatus, OperatorRetryClass};
    use crate::db::test_postgres_db::TestPostgresDb;
    use serde_json::json;
    use sqlx::{AssertSqlSafe, Row};

    const MIGRATION_0080: &str =
        include_str!("../../migrations/postgres/0080_intake_outbox_provider.sql");

    async fn replay_migration_0080(pool: &sqlx::PgPool) {
        sqlx::raw_sql(MIGRATION_0080)
            .execute(pool)
            .await
            .unwrap_or_else(|e| panic!("replay 0080 failed: {e}")); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
    }

    async fn seed_legacy_row(
        pool: &sqlx::PgPool,
        channel: &str,
        status: &str,
        claim_owner: Option<&str>,
    ) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO intake_outbox (
                target_instance_id, forwarded_by_instance_id,
                channel_id, user_msg_id, request_owner_id, user_text, turn_kind,
                agent_id, provider, status, claim_owner
             ) VALUES (
                'worker-1', 'leader-1',
                $1, $1, '100', 'hi', 'foreground',
                'agent-paired', '', $2, $3
             ) RETURNING id",
        )
        .bind(channel)
        .bind(status)
        .bind(claim_owner)
        .fetch_one(pool)
        .await
        .expect("seed legacy row") // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
    }

    async fn row_state(pool: &sqlx::PgPool, id: i64) -> (String, String) {
        sqlx::query_as("SELECT provider, status FROM intake_outbox WHERE id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("read row state") // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn migration_0080_recovers_provider_from_claim_owner_and_fails_closed_by_accept_phase() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_id, discord_channel_cc)
             VALUES ('agent-paired', 'Paired', 'codex', 'ch-cdx-mig', 'ch-cc-mig')",
        )
        .execute(&pool)
        .await
        .expect("seed paired agent"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module

        let claimed = seed_legacy_row(&pool, "ch-a", "claimed", Some("worker-1:claude")).await;
        let accepted = seed_legacy_row(&pool, "ch-b", "accepted", Some("worker-1:claude")).await;
        let spawned = seed_legacy_row(&pool, "ch-c", "spawned", Some("worker-1:codex")).await;
        let done = seed_legacy_row(&pool, "ch-d", "done", Some("worker-1:claude")).await;

        let pending = seed_legacy_row(&pool, "ch-e", "pending", None).await;
        let dead_terminal = seed_legacy_row(&pool, "ch-f", "failed_pre_accept", None).await;
        let orphan_post = seed_legacy_row(&pool, "ch-g", "spawned", Some("malformed")).await;

        replay_migration_0080(&pool).await;

        assert_eq!(
            row_state(&pool, claimed).await,
            ("claude".to_string(), "claimed".to_string())
        );
        assert_eq!(
            row_state(&pool, accepted).await,
            ("claude".to_string(), "accepted".to_string())
        );
        assert_eq!(
            row_state(&pool, spawned).await,
            ("codex".to_string(), "spawned".to_string())
        );
        assert_eq!(
            row_state(&pool, done).await,
            ("claude".to_string(), "done".to_string())
        );

        assert_eq!(
            row_state(&pool, pending).await,
            ("".to_string(), "failed_pre_accept".to_string()),
            "pending is pre-accept; failing it closed must stay retryable"
        );

        assert_eq!(
            row_state(&pool, dead_terminal).await,
            ("codex".to_string(), "failed_pre_accept".to_string())
        );

        let (orphan_provider, orphan_status) = row_state(&pool, orphan_post).await;
        assert_eq!(orphan_provider, "");
        assert_eq!(
            orphan_status, "failed_post_accept",
            "post-accept row must not be misclassified as retryable pre-accept"
        );
        assert_eq!(
            IntakeOutboxStatus::FailedPostAccept.operator_retry(),
            OperatorRetryClass::AlreadyTerminal
        );

        let err = force_fail_and_retry_as_new(&pool, orphan_post, "operator: retry")
            .await
            .expect_err("orphan row with no provider must be refused");
        match err {
            ForceFailError::UnknownProvider { id } => assert_eq!(id, orphan_post),
            other => panic!("expected UnknownProvider, got {other:?}"), // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
        }

        let family: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT FROM intake_outbox WHERE channel_id = 'ch-g'",
        )
        .fetch_one(&pool)
        .await
        .expect("count family"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
        assert_eq!(family, 1, "refusal must not insert a retry attempt");
        assert_eq!(
            row_state(&pool, orphan_post).await,
            ("".to_string(), "failed_post_accept".to_string())
        );

        let unclaimable_sql = format!(
            "SELECT COUNT(*)::BIGINT FROM intake_outbox
             WHERE provider = '' AND status IN ({INTAKE_OUTBOX_OPEN_STATUSES_SQL})"
        );
        let unclaimable: i64 = sqlx::query_scalar(AssertSqlSafe(unclaimable_sql))
            .fetch_one(&pool)
            .await
            .expect("count unclaimable open rows"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
        assert_eq!(
            unclaimable, 0,
            "migration must leave no open row that a worker can never claim"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn agents_preferred_intake_node_labels_defaults_to_empty_array() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_id)
             VALUES ('agent-intake-default', 'Test', 'claude', '111')",
        )
        .execute(&pool)
        .await
        .expect("seed agent");

        let value: serde_json::Value = sqlx::query_scalar(
            "SELECT preferred_intake_node_labels FROM agents WHERE id = 'agent-intake-default'",
        )
        .fetch_one(&pool)
        .await
        .expect("read column");
        assert_eq!(value, json!([]));

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn intake_outbox_status_check_rejects_unrecognized_value() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let result = insert_minimal_row(&pool, "ch", "msg", 1, "running").await;
        let error = result.expect_err("status='running' must be rejected");
        let message = error.to_string();
        assert!(
            message.contains("intake_outbox_status_check"),
            "expected status CHECK violation, got: {message}"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn intake_outbox_attempt_no_check_rejects_zero() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let result = insert_minimal_row(&pool, "ch", "msg", 0, "pending").await;
        let error = result.expect_err("attempt_no=0 must be rejected");
        assert!(
            error
                .to_string()
                .contains("intake_outbox_attempt_no_positive"),
            "expected attempt_no CHECK violation, got: {error}"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn intake_outbox_unique_message_attempt_blocks_duplicate_attempt_no() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        insert_minimal_row(&pool, "ch-attempt", "msg-1", 1, "done")
            .await
            .expect("first attempt insert");

        let result = insert_minimal_row(&pool, "ch-attempt", "msg-1", 1, "done").await;
        let error = result.expect_err("duplicate attempt_no must be rejected");
        assert!(
            error
                .to_string()
                .contains("intake_outbox_unique_message_attempt"),
            "expected 3-tuple constraint violation, got: {error}"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn intake_outbox_one_open_route_per_channel_blocks_second_open_row() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        insert_minimal_row(&pool, "ch-open", "msg-A", 1, "pending")
            .await
            .expect("first open row");

        let result = insert_minimal_row(&pool, "ch-open", "msg-B", 1, "pending").await;
        let error = result.expect_err("second OPEN row must be rejected");
        assert!(
            error
                .to_string()
                .contains("intake_outbox_one_open_route_per_channel"),
            "expected partial-unique-index violation, got: {error}"
        );

        sqlx::query(
            "UPDATE intake_outbox SET status='done', completed_at=NOW()
             WHERE channel_id='ch-open' AND user_msg_id='msg-A' AND attempt_no=1",
        )
        .execute(&pool)
        .await
        .expect("transition to done");

        insert_minimal_row(&pool, "ch-open", "msg-B", 1, "pending")
            .await
            .expect("fresh OPEN row after parent terminal");

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn intake_outbox_dispatched_extension_is_dormant_without_dispatched_rows() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        for (offset, status) in [
            "pending",
            "claimed",
            "accepted",
            "spawned",
            "done",
            "failed_pre_accept",
            "failed_post_accept",
        ]
        .into_iter()
        .enumerate()
        {
            insert_minimal_row(
                &pool,
                &format!("ch-dormant-{offset}"),
                &format!("msg-dormant-{offset}"),
                1,
                status,
            )
            .await
            .expect("seed pre-dispatched lifecycle row"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
        }

        let dispatched_rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT FROM intake_outbox WHERE status = 'dispatched'",
        )
        .fetch_one(&pool)
        .await
        .expect("count dispatched rows"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
        assert_eq!(
            dispatched_rows, 0,
            "fixture must prove dormancy without manufacturing dispatched behavior"
        );

        let prior_statuses = ["pending", "claimed", "accepted", "spawned"]
            .map(|status| format!("'{status}'"))
            .join(", ");
        let prior_sql = format!(
            "SELECT id FROM intake_outbox
             WHERE status IN ({prior_statuses})
             ORDER BY id"
        );
        let old_ids: Vec<i64> = sqlx::query_scalar(AssertSqlSafe(prior_sql))
            .fetch_all(&pool)
            .await
            .expect("select pre-T2-M open rows"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
        let widened_sql = format!(
            "SELECT id FROM intake_outbox
             WHERE status IN ({INTAKE_OUTBOX_OPEN_STATUSES_SQL})
             ORDER BY id"
        );
        let widened_ids: Vec<i64> = sqlx::query_scalar(AssertSqlSafe(widened_sql))
            .fetch_all(&pool)
            .await
            .expect("select T2-M open rows"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
        assert_eq!(
            widened_ids, old_ids,
            "adding an unwritten dispatched status must leave query results unchanged"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn intake_outbox_sr1_schema_enforces_unknown_clock_and_indexes_pg() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let missing_clock =
            insert_minimal_row(&pool, "ch-dispatched", "msg-no-clock", 1, "dispatched")
                .await
                .expect_err("dispatched without dispatched_at must fail closed");
        assert!(
            missing_clock
                .to_string()
                .contains("intake_outbox_dispatched_requires_clock"),
            "expected named dispatch-clock CHECK violation, got: {missing_clock}"
        );

        sqlx::query(
            "INSERT INTO intake_outbox (
                target_instance_id, forwarded_by_instance_id, required_labels,
                channel_id, user_msg_id, request_owner_id, request_owner_name,
                user_text, turn_kind, agent_id, status, attempt_no, dispatched_at
             ) VALUES (
                'worker-1', 'leader-1', '[]'::JSONB,
                'ch-dispatched', 'msg-clock', 'user-1', 'Tester',
                'hello', 'standard', 'agent-x', 'dispatched', 1, NOW()
             )",
        )
        .execute(&pool)
        .await
        .expect("dispatched with a clock must satisfy both CHECKs"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module
        let error = insert_minimal_row(&pool, "ch-dispatched", "msg-B", 1, "pending")
            .await
            .expect_err("clocked dispatched must retain the channel open-route fence");
        assert!(
            error
                .to_string()
                .contains("intake_outbox_one_open_route_per_channel"),
            "expected named open-route index violation after dispatched row, got: {error}"
        );

        insert_minimal_row(&pool, "ch-unknown", "msg-unknown", 1, "unknown")
            .await
            .expect("official unknown must satisfy intake_outbox_status_check"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
        let decoded: IntakeOutboxStatus = sqlx::query_scalar(
            "SELECT status FROM intake_outbox
             WHERE channel_id='ch-unknown' AND user_msg_id='msg-unknown'",
        )
        .fetch_one(&pool)
        .await
        .expect("decode official unknown through the typed SQLx codec"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module
        assert_eq!(decoded, IntakeOutboxStatus::Unknown);
        assert_eq!(decoded.to_string(), "unknown");
        assert!(
            !decoded.is_open(),
            "official unknown must release its route"
        );
        insert_minimal_row(&pool, "ch-unknown", "msg-after-unknown", 1, "pending")
            .await
            .expect("a same-channel pending row is allowed after terminal unknown"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module

        let future = insert_minimal_row(&pool, "ch-future", "msg-future", 1, "future_status")
            .await
            .expect_err("unregistered future_status must remain rejected");
        assert!(
            future.to_string().contains("intake_outbox_status_check"),
            "expected named status CHECK violation for future_status, got: {future}"
        );

        for (index, table, column_or_expression, predicate) in [
            (
                "idx_intake_outbox_stale_dispatched",
                "intake_outbox",
                "dispatched_at",
                "(status = 'dispatched'::text)",
            ),
            (
                "idx_delivery_journal_intake_binding",
                "delivery_journal_events",
                "(canonical_payload ->> 'intake_outbox_id'::text)",
                "(event_kind = 'O'::text)",
            ),
        ] {
            let catalog: (String, String, String, bool, i16, i16, String, String) = sqlx::query_as(
                "SELECT index_ns.nspname, table_ns.nspname, t.relname, i.indisvalid,
                        i.indnkeyatts, i.indnatts,
                        pg_get_indexdef(i.indexrelid, 1, true),
                        pg_get_expr(i.indpred, i.indrelid)
                   FROM pg_index i
                   JOIN pg_class c ON c.oid = i.indexrelid
                   JOIN pg_class t ON t.oid = i.indrelid
                   JOIN pg_namespace index_ns ON index_ns.oid = c.relnamespace
                   JOIN pg_namespace table_ns ON table_ns.oid = t.relnamespace
                  WHERE index_ns.nspname = 'public' AND c.relname = $1",
            )
            .bind(index)
            .fetch_one(&pool)
            .await
            .expect("read S-R1 concurrent index catalog contract"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module
            assert_eq!(catalog.0, "public", "{index} index must live in public");
            assert_eq!(catalog.1, "public", "{index} table must live in public");
            assert_eq!(catalog.2, table, "{index} must bind the intended table");
            assert!(catalog.3, "fresh migration must build valid index {index}");
            assert_eq!(catalog.4, 1, "{index} must have exactly one key attribute");
            assert_eq!(catalog.5, 1, "{index} must not have INCLUDE attributes");
            assert_eq!(
                catalog.6, column_or_expression,
                "{index} must retain its exact indexed expression"
            );
            assert_eq!(
                catalog.7, predicate,
                "{index} must retain its exact partial predicate"
            );
        }

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn intake_outbox_touch_updated_at_trigger_advances_on_update() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        insert_minimal_row(&pool, "ch-trig", "msg-T", 1, "pending")
            .await
            .expect("seed row");

        let row = sqlx::query(
            "SELECT created_at, updated_at FROM intake_outbox
             WHERE channel_id='ch-trig' AND user_msg_id='msg-T' AND attempt_no=1",
        )
        .fetch_one(&pool)
        .await
        .expect("load timestamps");
        let initial_updated_at: chrono::DateTime<chrono::Utc> = row
            .try_get("updated_at")
            .expect("decode initial updated_at");

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        sqlx::query(
            "UPDATE intake_outbox SET last_error='probe'
             WHERE channel_id='ch-trig' AND user_msg_id='msg-T' AND attempt_no=1",
        )
        .execute(&pool)
        .await
        .expect("update last_error");

        let new_updated_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT updated_at FROM intake_outbox
             WHERE channel_id='ch-trig' AND user_msg_id='msg-T' AND attempt_no=1",
        )
        .fetch_one(&pool)
        .await
        .expect("read new updated_at");

        assert!(
            new_updated_at > initial_updated_at,
            "updated_at must advance on UPDATE: was {initial_updated_at}, now {new_updated_at}"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn intake_outbox_parent_on_delete_set_null_preserves_child() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        insert_minimal_row(&pool, "ch-cascade", "msg-X", 1, "failed_pre_accept")
            .await
            .expect("seed parent");
        let parent_id: i64 = sqlx::query_scalar(
            "SELECT id FROM intake_outbox
             WHERE channel_id='ch-cascade' AND user_msg_id='msg-X' AND attempt_no=1",
        )
        .fetch_one(&pool)
        .await
        .expect("load parent id");

        sqlx::query(
            "INSERT INTO intake_outbox (
                target_instance_id, forwarded_by_instance_id, required_labels,
                channel_id, user_msg_id, request_owner_id, request_owner_name,
                user_text, turn_kind, agent_id,
                status, attempt_no, parent_outbox_id
             ) VALUES (
                'leader-1', 'leader-1', '[]'::JSONB,
                'ch-cascade', 'msg-X', 'user-1', 'Tester',
                'hello', 'standard', 'agent-x',
                'done', 2, $1
             )",
        )
        .bind(parent_id)
        .execute(&pool)
        .await
        .expect("seed child");

        let pre_delete: Option<i64> = sqlx::query_scalar(
            "SELECT parent_outbox_id FROM intake_outbox
             WHERE channel_id='ch-cascade' AND user_msg_id='msg-X' AND attempt_no=2",
        )
        .fetch_one(&pool)
        .await
        .expect("read parent ref");
        assert_eq!(pre_delete, Some(parent_id));

        let deleted = sqlx::query("DELETE FROM intake_outbox WHERE id = $1")
            .bind(parent_id)
            .execute(&pool)
            .await
            .expect("delete parent")
            .rows_affected();
        assert_eq!(deleted, 1, "parent must delete cleanly");

        let child_after: Option<i64> = sqlx::query_scalar(
            "SELECT parent_outbox_id FROM intake_outbox
             WHERE channel_id='ch-cascade' AND user_msg_id='msg-X' AND attempt_no=2",
        )
        .fetch_one(&pool)
        .await
        .expect("read child after parent delete");
        assert_eq!(
            child_after, None,
            "child's parent_outbox_id must be NULLed by ON DELETE SET NULL"
        );

        let child_id_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT FROM intake_outbox
             WHERE channel_id='ch-cascade' AND user_msg_id='msg-X' AND attempt_no=2",
        )
        .fetch_one(&pool)
        .await
        .expect("count child");
        assert_eq!(child_id_count, 1, "child row must NOT cascade-delete");

        pool.close().await;
        pg_db.drop().await;
    }

    async fn insert_minimal_row(
        pool: &sqlx::PgPool,
        channel_id: &str,
        user_msg_id: &str,
        attempt_no: i32,
        status: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO intake_outbox (
                target_instance_id, forwarded_by_instance_id, required_labels,
                channel_id, user_msg_id, request_owner_id, request_owner_name,
                user_text, turn_kind, agent_id,
                status, attempt_no
             ) VALUES (
                'worker-1', 'leader-1', '[]'::JSONB,
                $1, $2, 'user-1', 'Tester',
                'hello', 'standard', 'agent-x',
                $3, $4
             )",
        )
        .bind(channel_id)
        .bind(user_msg_id)
        .bind(status)
        .bind(attempt_no)
        .execute(pool)
        .await
        .map(|_| ())
    }
}

#[cfg(test)]
mod postgres_tests;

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
    pub verified_human: Option<bool>,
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
    pub verified_human: Option<bool>,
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

macro_rules! pending_sql {
    ($columns:literal, $values:literal) => {
        concat!(
            "INSERT INTO intake_outbox (
                target_instance_id, forwarded_by_instance_id, required_labels, channel_id, user_msg_id,
                request_owner_id, request_owner_name, user_text, reply_context,
                has_reply_boundary, dm_hint, turn_kind, merge_consecutive, reply_to_user_message,
                defer_watcher_resume, wait_for_completion, preserve_on_cancel, agent_id, provider,
                execution_requirements, attachment_refs, replay_source_message_ids, verified_human,
                status, attempt_no, parent_outbox_id", $columns,
            ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
                       $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26",
            $values, ") RETURNING id"
        )
    };
}

macro_rules! bind_pending {
    ($query:expr, $row:ident, $target:expr, $attempt:expr, $parent:expr) => {
        bind_pending!(@fields $query.bind($target), $row,
            forwarded_by_instance_id, required_labels, channel_id, user_msg_id,
            request_owner_id, request_owner_name, user_text, reply_context,
            has_reply_boundary, dm_hint, turn_kind, merge_consecutive, reply_to_user_message,
            defer_watcher_resume, wait_for_completion, preserve_on_cancel, agent_id, provider,
            execution_requirements, attachment_refs, replay_source_message_ids, verified_human
        )
        .bind(IntakeOutboxStatus::Pending)
        .bind($attempt)
        .bind($parent)
    };
    (@fields $query:expr, $row:ident, $($field:ident),+) => {
        $query $(.bind(&$row.$field))+
    };
}

const INSERT_PENDING_SQL: &str = pending_sql!("", "");

pub async fn insert_pending(
    pool: &PgPool,
    payload: &InsertPendingPayload,
    attempt_no: i32,
    parent_outbox_id: Option<i64>,
) -> Result<i64, sqlx::Error> {
    let target = &payload.target_instance_id;
    let query = sqlx::query_scalar(INSERT_PENDING_SQL);
    bind_pending!(query, payload, target, attempt_no, parent_outbox_id)
        .fetch_one(pool)
        .await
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandoverAttempt {
    pub attempt_no: i32,
    pub open: bool,
}

pub async fn handed_over_attempt(
    pool: &PgPool,
    channel_id: &str,
    user_msg_id: &str,
    provider: &str,
    instance_id: &str,
) -> Result<Option<HandoverAttempt>, sqlx::Error> {
    let open = crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
    let row: Option<(String, String, i32, bool)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT provider, target_instance_id, attempt_no, status IN ({open})
           FROM intake_outbox
          WHERE channel_id = $1 AND user_msg_id = $2 AND NOT replay_only
          ORDER BY attempt_no DESC, id DESC
          LIMIT 1"
    )))
    .bind(channel_id)
    .bind(user_msg_id)
    .fetch_optional(pool)
    .await?;
    Ok(row
        .filter(|(last_provider, target, _, _)| {
            !last_provider.eq_ignore_ascii_case(provider) && target == instance_id
        })
        .map(|(_, _, attempt_no, open)| HandoverAttempt {
            attempt_no: attempt_no + 1,
            open,
        }))
}

pub async fn holds_message(
    pool: &PgPool,
    provider: &str,
    channel_id: u64,
    user_msg_id: u64,
) -> Result<bool, sqlx::Error> {
    let open = crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM intake_outbox
          WHERE provider = $1 AND channel_id = $2
            AND (user_msg_id = $3 OR $3 = ANY(replay_source_message_ids))
            AND (status IN ({open}) OR routing_state = 'held')
            AND routing_state IS DISTINCT FROM 'superseded')"
    )))
    .bind(provider)
    .bind(channel_id.to_string())
    .bind(user_msg_id.to_string())
    .fetch_one(pool)
    .await
}

pub async fn joined_running_turn(
    pool: &PgPool,
    channel_id: u64,
    user_msg_id: u64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM agy_acp_steering WHERE channel_id = $1 AND message_id = $2)",
    )
    .bind(channel_id.to_string())
    .bind(user_msg_id.to_string())
    .fetch_one(pool)
    .await
}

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
mod migration_pg_tests {
    use crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
    use crate::db::test_postgres_db::TestPostgresDb;
    use sqlx::AssertSqlSafe;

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
        let family: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT FROM intake_outbox WHERE channel_id = 'ch-g'",
        )
        .fetch_one(&pool)
        .await
        .expect("count family"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
        assert_eq!(family, 1, "migration must not insert a retry attempt");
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
}

#[cfg(test)]
mod postgres_tests;

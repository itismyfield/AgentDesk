use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

use crate::dispatch::CancelTransitionMeta;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleasedSlot {
    pub agent_id: String,
    pub slot_index: i64,
}

pub(crate) struct RunCleanupTask {
    pub(crate) id: i64,
    pub(crate) run_ids: Vec<String>,
    pub(crate) dispatch_ids: Vec<String>,
    pub(crate) released_slots: Vec<ReleasedSlot>,
    pub(crate) pending_emits: Vec<CancelTransitionMeta>,
    pub(crate) emitted: bool,
    pub(crate) card_rollback_tasks: Vec<(String, Option<String>)>,
    pub(crate) card_rollback_source: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AttemptRecord {
    Recorded { dead_lettered: bool },
    Unrecorded,
}

impl AttemptRecord {
    pub(super) fn dead_lettered(self) -> bool {
        matches!(
            self,
            AttemptRecord::Recorded {
                dead_lettered: true
            }
        )
    }

    pub(super) fn unrecorded(self) -> bool {
        matches!(self, AttemptRecord::Unrecorded)
    }
}

const TASK_COLUMNS: &str = "id, run_ids, dispatch_ids, released_slots, pending_emits, emitted, card_rollback_tasks, card_rollback_source";

const REPLAY_BATCH_LIMIT: i64 = 50;

pub const MAX_CLEANUP_ATTEMPTS: i32 = 10;

pub const MAX_BACKOFF_SECONDS: i64 = 256;

pub const CLAIM_LEASE_SECONDS: i64 = 300;

fn claim_owner_tag() -> String {
    format!("pid:{}", std::process::id())
}

pub async fn enqueue_run_cleanup_task_on_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_ids: &[String],
    dispatch_ids: &[String],
    released_slots: &[ReleasedSlot],
    pending_emits: &[CancelTransitionMeta],
    card_rollback_tasks: &[(String, Option<String>)],
    card_rollback_source: Option<&str>,
) -> Result<i64, String> {
    let released_json = serde_json::to_value(released_slots)
        .map_err(|error| format!("serialize auto-queue cleanup released slots: {error}"))?;
    let emits_json = serde_json::to_value(pending_emits)
        .map_err(|error| format!("serialize auto-queue cleanup pending emits: {error}"))?;
    let card_tasks_json = serde_json::to_value(
        card_rollback_tasks
            .iter()
            .map(|(card_id, dispatch_id)| {
                serde_json::json!({
                    "card_id": card_id,
                    "dispatch_id": dispatch_id,
                })
            })
            .collect::<Vec<_>>(),
    )
    .map_err(|error| format!("serialize auto-queue cleanup card rollback tasks: {error}"))?;
    sqlx::query_scalar::<_, i64>(
        "INSERT INTO auto_queue_run_cleanup_tasks
            (run_ids, dispatch_ids, released_slots, pending_emits, card_rollback_tasks, card_rollback_source)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id",
    )
    .bind(run_ids)
    .bind(dispatch_ids)
    .bind(released_json)
    .bind(emits_json)
    .bind(card_tasks_json)
    .bind(card_rollback_source)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| format!("enqueue auto-queue run cleanup task: {error}"))
}

fn parse_card_rollback_dispatch_id(item: &serde_json::Value) -> Result<Option<String>, String> {
    match item.get("dispatch_id") {
        Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(dispatch_id)) => Ok(Some(dispatch_id.clone())),
        None => Err("missing dispatch_id".to_string()),
        Some(_) => Err("invalid dispatch_id: expected null or string".to_string()),
    }
}

pub(super) fn task_from_row(row: &sqlx::postgres::PgRow) -> Result<RunCleanupTask, String> {
    let released_slots: serde_json::Value = row
        .try_get("released_slots")
        .map_err(|error| format!("decode auto-queue cleanup released slots: {error}"))?;
    let pending_emits: serde_json::Value = row
        .try_get("pending_emits")
        .map_err(|error| format!("decode auto-queue cleanup pending emits: {error}"))?;
    let card_rollback_tasks_json: serde_json::Value = row
        .try_get("card_rollback_tasks")
        .map_err(|error| format!("decode auto-queue cleanup card rollback tasks: {error}"))?;
    let card_rollback_tasks: Vec<(String, Option<String>)> = card_rollback_tasks_json
        .as_array()
        .ok_or_else(|| "card_rollback_tasks is not an array".to_string())?
        .iter()
        .map(|item| {
            let card_id = item
                .get("card_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing or invalid card_id".to_string())?
                .to_string();
            let dispatch_id = parse_card_rollback_dispatch_id(item)?;
            Ok((card_id, dispatch_id))
        })
        .collect::<Result<Vec<_>, String>>()
        .map_err(|error| format!("parse auto-queue cleanup card rollback tasks: {error}"))?;
    Ok(RunCleanupTask {
        id: row
            .try_get("id")
            .map_err(|error| format!("decode auto-queue cleanup id: {error}"))?,
        run_ids: row
            .try_get("run_ids")
            .map_err(|error| format!("decode auto-queue cleanup run ids: {error}"))?,
        dispatch_ids: row
            .try_get("dispatch_ids")
            .map_err(|error| format!("decode auto-queue cleanup dispatch ids: {error}"))?,
        released_slots: serde_json::from_value(released_slots)
            .map_err(|error| format!("parse auto-queue cleanup released slots: {error}"))?,
        pending_emits: serde_json::from_value(pending_emits)
            .map_err(|error| format!("parse auto-queue cleanup pending emits: {error}"))?,
        emitted: row
            .try_get("emitted")
            .map_err(|error| format!("decode auto-queue cleanup emitted flag: {error}"))?,
        card_rollback_tasks,
        card_rollback_source: row
            .try_get("card_rollback_source")
            .map_err(|error| format!("decode auto-queue cleanup card rollback source: {error}"))?,
    })
}

#[cfg(any(test, feature = "test-support"))]
pub async fn pending_run_cleanup_task_count_pg(pool: &PgPool) -> Result<i64, String> {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM auto_queue_run_cleanup_tasks")
        .fetch_one(pool)
        .await
        .map_err(|error| format!("count auto-queue run cleanup tasks: {error}"))
}

pub(super) async fn run_cleanup_task_exists_pg(pool: &PgPool, id: i64) -> Result<bool, String> {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM auto_queue_run_cleanup_tasks WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .map(|count| count > 0)
        .map_err(|error| format!("probe auto-queue run cleanup task {id}: {error}"))
}

pub(super) async fn claim_run_cleanup_task_pg(
    pool: &PgPool,
    id: i64,
) -> Result<Option<RunCleanupTask>, String> {
    let sql = format!(
        "UPDATE auto_queue_run_cleanup_tasks AS t
         SET claim_owner = $2,
             claimed_at = NOW(),
             updated_at = NOW()
         FROM (
             SELECT id
             FROM auto_queue_run_cleanup_tasks
             WHERE id = $1
               AND dead_lettered_at IS NULL
               AND next_attempt_at <= NOW()
               AND (claimed_at IS NULL
                    OR claimed_at < NOW() - ($3::BIGINT * INTERVAL '1 second'))
             FOR UPDATE SKIP LOCKED
         ) AS c
         WHERE t.id = c.id
         RETURNING {}",
        TASK_COLUMNS
            .split(", ")
            .map(|column| format!("t.{column}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(claim_owner_tag())
        .bind(CLAIM_LEASE_SECONDS)
        .fetch_optional(pool)
        .await
        .map_err(|error| format!("claim auto-queue run cleanup task {id}: {error}"))?;
    row.as_ref().map(task_from_row).transpose()
}

pub(super) async fn claim_run_cleanup_task_batch_pg(
    pool: &PgPool,
) -> Result<Vec<sqlx::postgres::PgRow>, String> {
    let sql = format!(
        "UPDATE auto_queue_run_cleanup_tasks AS t
         SET claim_owner = $1,
             claimed_at = NOW(),
             updated_at = NOW()
         FROM (
             SELECT id
             FROM auto_queue_run_cleanup_tasks
             WHERE dead_lettered_at IS NULL
               AND next_attempt_at <= NOW()
               AND (claimed_at IS NULL
                    OR claimed_at < NOW() - ($2::BIGINT * INTERVAL '1 second'))
             ORDER BY next_attempt_at ASC, created_at ASC, id ASC
             LIMIT $3
             FOR UPDATE SKIP LOCKED
         ) AS c
         WHERE t.id = c.id
         RETURNING {}",
        TASK_COLUMNS
            .split(", ")
            .map(|column| format!("t.{column}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(claim_owner_tag())
        .bind(CLAIM_LEASE_SECONDS)
        .bind(REPLAY_BATCH_LIMIT)
        .fetch_all(pool)
        .await
        .map_err(|error| format!("claim pending auto-queue run cleanup tasks: {error}"))
}

pub(super) async fn record_task_failure_pg(pool: &PgPool, id: i64, error: &str) -> AttemptRecord {
    match sqlx::query_scalar::<_, bool>(
        "UPDATE auto_queue_run_cleanup_tasks
         SET attempts = attempts + 1,
             last_error = $2,
             next_attempt_at = NOW()
                 + (LEAST(
                        $3::BIGINT,
                        POWER(2::NUMERIC, LEAST(attempts + 1, 8))::BIGINT
                    ) * INTERVAL '1 second'),
             dead_lettered_at = CASE
                 WHEN attempts + 1 >= $4 THEN NOW()
                 ELSE dead_lettered_at
             END,
             claim_owner = NULL,
             claimed_at = NULL,
             updated_at = NOW()
         WHERE id = $1
         RETURNING dead_lettered_at IS NOT NULL",
    )
    .bind(id)
    .bind(error)
    .bind(MAX_BACKOFF_SECONDS)
    .bind(MAX_CLEANUP_ATTEMPTS)
    .fetch_optional(pool)
    .await
    {
        Ok(dead_lettered) => AttemptRecord::Recorded {
            dead_lettered: dead_lettered.unwrap_or(false),
        },
        Err(update_error) => {
            tracing::warn!(
                task_id = id,
                error = %update_error,
                "[auto-queue] failed to record cleanup task retry state"
            );
            AttemptRecord::Unrecorded
        }
    }
}

pub(crate) async fn dead_lettered_run_cleanup_task_count_pg(pool: &PgPool) -> Result<i64, String> {
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::BIGINT FROM auto_queue_run_cleanup_tasks
         WHERE dead_lettered_at IS NOT NULL",
    )
    .fetch_one(pool)
    .await
    .map_err(|error| format!("count dead-lettered auto-queue run cleanup tasks: {error}"))
}

pub(super) async fn dead_letter_task_pg(pool: &PgPool, id: i64, error: &str) -> bool {
    if let Err(update_error) = sqlx::query(
        "UPDATE auto_queue_run_cleanup_tasks
         SET dead_lettered_at = NOW(),
             last_error = $2,
             claim_owner = NULL,
             claimed_at = NULL,
             updated_at = NOW()
         WHERE id = $1",
    )
    .bind(id)
    .bind(error)
    .execute(pool)
    .await
    {
        tracing::warn!(
            task_id = id,
            error = %update_error,
            "[auto-queue] failed to dead-letter cleanup task"
        );
        return false;
    }
    true
}

pub(super) async fn release_and_persist_slots_for_task_pg(
    pool: &PgPool,
    task: &RunCleanupTask,
) -> Result<(Vec<ReleasedSlot>, usize), String> {
    let mut tx = pool.begin().await.map_err(|error| {
        format!(
            "begin postgres slot release for cleanup task {}: {error}",
            task.id
        )
    })?;

    let rows = sqlx::query(
        "UPDATE auto_queue_slots
         SET assigned_run_id = NULL,
             assigned_thread_group = NULL,
             updated_at = NOW()
         WHERE assigned_run_id = ANY($1)
         RETURNING agent_id, slot_index",
    )
    .bind(&task.run_ids)
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| {
        format!(
            "release postgres slots for cleanup task {}: {error}",
            task.id
        )
    })?;

    let newly_released = rows.len();
    let mut merged = task.released_slots.clone();
    for row in rows {
        let agent_id = row
            .try_get::<String, _>("agent_id")
            .map_err(|error| format!("decode released slot agent: {error}"))?;
        let slot_index = row
            .try_get::<i64, _>("slot_index")
            .map_err(|error| format!("decode released slot index: {error}"))?;
        let slot = ReleasedSlot {
            agent_id,
            slot_index,
        };
        if !merged.contains(&slot) {
            merged.push(slot);
        }
    }

    if merged != task.released_slots {
        let payload = serde_json::to_value(&merged)
            .map_err(|error| format!("serialize auto-queue cleanup released slots: {error}"))?;
        sqlx::query(
            "UPDATE auto_queue_run_cleanup_tasks
             SET released_slots = $2,
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(task.id)
        .bind(payload)
        .execute(&mut *tx)
        .await
        .map_err(|error| {
            format!(
                "persist auto-queue cleanup released slots for task {}: {error}",
                task.id
            )
        })?;
    }

    tx.commit().await.map_err(|error| {
        format!(
            "commit postgres slot release for cleanup task {}: {error}",
            task.id
        )
    })?;

    Ok((merged, newly_released))
}

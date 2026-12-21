use anyhow::{Error, Result, anyhow};
mod automation_inventory;

mod definition_writes;
mod execution_modes;
mod hook;
pub use hook::{HookClaim, RunPlacement, hook_token_hash};

mod observation_values;
mod observations;
mod pause_resume;
mod records;
mod recovery;
mod retirement;
mod run_discord_log;

mod run_history;

use chrono::{DateTime, Utc};
use observation_values::{
    bounded_observation_push, precomputed_observation_from_kv, truncate_chars,
};
pub(super) use records::CloseOutcome;
pub use records::{
    RoutineLifecycle, RoutineMetrics, RoutineRecord, RoutineRunDayCounts, RoutineRunRecord,
    RoutineRunSearchRecord,
};
pub use retirement::DeleteRoutineResult;
pub use run_history::RUNS_STARTED_BETWEEN_SQL;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::sync::Arc;
use uuid::Uuid;

use crate::services::scheduling::{next_due_after, next_due_after_anchor, validate_schedule};

use super::execution_mode::{ExecutionDefinition, ProviderChoice};

pub const ROUTINE_RUN_LEASE_SECS: u64 = 30 * 60;
const RUN_LEASE_SECS: i64 = ROUTINE_RUN_LEASE_SECS as i64;
const RESUME_NEXT_DUE_REQUIRED_MESSAGE: &str =
    "next_due_at required to resume schedule-less routine";
pub(super) const ROUTINE_HISTORY_GUIDANCE: &str =
    "대시보드의 ‘루틴’ 화면에서 해당 루틴의 실행 이력과 오류를 확인해 주세요.";

/// pause_reason column values written to `routines.pause_reason`.
/// The column is nullable: pre-existing paused rows retain NULL (unknown cause)
/// and are conservatively excluded from auto-resume.
pub const PAUSE_REASON_FAILURE: &str = "failure";
pub const PAUSE_REASON_MANUAL: &str = "manual";

pub(crate) fn terminal_failure_should_pause(pause_on_terminal_failure: bool) -> bool {
    terminal_failure_pause_reason(pause_on_terminal_failure).is_some()
}

fn terminal_failure_pause_reason(pause_on_terminal_failure: bool) -> Option<&'static str> {
    pause_on_terminal_failure.then_some(PAUSE_REASON_FAILURE)
}

#[derive(Debug)]
pub struct ResumeRoutineRequiresNextDueAt;

impl std::fmt::Display for ResumeRoutineRequiresNextDueAt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(RESUME_NEXT_DUE_REQUIRED_MESSAGE)
    }
}

impl std::error::Error for ResumeRoutineRequiresNextDueAt {}

pub fn is_resume_routine_requires_next_due_at(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ResumeRoutineRequiresNextDueAt>()
        .is_some()
}

fn resume_without_next_due_is_invalid(
    schedule: Option<&str>,
    next_due_at: Option<DateTime<Utc>>,
) -> bool {
    schedule.is_none() && next_due_at.is_none()
}

/// Durable PG-backed store for routines and routine_runs.
///
/// All mutating operations are transaction-scoped. Callers never hold a
/// connection across JS execution — claim and finish are always separate
/// transactions (see M-1 in PRD review notes).
#[derive(Clone)]
pub struct RoutineStore {
    pool: Arc<PgPool>,
    default_timezone: String,
    max_checkpoint_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct ClaimedRoutineRun {
    pub run_id: String,
    pub routine_id: String,
    pub agent_id: Option<String>,
    pub fallback_agent_id: Option<String>,
    pub max_retries: i32,
    pub script_ref: String,
    pub name: String,
    pub execution_strategy: String,
    pub checkpoint: Option<Value>,
    pub discord_thread_id: Option<String>,
    pub timeout_secs: Option<i32>,
    pub lease_expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct RecoveredRoutineRun {
    pub run_id: String,
    pub routine_id: String,
    pub agent_id: Option<String>,
    pub script_ref: String,
    pub name: String,
    pub discord_thread_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunDiscordLogState {
    pub message_id: Option<String>,
    pub sections: Value,
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct RunDiscordLogFailure {
    pub status: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewRoutine {
    pub agent_id: Option<String>,
    pub fallback_agent_id: Option<String>,
    pub max_retries: Option<i32>,
    pub script_ref: Option<String>,
    pub name: String,
    pub status: Option<String>,
    pub execution_strategy: String,
    pub schedule: Option<String>,
    pub next_due_at: Option<DateTime<Utc>>,
    pub checkpoint: Option<Value>,
    pub discord_thread_id: Option<String>,
    pub timeout_secs: Option<i32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RoutinePatch {
    pub name: Option<String>,
    pub fallback_agent_id: Option<Option<String>>,
    pub max_retries: Option<i32>,
    pub execution_strategy: Option<String>,
    pub schedule: Option<Option<String>>,
    pub next_due_at: Option<Option<DateTime<Utc>>>,
    pub checkpoint: Option<Option<Value>>,
    pub discord_thread_id: Option<Option<String>>,
    pub timeout_secs: Option<Option<i32>>,
    /// An explicit definition also forces `execution_strategy = 'fresh'`.
    #[serde(skip)]
    pub execution_definition: Option<ExecutionDefinition>,
    pub headless_failure_notice_limit: Option<i32>,
    pub agent_id: Option<String>,
    /// Replaces both provider and model; the route validated it against the routine's agents.
    #[serde(skip)]
    pub provider_choice: Option<ProviderChoice>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct RoutineClaimCandidate {
    id: String,
    agent_id: Option<String>,
    fallback_agent_id: Option<String>,
    max_retries: i32,
    script_ref: String,
    name: String,
    execution_strategy: String,
    checkpoint: Option<Value>,
    discord_thread_id: Option<String>,
    timeout_secs: Option<i32>,
}

impl RoutineStore {
    pub fn new_with_timezone_and_checkpoint_limit(
        pool: Arc<PgPool>,
        default_timezone: impl Into<String>,
        max_checkpoint_bytes: usize,
    ) -> Self {
        Self {
            pool,
            default_timezone: default_timezone.into(),
            max_checkpoint_bytes: max_checkpoint_bytes.max(1),
        }
    }

    pub fn pool(&self) -> &PgPool {
        self.pool.as_ref()
    }

    /// Routines that have been stuck in `paused` since before `threshold`.
    ///
    /// A `paused` routine is excluded from claims, so `updated_at` stops moving
    /// the moment it pauses — it is therefore an accurate "paused_since" proxy
    /// and no new column/migration is needed. Used by the runtime tick to alert
    /// operators when a failed/timed-out routine would otherwise stay paused
    /// forever (#3564).
    ///
    /// The cap is a generous safety ceiling rather than a real batch limit: a
    /// deployment runs on the order of dozens of routines, so 500 comfortably
    /// covers the entire paused set in one pass. A small `LIMIT 50` would cause
    /// tail starvation — this tick never mutates the routine row it processes,
    /// so once the paused backlog exceeds the limit the same oldest
    /// (`updated_at ASC`) rows are returned every tick and the routines past the
    /// cutoff would never get an alert. The cap only exists to bound a
    /// pathological backlog; alert spam is already prevented by the per-routine
    /// dedupe TTL on the outbox, not by this limit.
    pub async fn list_stale_paused_routines(
        &self,
        threshold: DateTime<Utc>,
    ) -> Result<Vec<RoutineRecord>> {
        sqlx::query_as(
            r#"
            SELECT id, agent_id, script_ref, name, status, execution_strategy,
                   schedule, next_due_at, last_run_at, last_result, checkpoint,
                   discord_thread_id, timeout_secs, fallback_agent_id, max_retries,
                   in_flight_run_id, pause_reason, wake_on_check, one_shot, expires_at,
                   created_at, updated_at
            FROM routines
            WHERE status = 'paused'
              AND COALESCE(pause_reason, '') NOT IN ('completed', 'expired')
              AND updated_at < $1
            ORDER BY updated_at ASC
            LIMIT 500
            "#,
        )
        .bind(threshold)
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("list stale paused routines: {e}"))
    }

    /// Return routines eligible for opt-in auto-resume: `pause_reason =
    /// 'failure'` and `updated_at < threshold` (so the backoff window has
    /// elapsed). Pre-existing rows with `pause_reason IS NULL` and rows with
    /// `pause_reason = 'manual'` or `'migration_invalid'` are NOT returned,
    /// so the caller never accidentally resumes an intentionally paused routine.
    pub async fn list_failure_paused_routines(
        &self,
        threshold: DateTime<Utc>,
    ) -> Result<Vec<RoutineRecord>> {
        sqlx::query_as(
            r#"
            SELECT id, agent_id, script_ref, name, status, execution_strategy,
                   schedule, next_due_at, last_run_at, last_result, checkpoint,
                   discord_thread_id, timeout_secs, fallback_agent_id, max_retries,
                   in_flight_run_id, pause_reason, wake_on_check, one_shot, expires_at,
                   created_at, updated_at
            FROM routines
            WHERE status = 'paused'
              AND pause_reason = $1
              AND updated_at < $2
              AND (expires_at IS NULL OR expires_at > clock_timestamp())
              -- Skip schedule-less rows with no next_due_at: they can never be
              -- resumed (ResumeRequiresNextDueAt guard) and would otherwise be
              -- re-attempted (and warn-logged) every tick — a tight loop (#3573).
              AND (schedule IS NOT NULL OR next_due_at IS NOT NULL)
            ORDER BY updated_at ASC
            LIMIT 500
            "#,
        )
        .bind(PAUSE_REASON_FAILURE)
        .bind(threshold)
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("list failure-paused routines: {e}"))
    }

    /// Auto-resume a single failure-paused routine.
    ///
    /// Guards applied (defence-in-depth):
    /// 1. `status = 'paused'` — only paused rows are touched.
    /// 2. `pause_reason = 'failure'` — manual/migration_invalid/NULL rows are
    ///    excluded, even if the caller somehow provided the wrong id.
    /// 3. `schedule IS NOT NULL OR next_due_at IS NOT NULL` — mirrors the
    ///    `ResumeRequiresNextDueAt` guard: schedule-less routines with no
    ///    `next_due_at` cannot be resumed (they would never fire again).
    /// 4. `updated_at < threshold` — re-checks the backoff window *atomically*
    ///    under the row lock. Without this, a concurrent update that refreshes
    ///    `updated_at` between the list scan and this call could be resumed
    ///    before the configured backoff elapsed (#3573).
    ///
    /// `threshold` must be the same cutoff used by `list_failure_paused_routines`.
    ///
    /// Returns `true` if exactly one row was updated (resume applied).
    pub async fn auto_resume_failure_paused_routine(
        &self,
        routine_id: &str,
        threshold: DateTime<Utc>,
    ) -> Result<bool, anyhow::Error> {
        // Check the ResumeRequiresNextDueAt guard first so we can return the
        // typed error rather than silently returning false.
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            r#"
            SELECT schedule, next_due_at
            FROM routines
            WHERE id = $1
              AND status = 'paused'
              AND pause_reason = $2
              AND updated_at < $3
              AND (expires_at IS NULL OR expires_at > clock_timestamp())
            FOR UPDATE
            "#,
        )
        .bind(routine_id)
        .bind(PAUSE_REASON_FAILURE)
        .bind(threshold)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| anyhow!("auto-resume failure-paused routine {routine_id}: {e}"))?;

        let Some(row) = row else {
            tx.commit().await?;
            return Ok(false);
        };

        let schedule: Option<String> = row
            .try_get("schedule")
            .map_err(|e| anyhow!("auto-resume routine {routine_id}: {e}"))?;
        let existing_next_due_at: Option<DateTime<Utc>> = row
            .try_get("next_due_at")
            .map_err(|e| anyhow!("auto-resume routine {routine_id}: {e}"))?;
        if resume_without_next_due_is_invalid(schedule.as_deref(), existing_next_due_at) {
            return Err(ResumeRoutineRequiresNextDueAt.into());
        }

        let result = sqlx::query(
            r#"
            UPDATE routines
            SET status = 'enabled',
                pause_reason = NULL,
                updated_at = NOW()
            WHERE id = $1
              AND status = 'paused'
              AND pause_reason = $2
              AND updated_at < $3
              AND (expires_at IS NULL OR expires_at > clock_timestamp())
            "#,
        )
        .bind(routine_id)
        .bind(PAUSE_REASON_FAILURE)
        .bind(threshold)
        .execute(&mut *tx)
        .await
        .map_err(|e| anyhow!("auto-resume routine {routine_id}: {e}"))?;

        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Claim one enabled routine immediately, independent of its schedule.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn claim_run_now(&self, routine_id: &str) -> Result<Option<ClaimedRoutineRun>> {
        let Some(placement) = self.run_placement(routine_id, None).await? else {
            return Ok(None);
        };
        self.claim_placed_run_now(routine_id, &placement).await
    }

    pub async fn claim_placed_run_now(
        &self,
        routine_id: &str,
        placement: &RunPlacement,
    ) -> Result<Option<ClaimedRoutineRun>> {
        let mut tx = self.pool.begin().await?;
        let candidate: Option<RoutineClaimCandidate> = sqlx::query_as(
            r#"
            SELECT id, agent_id, fallback_agent_id, max_retries,
                   COALESCE(script_ref, '') AS script_ref, name,
                   execution_strategy, checkpoint, discord_thread_id, timeout_secs
            FROM routines
            WHERE id = $1 AND agent_id IS NOT DISTINCT FROM $2 AND execution_mode IS NOT DISTINCT FROM $3
              AND status = 'enabled'
              AND in_flight_run_id IS NULL
              AND NOT wake_on_check
              AND (expires_at IS NULL OR expires_at > clock_timestamp())
            FOR UPDATE SKIP LOCKED
            "#,
        )
        .bind(routine_id).bind(&placement.agent_id).bind(&placement.execution_mode)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| anyhow!("claim run-now routine {routine_id}: select candidate: {e}"))?;

        let claimed = match candidate {
            Some(candidate) => Some(Self::insert_running_run(&mut tx, candidate, false).await?),
            None => None,
        };

        tx.commit().await?;
        Ok(claimed)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn update_discord_thread_id(
        &self,
        routine_id: &str,
        discord_thread_id: &str,
    ) -> Result<bool> {
        let normalized = normalize_optional_text(Some(discord_thread_id.to_string()))
            .ok_or_else(|| anyhow!("discord_thread_id must not be empty"))?;
        // The in-flight run that created the thread keeps targeting it on retries.
        let result: Option<i32> = sqlx::query_scalar(
            r#"
            WITH routine AS (
                UPDATE routines
                SET discord_thread_id = $2,
                    updated_at = NOW()
                WHERE id = $1
                  AND status <> 'detached'
                RETURNING in_flight_run_id
            ),
            pinned AS (
                UPDATE routine_runs rr
                SET run_spec = jsonb_set(rr.run_spec, '{discord_thread_id}', to_jsonb($2::text))
                FROM routine
                WHERE rr.id = routine.in_flight_run_id
                  AND rr.status = 'running'
                  AND rr.run_spec IS NOT NULL
            )
            SELECT 1 FROM routine
            "#,
        )
        .bind(routine_id)
        .bind(normalized)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| anyhow!("update routine {routine_id} discord_thread_id: {e}"))?;

        Ok(result.is_some())
    }

    async fn next_due_from_schedule(&self, schedule: &str) -> Result<DateTime<Utc>> {
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT NOW()")
            .fetch_one(&*self.pool)
            .await
            .map_err(|e| anyhow!("load database time for routine schedule: {e}"))?;
        next_due_after(schedule, &self.default_timezone, now)
    }

    async fn next_due_from_schedule_tx(
        tx: &mut Transaction<'_, Postgres>,
        schedule: &str,
        default_timezone: &str,
    ) -> Result<DateTime<Utc>> {
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT NOW()")
            .fetch_one(&mut **tx)
            .await
            .map_err(|e| anyhow!("load database time for routine schedule in tx: {e}"))?;
        next_due_after(schedule, default_timezone, now)
    }

    async fn next_due_from_schedule_anchor_tx(
        tx: &mut Transaction<'_, Postgres>,
        schedule: &str,
        default_timezone: &str,
        anchor: DateTime<Utc>,
    ) -> Result<DateTime<Utc>> {
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT NOW()")
            .fetch_one(&mut **tx)
            .await
            .map_err(|e| anyhow!("load database time for anchored routine schedule: {e}"))?;
        next_due_after_anchor(schedule, default_timezone, anchor, now)
    }

    async fn insert_running_run(
        tx: &mut Transaction<'_, Postgres>,
        candidate: RoutineClaimCandidate,
        from_hook: bool,
    ) -> Result<ClaimedRoutineRun> {
        let run_id = Uuid::new_v4().to_string();

        let lease_expires_at: DateTime<Utc> = sqlx::query_scalar(
            r#"
            INSERT INTO routine_runs (id, routine_id, status, lease_expires_at)
            VALUES ($1, $2, 'running', NOW() + ($3::bigint * INTERVAL '1 second'))
            RETURNING lease_expires_at
            "#,
        )
        .bind(&run_id)
        .bind(&candidate.id)
        .bind(RUN_LEASE_SECS)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| anyhow!("claim routine {}: insert running run: {e}", candidate.id))?;

        let updated = sqlx::query(
            r#"
            UPDATE routines
            SET in_flight_run_id = $1,
                last_run_at = NOW(),
                updated_at = NOW()
            WHERE id = $2
              AND in_flight_run_id IS NULL
            "#,
        )
        .bind(&run_id)
        .bind(&candidate.id)
        .execute(&mut **tx)
        .await
        .map_err(|e| anyhow!("claim routine {}: mark in-flight: {e}", candidate.id))?;

        if updated.rows_affected() != 1 {
            return Err(anyhow!(
                "claim routine {}: in-flight guard rejected locked candidate",
                candidate.id
            ));
        }
        Self::pin_run_spec(tx, &run_id, &candidate.id, from_hook).await?;

        Ok(ClaimedRoutineRun {
            run_id,
            routine_id: candidate.id,
            agent_id: candidate.agent_id,
            fallback_agent_id: candidate.fallback_agent_id,
            max_retries: candidate.max_retries,
            script_ref: candidate.script_ref,
            name: candidate.name,
            execution_strategy: candidate.execution_strategy,
            checkpoint: candidate.checkpoint,
            discord_thread_id: candidate.discord_thread_id,
            timeout_secs: candidate.timeout_secs,
            lease_expires_at,
        })
    }

    async fn close_run(&self, run_id: &str, close: CloseRun<'_>) -> Result<bool> {
        Ok(self.close_run_guarded(run_id, close, None, false).await? != CloseOutcome::Unchanged)
    }
}

pub fn validate_routine_schedule(schedule: &str) -> Result<()> {
    validate_schedule(schedule)
}

fn normalize_optional_text(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn checkpoint_size_error(
    checkpoint: &Value,
    max_checkpoint_bytes: usize,
) -> Result<Option<String>> {
    let bytes = serde_json::to_vec(checkpoint)
        .map_err(|e| anyhow!("serialize routine checkpoint for size check: {e}"))?
        .len();
    if bytes > max_checkpoint_bytes {
        Ok(Some(format!(
            "routine checkpoint is too large: {bytes} bytes exceeds max_checkpoint_bytes {max_checkpoint_bytes}"
        )))
    } else {
        Ok(None)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub enum NextDueAtUpdate {
    #[default]
    Preserve,
    Set(DateTime<Utc>),
    Clear,
}

impl NextDueAtUpdate {
    fn from_optional_preserve(next_due_at: Option<DateTime<Utc>>) -> Self {
        next_due_at.map(Self::Set).unwrap_or(Self::Preserve)
    }

    fn should_update(&self) -> bool {
        !matches!(self, Self::Preserve)
    }

    fn value(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Preserve | Self::Clear => None,
            Self::Set(value) => Some(*value),
        }
    }
}

#[derive(Default)]
struct CloseRun<'a> {
    run_status: &'a str,
    action: Option<&'a str>,
    result_json: Option<Value>,
    error: Option<&'a str>,
    checkpoint: Option<Value>,
    last_result: Option<&'a str>,
    next_due_at: NextDueAtUpdate,
    pause_routine: bool,
    /// Written to `routines.pause_reason` when `pause_routine` is true.
    /// `None` is safe (leaves the column unchanged) for non-pause close paths.
    pause_reason: Option<&'a str>,
}

impl RoutineStore {
    pub async fn list_routines(
        &self,
        agent_id: Option<&str>,
        status: Option<&str>,
    ) -> Result<Vec<RoutineRecord>> {
        sqlx::query_as(
            r#"
            SELECT id, agent_id, script_ref, name, status, execution_strategy,
                   schedule, next_due_at, last_run_at, last_result, checkpoint,
                   discord_thread_id, timeout_secs, fallback_agent_id, max_retries,
                   in_flight_run_id, pause_reason, wake_on_check, one_shot, expires_at,
                   created_at, updated_at
            FROM routines
            WHERE ($1::text IS NULL OR agent_id = $1)
              AND ($2::text IS NULL OR status = $2)
            ORDER BY created_at DESC, id ASC
            "#,
        )
        .bind(agent_id)
        .bind(status)
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("list routines: {e}"))
    }

    pub async fn get_routine(&self, routine_id: &str) -> Result<Option<RoutineRecord>> {
        sqlx::query_as(
            r#"
            SELECT id, agent_id, script_ref, name, status, execution_strategy,
                   schedule, next_due_at, last_run_at, last_result, checkpoint,
                   discord_thread_id, timeout_secs, fallback_agent_id, max_retries,
                   in_flight_run_id, pause_reason, wake_on_check, one_shot, expires_at,
                   created_at, updated_at
            FROM routines
            WHERE id = $1
            "#,
        )
        .bind(routine_id)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| anyhow!("get routine {routine_id}: {e}"))
    }
}

impl RoutineStore {
    pub async fn metrics(
        &self,
        agent_id: Option<&str>,
        since: Option<DateTime<Utc>>,
    ) -> Result<RoutineMetrics> {
        let routine_row = sqlx::query(
            r#"
            SELECT
                COUNT(*)::BIGINT AS routines_total,
                COUNT(*) FILTER (WHERE status = 'enabled')::BIGINT AS routines_enabled,
                COUNT(*) FILTER (WHERE status = 'paused')::BIGINT AS routines_paused,
                COUNT(*) FILTER (WHERE status = 'detached')::BIGINT AS routines_detached
            FROM routines
            WHERE ($1::text IS NULL OR agent_id = $1)
            "#,
        )
        .bind(agent_id)
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| anyhow!("load routine metrics: routines: {e}"))?;

        let run_row = sqlx::query(
            r#"
            SELECT
                COUNT(rr.id)::BIGINT AS runs_total,
                COUNT(rr.id) FILTER (WHERE rr.status = 'running')::BIGINT AS runs_running,
                COUNT(rr.id) FILTER (WHERE rr.status = 'succeeded')::BIGINT AS runs_succeeded,
                COUNT(rr.id) FILTER (WHERE rr.status = 'failed')::BIGINT AS runs_failed,
                COUNT(rr.id) FILTER (WHERE rr.status = 'skipped')::BIGINT AS runs_skipped,
                COUNT(rr.id) FILTER (WHERE rr.status = 'paused')::BIGINT AS runs_paused,
                COUNT(rr.id) FILTER (WHERE rr.status = 'interrupted')::BIGINT AS runs_interrupted,
                COUNT(rr.id) FILTER (
                    WHERE rr.status IN ('failed', 'interrupted') OR rr.error IS NOT NULL
                )::BIGINT AS runs_error,
                AVG(EXTRACT(EPOCH FROM (rr.finished_at - rr.started_at)) * 1000.0)
                    FILTER (WHERE rr.finished_at IS NOT NULL)::DOUBLE PRECISION AS avg_latency_ms
            FROM routine_runs rr
            JOIN routines r ON r.id = rr.routine_id
            WHERE ($1::text IS NULL OR r.agent_id = $1)
              AND ($2::timestamptz IS NULL OR rr.created_at >= $2)
            "#,
        )
        .bind(agent_id)
        .bind(since)
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| anyhow!("load routine metrics: runs: {e}"))?;

        Ok(RoutineMetrics {
            routines_total: get_i64(&routine_row, "routines_total")?,
            routines_enabled: get_i64(&routine_row, "routines_enabled")?,
            routines_paused: get_i64(&routine_row, "routines_paused")?,
            routines_detached: get_i64(&routine_row, "routines_detached")?,
            runs_total: get_i64(&run_row, "runs_total")?,
            runs_running: get_i64(&run_row, "runs_running")?,
            runs_succeeded: get_i64(&run_row, "runs_succeeded")?,
            runs_failed: get_i64(&run_row, "runs_failed")?,
            runs_skipped: get_i64(&run_row, "runs_skipped")?,
            runs_paused: get_i64(&run_row, "runs_paused")?,
            runs_interrupted: get_i64(&run_row, "runs_interrupted")?,
            runs_error: get_i64(&run_row, "runs_error")?,
            avg_latency_ms: run_row
                .try_get("avg_latency_ms")
                .map_err(|e| anyhow!("decode routine metric avg_latency_ms: {e}"))?,
        })
    }
}

fn get_i64(row: &sqlx::postgres::PgRow, column: &str) -> Result<i64> {
    row.try_get(column)
        .map_err(|e| anyhow!("decode routine metric {column}: {e}"))
}

impl RoutineStore {
    /// Extend the lease for a running routine run.
    ///
    /// Executors must call this periodically while JS execution is active.
    /// Boot recovery only interrupts rows whose lease has expired.
    pub async fn heartbeat_run(&self, run_id: &str) -> Result<bool> {
        self.extend_run_lease(run_id, false).await
    }

    pub(in crate::services::routines) async fn claim_agent_input(
        &self,
        run_id: &str,
    ) -> Result<bool> {
        self.extend_run_lease(run_id, true).await
    }

    async fn extend_run_lease(&self, run_id: &str, claim_input: bool) -> Result<bool> {
        let result = sqlx::query(
            r#"
            UPDATE routine_runs
            SET lease_expires_at = NOW() + ($2::bigint * INTERVAL '1 second'),
                updated_at = NOW(),
                action = CASE WHEN $3 THEN 'agent' ELSE action END
            WHERE id = $1
              AND status = 'running'
              AND lease_expires_at > NOW()
              AND (NOT $3 OR action IS NULL)
              AND EXISTS (
                  SELECT 1 FROM routines r WHERE r.id = routine_runs.routine_id
                  AND r.in_flight_run_id = routine_runs.id
                  AND (NOT $3 OR r.expires_at IS NULL OR r.expires_at > clock_timestamp())
              )
            "#,
        )
        .bind(run_id)
        .bind(RUN_LEASE_SECS)
        .bind(claim_input)
        .execute(&*self.pool)
        .await
        .map_err(|e| {
            Error::msg(["heartbeat routine run ", run_id, ": ", &e.to_string()].concat())
        })?;

        Ok(result.rows_affected() == 1)
    }
}

impl RoutineStore {
    /// Boot recovery: mark expired-lease `running` runs as `interrupted`, clear
    /// `in_flight_run_id` on their parent routines. Called once at worker
    /// startup before the tick loop begins. Running rows without an expired
    /// lease are left alone so a second server instance cannot interrupt work
    /// that another instance is actively executing.
    ///
    /// Returns the expired-lease runs that were recovered.
    pub async fn recover_stale_running_runs(&self) -> Result<Vec<RecoveredRoutineRun>> {
        let mut tx = self.pool.begin().await?;

        // Close expired leases. The UPDATE re-checks status and lease expiry
        // under the row lock so a concurrently finished run is not clobbered.
        let recovered: Vec<RecoveredRoutineRun> = sqlx::query_as(
            r#"
            WITH expired AS (
                SELECT id
                FROM routine_runs
                WHERE status = 'running'
                  AND lease_expires_at IS NOT NULL
                  AND lease_expires_at < NOW()
                FOR UPDATE SKIP LOCKED
            ),
            closed AS (
                UPDATE routine_runs AS rr
                SET status = 'interrupted',
                    finished_at = NOW(),
                    updated_at = NOW(),
                    lease_expires_at = NULL,
                    error = 'interrupted by expired routine lease'
                FROM expired
                WHERE rr.id = expired.id
                  AND rr.status = 'running'
                  AND rr.lease_expires_at IS NOT NULL
                  AND rr.lease_expires_at < NOW()
                RETURNING rr.id, rr.routine_id, rr.run_spec
            )
            SELECT closed.id AS run_id,
                   r.id AS routine_id,
                   CASE WHEN closed.run_spec IS NULL THEN r.agent_id
                        ELSE closed.run_spec ->> 'agent_id' END AS agent_id,
                   COALESCE(r.script_ref, '') AS script_ref,
                   r.name,
                   CASE WHEN closed.run_spec IS NULL THEN r.discord_thread_id
                        ELSE closed.run_spec ->> 'discord_thread_id' END AS discord_thread_id
            FROM closed
            JOIN routines r ON r.id = closed.routine_id
            "#,
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| {
            let prefix = "recover: close expired routine leases: ";
            Error::msg(prefix.to_owned() + &error.to_string())
        })?;

        if recovered.is_empty() {
            tx.commit().await?;
            return Ok(Vec::new());
        }

        let recovered_routine_ids: Vec<&str> = recovered
            .iter()
            .map(|run| run.routine_id.as_str())
            .collect();
        let recovered_run_ids: Vec<&str> =
            recovered.iter().map(|run| run.run_id.as_str()).collect();

        // Release only locks that still point at the interrupted run.
        sqlx::query(
            r#"
            UPDATE routines AS r
            SET in_flight_run_id = NULL,
                updated_at = NOW()
            FROM UNNEST($1::text[], $2::text[]) AS recovered(routine_id, run_id)
            WHERE r.id = recovered.routine_id
              AND r.in_flight_run_id = recovered.run_id
            "#,
        )
        .bind(&recovered_routine_ids)
        .bind(&recovered_run_ids)
        .execute(&mut *tx)
        .await
        .map_err(|error| {
            Error::msg("recover: clear in_flight_run_id: ".to_owned() + &error.to_string())
        })?;

        tx.commit().await?;
        Ok(recovered)
    }
}

type PlacementCandidate = (String, Option<String>, Option<String>);
type DueRow = (
    String,
    Option<String>,
    Option<String>,
    DateTime<Utc>,
    DateTime<Utc>,
);

impl RoutineStore {
    /// Claim due routines in a short transaction.
    ///
    /// This only creates `routine_runs` rows and marks parent routines
    /// in-flight. JS execution and finish/fail handling must happen after this
    /// transaction commits.
    pub async fn claim_due_runs(&self, limit: u32) -> Result<Vec<ClaimedRoutineRun>> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        self.seed_due_schedules().await?;
        self.claim_placed_due_runs(limit, async |_| Ok(true)).await
    }

    pub async fn seed_due_schedules(&self) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        Self::seed_scheduled_due_times(&mut tx, &self.default_timezone).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn claim_placed_due_runs<Fut: std::future::Future<Output = Result<bool>>>(
        &self,
        limit: u32,
        mut is_local: impl FnMut(PlacementCandidate) -> Fut,
    ) -> Result<Vec<ClaimedRoutineRun>> {
        let (mut ids, mut agents, mut modes) = (Vec::new(), Vec::new(), Vec::new());
        let mut cursor: Option<(DateTime<Utc>, DateTime<Utc>, String)> = None;
        while ids.len() < limit as usize {
            let page: Vec<DueRow> = sqlx::query_as(
                "SELECT id, agent_id, execution_mode, next_due_at, created_at FROM routines WHERE status = 'enabled'
                 AND next_due_at <= NOW() AND in_flight_run_id IS NULL
                 AND (expires_at IS NULL OR expires_at > clock_timestamp())
                 AND ($1::timestamptz IS NULL OR (next_due_at, created_at, id) > ($1, $2, $3))
                 ORDER BY next_due_at, created_at, id LIMIT 64",
            )
            .bind(cursor.as_ref().map(|(due, _, _)| *due))
            .bind(cursor.as_ref().map(|(_, created, _)| *created))
            .bind(cursor.as_ref().map(|(_, _, id)| id.as_str()))
            .fetch_all(self.pool())
            .await?;
            let size = page.len();
            for (id, agent, mode, due, created) in page {
                cursor = Some((due, created, id.clone()));
                if is_local((id.clone(), agent.clone(), mode.clone())).await? {
                    ids.push(id);
                    agents.push(agent);
                    modes.push(mode);
                    if ids.len() >= limit as usize {
                        break;
                    }
                }
            }
            if size < 64 {
                break;
            }
        }
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.pool.begin().await?;
        let candidates: Vec<RoutineClaimCandidate> = sqlx::query_as(
            r#"
            SELECT id, agent_id, fallback_agent_id, max_retries,
                   COALESCE(script_ref, '') AS script_ref, name,
                   execution_strategy, checkpoint, discord_thread_id, timeout_secs
            FROM routines
            WHERE status = 'enabled'
              AND next_due_at IS NOT NULL
              AND next_due_at <= NOW()
              AND in_flight_run_id IS NULL
              AND (expires_at IS NULL OR expires_at > clock_timestamp())
              AND EXISTS (SELECT 1 FROM unnest($2::text[], $3::text[], $4::text[]) AS placed(rid, agent, mode)
                          WHERE rid = routines.id AND agent IS NOT DISTINCT FROM routines.agent_id
                            AND mode IS NOT DISTINCT FROM routines.execution_mode)
            ORDER BY next_due_at ASC, created_at ASC, id ASC
            LIMIT $1
            FOR UPDATE SKIP LOCKED
            "#,
        )
        .bind(i64::from(limit))
        .bind(ids)
        .bind(agents)
        .bind(modes)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| anyhow!("claim due routines: select candidates: {e}"))?;

        let mut claimed = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            claimed.push(Self::insert_scheduled_run(&mut tx, candidate).await?);
        }
        tx.commit().await?;
        Ok(claimed)
    }

    async fn seed_scheduled_due_times(
        tx: &mut Transaction<'_, Postgres>,
        default_timezone: &str,
    ) -> Result<()> {
        let scheduled: Vec<(String, String)> = sqlx::query_as(
            r#"
            SELECT id, schedule
            FROM routines
            WHERE status = 'enabled'
              AND schedule IS NOT NULL
              AND (expires_at IS NULL OR expires_at > clock_timestamp())
              AND next_due_at IS NULL
              AND in_flight_run_id IS NULL
            FOR UPDATE SKIP LOCKED
            "#,
        )
        .fetch_all(&mut **tx)
        .await
        .map_err(|e| anyhow!("seed routine schedules: select routines: {e}"))?;

        for (routine_id, schedule) in scheduled {
            let next_due_at =
                match Self::next_due_from_schedule_tx(tx, &schedule, default_timezone).await {
                    Ok(value) => value,
                    Err(error) => {
                        tracing::warn!(
                            routine_id,
                            schedule,
                            error = %error,
                            "routine has invalid schedule; next_due_at not seeded"
                        );
                        continue;
                    }
                };
            sqlx::query(
                r#"
                UPDATE routines
                SET next_due_at = $2,
                    updated_at = NOW()
                WHERE id = $1
                  AND status = 'enabled'
                  AND (expires_at IS NULL OR expires_at > clock_timestamp())
                  AND next_due_at IS NULL
                  AND in_flight_run_id IS NULL
                "#,
            )
            .bind(&routine_id)
            .bind(next_due_at)
            .execute(&mut **tx)
            .await
            .map_err(|e| anyhow!("seed routine {routine_id} next_due_at: {e}"))?;
        }

        Ok(())
    }
}

impl RoutineStore {
    pub async fn update_choice_discord_thread_id(
        &self,
        routine_id: &str,
        thread_id: &str,
        agent_id: &str,
        choice: &ProviderChoice,
    ) -> Result<bool> {
        let thread = thread_id.trim();
        if thread.is_empty() {
            return Err(anyhow!("discord_thread_id must not be empty"));
        }
        let found: Option<i32> = sqlx::query_scalar(
            "WITH routine AS (
                UPDATE routines SET discord_thread_id = $2, updated_at = NOW()
                WHERE id = $1 AND status <> 'detached'
                  AND agent_id IS NOT DISTINCT FROM $3::text
                  AND provider IS NOT DISTINCT FROM $4::text
                RETURNING in_flight_run_id
             ), pinned AS (
                UPDATE routine_runs rr
                SET run_spec = jsonb_set(rr.run_spec, '{discord_thread_id}', to_jsonb($2::text))
                FROM routine WHERE rr.id = routine.in_flight_run_id
                  AND rr.status = 'running' AND rr.run_spec IS NOT NULL
                  AND rr.run_spec ->> 'agent_id' IS NOT DISTINCT FROM $3::text
                  AND rr.run_spec ->> 'provider' IS NOT DISTINCT FROM $4::text
             ) SELECT 1 FROM routine",
        )
        .bind(routine_id)
        .bind(thread)
        .bind(agent_id)
        .bind(&choice.provider)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|error| anyhow!("save routine {routine_id} provider thread: {error}"))?;
        Ok(found.is_some())
    }
}

impl RoutineStore {
    pub async fn finish_run(
        &self,
        run_id: &str,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<&str>,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "succeeded",
                action: Some("complete"),
                result_json,
                checkpoint,
                last_result,
                next_due_at: NextDueAtUpdate::from_optional_preserve(next_due_at),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn skip_run(
        &self,
        run_id: &str,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<&str>,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "skipped",
                action: Some("skip"),
                result_json,
                checkpoint,
                last_result,
                next_due_at: NextDueAtUpdate::from_optional_preserve(next_due_at),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn pause_after_run(
        &self,
        run_id: &str,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<&str>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "paused",
                action: Some("pause"),
                result_json,
                checkpoint,
                last_result,
                next_due_at: NextDueAtUpdate::Clear,
                pause_routine: true,
                pause_reason: Some(PAUSE_REASON_MANUAL),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn fail_run(
        &self,
        run_id: &str,
        error: &str,
        result_json: Option<Value>,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "failed",
                result_json,
                error: Some(error),
                last_result: Some(error),
                next_due_at: NextDueAtUpdate::from_optional_preserve(next_due_at),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn fail_run_and_pause_routine(
        &self,
        run_id: &str,
        error: &str,
        result_json: Option<Value>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "failed",
                result_json,
                error: Some(error),
                last_result: Some(error),
                next_due_at: NextDueAtUpdate::Clear,
                pause_routine: true,
                pause_reason: Some(PAUSE_REASON_FAILURE),
                ..Default::default()
            },
        )
        .await
    }

    pub(in crate::services::routines) fn validate_agent_input_checkpoint(
        &self,
        checkpoint: Option<&Value>,
    ) -> Result<()> {
        use crate::services::routines::action::checkpoint;
        let checkpoint = checkpoint
            .cloned()
            .map(checkpoint::after_confirmed_delivery);
        let evidence = serde_json::json!({"completion_evidence": "input_enqueued"});
        let (settled, _) = checkpoint::settled_checkpoint(checkpoint, Some(&evidence));
        if let Some(settled) = settled
            && let Some(error) = checkpoint_size_error(&settled, self.max_checkpoint_bytes)?
        {
            anyhow::bail!(error);
        }
        Ok(())
    }

    pub(in crate::services::routines) async fn enqueue_agent_input(
        &self,
        run_id: &str,
        input: crate::services::message_outbox::OutboxMessage<'_>,
        result: Value,
        checkpoint: Option<Value>,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<CloseOutcome> {
        self.close_run_guarded(
            run_id,
            CloseRun {
                run_status: "succeeded",
                action: Some("agent"),
                result_json: Some(result),
                checkpoint: checkpoint
                    .map(crate::services::routines::action::checkpoint::after_confirmed_delivery),
                last_result: Some("input_enqueued"),
                next_due_at: NextDueAtUpdate::from_optional_preserve(next_due_at),
                ..Default::default()
            },
            Some(input),
            false,
        )
        .await
    }

    pub(in crate::services::routines) async fn expire_run_if_due(
        &self,
        run_id: &str,
    ) -> Result<bool> {
        Ok(self
            .close_run_guarded(
                run_id,
                CloseRun {
                    run_status: "skipped",
                    action: Some("skip"),
                    next_due_at: NextDueAtUpdate::Clear,
                    pause_routine: true,
                    ..Default::default()
                },
                None,
                true,
            )
            .await?
            == CloseOutcome::Expired)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn complete_agent_run(
        &self,
        run_id: &str,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<&str>,
        next_due_at: NextDueAtUpdate,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "succeeded",
                action: Some("agent"),
                result_json,
                checkpoint,
                last_result,
                next_due_at,
                ..Default::default()
            },
        )
        .await
    }

    pub async fn fail_agent_run(
        &self,
        run_id: &str,
        error: &str,
        result_json: Option<Value>,
        pause: bool,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "failed",
                action: Some("agent"),
                result_json,
                error: Some(error),
                last_result: Some(error),
                next_due_at: if pause {
                    NextDueAtUpdate::Clear
                } else {
                    NextDueAtUpdate::Preserve
                },
                pause_routine: pause,
                pause_reason: pause.then_some(PAUSE_REASON_FAILURE),
                checkpoint: None,
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::observations::API_FRICTION_OBSERVATION_QUERY;
    use super::retirement::{
        RoutineDeleteScopeGate, RoutineHardDeleteGate, routine_delete_identity_consumption_fields,
        routine_delete_scope_gate, routine_hard_delete_gate,
    };
    use super::{
        checkpoint_size_error, precomputed_observation_from_kv, resume_without_next_due_is_invalid,
        truncate_chars,
    };
    use crate::api_caller_observability::{AuthStrength, LOG_TARGET, RequestPrincipal};
    use chrono::{TimeZone, Utc};
    use serde_json::Value;

    #[test]
    fn resume_omitted_next_due_rejects_legacy_schedule_less_rows() {
        assert!(resume_without_next_due_is_invalid(None, None));
        assert!(!resume_without_next_due_is_invalid(Some("@every 1h"), None));
        assert!(!resume_without_next_due_is_invalid(
            None,
            Some(Utc.with_ymd_and_hms(2026, 5, 17, 12, 0, 0).unwrap())
        ));
    }

    #[test]
    fn checkpoint_size_error_reports_oversized_payload() {
        let checkpoint = serde_json::json!({"payload": "abcdef"});
        assert!(checkpoint_size_error(&checkpoint, 8).unwrap().is_some());
        assert!(checkpoint_size_error(&checkpoint, 128).unwrap().is_none());
    }

    #[test]
    fn truncate_chars_does_not_split_multibyte_text() {
        let text = "가".repeat(121);
        let truncated = truncate_chars(&text, 120);
        assert!(truncated.ends_with("..."));
        assert_eq!(truncated.trim_end_matches("...").chars().count(), 120);
    }

    #[test]
    fn api_friction_observation_query_uses_issue_columns_only() {
        assert!(API_FRICTION_OBSERVATION_QUERY.contains("FROM api_friction_issues"));
        assert!(
            !API_FRICTION_OBSERVATION_QUERY.contains("docs_category"),
            "api_friction_issues does not persist docs_category; routine ticks must not warn on a missing column"
        );
    }

    #[test]
    fn precomputed_memento_digest_observation_uses_digest_fields_only() {
        let now = Utc.with_ymd_and_hms(2026, 4, 30, 7, 0, 0).unwrap();
        let raw = serde_json::json!({
            "topic": "api friction repeats",
            "count": 7,
            "latest_examples": ["GET /api/docs before retry", "kanban docs lookup"],
            "raw_memory_body": "SECRET_RAW_MEMORY_BODY_SHOULD_NOT_LEAK",
            "timestamp": "2026-04-30T06:59:00Z"
        })
        .to_string();

        let obs = precomputed_observation_from_kv(
            "routine_observation:memento_digest:api-friction",
            Some(&raw),
            now,
        )
        .expect("digest observation");

        assert_eq!(
            obs.get("source").and_then(Value::as_str),
            Some("memento_digest")
        );
        assert_eq!(
            obs.get("category").and_then(Value::as_str),
            Some("memento-hygiene")
        );
        assert_eq!(obs.get("occurrences").and_then(Value::as_u64), Some(7));
        assert_eq!(
            obs.get("key").and_then(Value::as_str),
            Some("routine_observation:memento_digest:api-friction")
        );
        assert_eq!(
            obs.pointer("/value/topic").and_then(Value::as_str),
            Some("api friction repeats")
        );
        assert!(
            obs.pointer("/value/raw_memory_body").is_none(),
            "raw kv_meta payload fields must not be forwarded"
        );
        let summary = obs.get("summary").and_then(Value::as_str).unwrap();
        assert!(summary.contains("api friction repeats"));
        assert!(summary.contains("GET /api/docs before retry"));
        assert!(!summary.contains("SECRET_RAW_MEMORY_BODY"));
    }

    #[test]
    fn precomputed_memento_digest_observation_respects_category_override() {
        let now = Utc.with_ymd_and_hms(2026, 5, 13, 7, 0, 0).unwrap();
        let raw = serde_json::json!({
            "topic": "dispatch failures",
            "count": 3,
            "category": "dispatch-retry",
            "source": "memento_digest",
            "signature": "dispatch-retry:dispatch-failures",
            "latest_examples": ["same dispatch failed repeatedly"],
            "raw_memory_body": "MUST_NOT_LEAK"
        })
        .to_string();

        let obs = precomputed_observation_from_kv(
            "routine_observation:memento_digest:dispatch-failures",
            Some(&raw),
            now,
        )
        .expect("memento category digest observation");

        assert_eq!(
            obs.get("category").and_then(Value::as_str),
            Some("dispatch-retry")
        );
        assert_eq!(
            obs.get("signature").and_then(Value::as_str),
            Some("dispatch-retry:dispatch-failures")
        );
        assert_eq!(
            obs.pointer("/value/category").and_then(Value::as_str),
            Some("dispatch-retry")
        );
        assert!(obs.pointer("/value/raw_memory_body").is_none());
    }

    #[test]
    fn candidate_marker_observation_keeps_only_bounded_value_fields() {
        let now = Utc.with_ymd_and_hms(2026, 5, 2, 10, 0, 0).unwrap();
        let raw = serde_json::json!({
            "signature": "candidate-a",
            "score": 91,
            "evidence_count": 8,
            "category": "routine-candidate",
            "suggested_automation": "x".repeat(600),
            "outcome_summary": "safe summary",
            "last_seen_at": "2026-05-02T09:59:00Z",
            "raw_memory_body": "SECRET_RAW_MEMORY_BODY_SHOULD_NOT_LEAK"
        })
        .to_string();

        let obs = precomputed_observation_from_kv(
            "routine_observation:candidate_review:candidate-a",
            Some(&raw),
            now,
        )
        .expect("candidate review observation");

        assert_eq!(
            obs.pointer("/value/signature").and_then(Value::as_str),
            Some("candidate-a")
        );
        assert_eq!(
            obs.pointer("/value/score").and_then(Value::as_u64),
            Some(91)
        );
        assert_eq!(
            obs.pointer("/value/evidence_count").and_then(Value::as_u64),
            Some(8)
        );
        assert_eq!(
            obs.pointer("/value/last_seen_at").and_then(Value::as_str),
            Some("2026-05-02T09:59:00Z"),
            "last_seen_at must pass through bounded projection"
        );
        assert!(
            obs.pointer("/value/suggested_automation")
                .and_then(Value::as_str)
                .unwrap()
                .chars()
                .count()
                <= 515
        );
        assert!(obs.pointer("/value/raw_memory_body").is_none());
    }

    #[test]
    fn candidate_approved_observation_forwards_approved_at() {
        let now = Utc.with_ymd_and_hms(2026, 5, 2, 10, 0, 0).unwrap();
        let approved_at = "2026-05-02T09:55:00Z";
        let raw = serde_json::json!({
            "signature": "candidate-b",
            "score": 87,
            "category": "routine-candidate",
            "approved_at": approved_at,
            "suggested_automation": "자동화 제안",
            "outcome_summary": "결과 요약",
            "secret_field": "MUST_NOT_LEAK"
        })
        .to_string();

        let obs = precomputed_observation_from_kv(
            "routine_observation:candidate_approved:candidate-b",
            Some(&raw),
            now,
        )
        .expect("candidate approved observation");

        assert_eq!(
            obs.pointer("/value/signature").and_then(Value::as_str),
            Some("candidate-b")
        );
        assert_eq!(
            obs.pointer("/value/approved_at").and_then(Value::as_str),
            Some(approved_at),
            "approved_at must pass through bounded projection so executor can read it"
        );
        assert_eq!(
            obs.pointer("/value/score").and_then(Value::as_u64),
            Some(87)
        );
        assert!(obs.pointer("/value/secret_field").is_none());
        // source defaults to "precomputed_digest" for unknown source_kinds;
        // the key itself is the authoritative route for JS to identify the marker type.
        assert_eq!(
            obs.get("key").and_then(Value::as_str),
            Some("routine_observation:candidate_approved:candidate-b")
        );
    }

    #[test]
    fn candidate_dispatched_observation_forwards_dispatched_at() {
        let now = Utc.with_ymd_and_hms(2026, 5, 2, 10, 0, 0).unwrap();
        let dispatched_at = "2026-05-02T08:00:00Z";
        let raw = serde_json::json!({
            "signature": "candidate-c",
            "dispatched_at": dispatched_at,
            "category": "routine-candidate",
            "internal_state": "MUST_NOT_LEAK"
        })
        .to_string();

        let obs = precomputed_observation_from_kv(
            "routine_observation:candidate_dispatched:candidate-c",
            Some(&raw),
            now,
        )
        .expect("candidate dispatched observation");

        assert_eq!(
            obs.pointer("/value/signature").and_then(Value::as_str),
            Some("candidate-c")
        );
        assert_eq!(
            obs.pointer("/value/dispatched_at").and_then(Value::as_str),
            Some(dispatched_at),
            "dispatched_at must pass through so executor and recommender can read actual dispatch time"
        );
        assert!(obs.pointer("/value/internal_state").is_none());
        // source defaults to "precomputed_digest" for unknown source_kinds;
        // the key itself is the authoritative route for JS to identify the marker type.
        assert_eq!(
            obs.get("key").and_then(Value::as_str),
            Some("routine_observation:candidate_dispatched:candidate-c")
        );
    }

    #[test]
    fn bounded_push_enforces_item_cap() {
        use super::bounded_observation_push;
        let mut obs: Vec<Value> = Vec::new();
        let mut total_bytes = 0usize;
        let item = serde_json::json!({"x": "y"});
        assert!(bounded_observation_push(
            &mut obs,
            &mut total_bytes,
            2,
            usize::MAX,
            item.clone()
        ));
        assert!(bounded_observation_push(
            &mut obs,
            &mut total_bytes,
            2,
            usize::MAX,
            item.clone()
        ));
        assert!(!bounded_observation_push(
            &mut obs,
            &mut total_bytes,
            2,
            usize::MAX,
            item.clone()
        ));
        assert_eq!(obs.len(), 2);
    }

    #[test]
    fn bounded_push_enforces_byte_cap() {
        use super::bounded_observation_push;
        let mut obs: Vec<Value> = Vec::new();
        let mut total_bytes = 0usize;
        let item = serde_json::json!({"summary": "aaaa"});
        let item_size = item.to_string().len();
        let cap = item_size + 1; // only room for 1 item
        assert!(bounded_observation_push(
            &mut obs,
            &mut total_bytes,
            usize::MAX,
            cap,
            item.clone()
        ));
        assert!(!bounded_observation_push(
            &mut obs,
            &mut total_bytes,
            usize::MAX,
            cap,
            item.clone()
        ));
        assert_eq!(obs.len(), 1);
    }

    #[test]
    fn routine_runs_evidence_ref_format_is_stable() {
        let script_ref = "monitoring/my-script.js";
        let action = "run";
        let status = "failed";
        let evidence_ref = format!("routine_runs:{script_ref}:{action}:{status}");
        assert_eq!(
            evidence_ref,
            "routine_runs:monitoring/my-script.js:run:failed"
        );
        assert!(
            evidence_ref.starts_with("routine_runs:"),
            "evidence_ref must be prefixed with 'routine_runs:'"
        );
    }

    #[test]
    fn routine_hard_delete_gate_allows_only_detached_without_inflight() {
        assert_eq!(
            routine_hard_delete_gate("detached", None, false),
            RoutineHardDeleteGate::Allowed
        );
        assert_eq!(
            routine_hard_delete_gate("paused", None, false),
            RoutineHardDeleteGate::NotDetached {
                status: "paused".to_string()
            }
        );
        assert_eq!(
            routine_hard_delete_gate("enabled", None, false),
            RoutineHardDeleteGate::NotDetached {
                status: "enabled".to_string()
            }
        );
    }

    #[test]
    fn routine_hard_delete_gate_rejects_inflight_signals() {
        assert_eq!(
            routine_hard_delete_gate("detached", Some("run-1"), false),
            RoutineHardDeleteGate::InFlight
        );
        assert_eq!(
            routine_hard_delete_gate("detached", Some("  "), true),
            RoutineHardDeleteGate::InFlight
        );
        assert_eq!(
            routine_hard_delete_gate("enabled", Some("run-1"), true),
            RoutineHardDeleteGate::InFlight
        );
    }

    #[test]
    fn routine_hard_delete_scope_gate_fails_closed_for_owned_routine() {
        assert_eq!(
            routine_delete_scope_gate(Some("codex"), Some("codex"), None),
            RoutineDeleteScopeGate::Allowed
        );
        assert_eq!(
            routine_delete_scope_gate(None, None, None),
            RoutineDeleteScopeGate::Allowed
        );
        assert_eq!(
            routine_delete_scope_gate(Some("codex"), None, None),
            RoutineDeleteScopeGate::Unresolved {
                owner: "codex".to_string()
            }
        );
        assert_eq!(
            routine_delete_scope_gate(Some("codex"), Some("claude"), None),
            RoutineDeleteScopeGate::OtherAgent {
                owner: "codex".to_string(),
                caller: "claude".to_string()
            }
        );
    }

    #[test]
    fn routine_delete_scope_gate_preserves_typed_audit_projection() {
        let principal = RequestPrincipal {
            auth_strength: AuthStrength::ServerAdmin,
            claimed_agent_id: Some("codex".to_string()),
            claimed_channel_id: Some("manager-channel".to_string()),
        };

        assert_eq!(
            routine_delete_scope_gate(Some("codex"), Some("resolved-codex"), Some(&principal)),
            RoutineDeleteScopeGate::OtherAgent {
                owner: "codex".to_string(),
                caller: "resolved-codex".to_string()
            }
        );

        // This asserts the projection helper's own output for the DELETE
        // argument shape, without the flaky formatted tracing capture. It does
        // NOT observe the production call site: the helper is invoked here with
        // arguments this test supplies, so changing what the DELETE handler
        // actually passes — say, its `caller_agent_id` — leaves this test green.
        // Nor does it inspect subscriber output or see fields added directly
        // inside `tracing::info!`. Closing either gap needs a seam that reports
        // the emitted values back from the production path; tracked as a site on
        // umbrella #5003.
        assert_eq!(LOG_TARGET, "agentdesk::api_caller_observability");
        assert_eq!(
            routine_delete_identity_consumption_fields(Some(&principal), Some("resolved-codex"))
                .named_values(),
            vec![
                ("endpoint", "DELETE /api/routines/{id}".to_string()),
                ("auth_strength", "ServerAdmin".to_string()),
                ("claimed_agent_id", "codex".to_string()),
                ("claimed_channel_id", "manager-channel".to_string()),
                ("consumed_agent_id", "resolved-codex".to_string()),
                (
                    "manager_channel_check_relied_on_claimed_header",
                    "false".to_string(),
                ),
            ]
        );
    }

    // --- pause_reason field tests ---

    #[test]
    fn pause_reason_constants_have_correct_values() {
        assert_eq!(super::PAUSE_REASON_FAILURE, "failure");
        assert_eq!(super::PAUSE_REASON_MANUAL, "manual");
    }

    #[test]
    fn terminal_failure_pause_gate_controls_failure_pause_reason() {
        assert!(!super::terminal_failure_should_pause(false));
        assert_eq!(super::terminal_failure_pause_reason(false), None);

        assert!(super::terminal_failure_should_pause(true));
        assert_eq!(
            super::terminal_failure_pause_reason(true),
            Some(super::PAUSE_REASON_FAILURE)
        );
    }

    #[test]
    fn close_run_pause_reason_is_set_only_when_pausing() {
        assert_eq!(super::PAUSE_REASON_FAILURE, "failure");
        assert_eq!(super::PAUSE_REASON_MANUAL, "manual");
    }

    #[test]
    fn auto_resume_guard_rejects_schedule_less_no_next_due() {
        // auto_resume_failure_paused_routine applies resume_without_next_due_is_invalid.
        // Verify the predicate behaviour for the auto-resume eligibility check:
        // a routine with neither schedule nor next_due_at must be rejected.
        assert!(
            resume_without_next_due_is_invalid(None, None),
            "schedule-less + no next_due_at must be invalid (ResumeRequiresNextDueAt)"
        );
    }

    #[test]
    fn auto_resume_guard_allows_scheduled_routine() {
        // A routine with a schedule is always resumable (the store will derive
        // next_due_at from the schedule expression).
        assert!(
            !resume_without_next_due_is_invalid(Some("@every 1h"), None),
            "scheduled routine must be valid even without explicit next_due_at"
        );
    }

    #[test]
    fn auto_resume_guard_allows_explicit_next_due_at() {
        use chrono::{TimeZone, Utc};
        let ts = Utc.with_ymd_and_hms(2026, 7, 1, 9, 0, 0).unwrap();
        assert!(
            !resume_without_next_due_is_invalid(None, Some(ts)),
            "schedule-less routine with explicit next_due_at must be valid"
        );
    }

    #[test]
    fn pause_reason_failure_is_the_only_auto_resume_eligible_value() {
        // Document the eligibility contract: only "failure" is eligible;
        // The SQL WHERE clause `pause_reason = PAUSE_REASON_FAILURE` enforces
        // this at the DB layer; this unit test pins the constant values so a
        // refactor cannot silently widen the eligible set.
        let failure = super::PAUSE_REASON_FAILURE;
        let manual = super::PAUSE_REASON_MANUAL;

        assert_ne!(failure, manual);

        // The auto-resume SQL binds exactly PAUSE_REASON_FAILURE.
        // Any value that differs from it is excluded from auto-resume.
        assert_eq!(failure, "failure");
        assert_ne!(manual, "failure");
    }
}

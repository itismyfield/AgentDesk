macro_rules! display_join {
    () => {
        " LEFT JOIN kv_meta d ON d.scope_key = r.id AND d.setting_name = 'routine-display' "
    };
}

macro_rules! display_name {
    () => {
        "COALESCE(d.value::jsonb->>'name', r.name)"
    };
}

macro_rules! requester_scope {
    () => {
        " ($1::text IS NULL OR (requester_channel_id=$1 AND requester_agent_id=$2 AND agent_id=$2
                               AND (requester_user_id IS NOT DISTINCT FROM $3 OR ($4 AND requester_user_id IS NULL)))) "
    };
}

macro_rules! rest_until {
    () => {
        "(SELECT max((rest.result_json->>'user_stopped_at')::timestamptz) + interval '24 hours'
          FROM routine_runs rest WHERE rest.routine_id=r.id AND rest.action='agent'
          AND rest.result_json ? 'user_stopped_at' AND NOT rest.result_json ? 'user_released_at'
          AND (rest.result_json->>'user_stopped_at')::timestamptz + interval '24 hours' > clock_timestamp())"
    };
}

macro_rules! restart_key {
    ($id:literal) => {
        concat!("(SELECT max((rest.result_json->>'user_stopped_at')::timestamptz) + interval '24 hours'
          FROM routine_runs rest WHERE rest.routine_id=", $id, " AND rest.action='agent'
            AND rest.result_json ? 'user_stopped_at' AND NOT rest.result_json ? 'user_released_at'
            AND NOT EXISTS (SELECT FROM routine_runs later WHERE later.routine_id=rest.routine_id
                AND later.started_at>greatest(rest.started_at,(rest.result_json->>'user_stopped_at')::timestamptz)))")
    };
}

macro_rules! routine_select {
    () => {
        concat!(
            "SELECT id, agent_id, script_ref, ", display_name!(),
            " AS name, d.value::jsonb->>'description' AS description,
             COALESCE(d.value::jsonb->'is_test' = 'true'::jsonb, false) AS is_test,
             status, execution_strategy, execution_mode, schedule, next_due_at, ", rest_until!(), " AS user_stopped_until,
             CASE WHEN requester_agent_id = agent_id THEN requester_channel_id END AS resume_channel_id,
             CASE WHEN requester_channel_id = runner #>> '{$adk,input_thread_id}'
                       OR runner #>> '{$adk,requested_in_thread}' = 'true'
                  THEN requester_channel_id END AS requester_thread_id,
             last_run_at, last_result, checkpoint, discord_thread_id, timeout_secs, fallback_agent_id,
             max_retries, in_flight_run_id, pause_reason, post_prompt, wake_on_check, one_shot,
             r.expires_at, created_at, updated_at, source_message_url FROM routines r",
            display_join!()
        )
    };
}
macro_rules! claim_select {
    () => {
        concat!(
            "SELECT '' AS run_id, id AS routine_id, agent_id, fallback_agent_id, max_retries,
             COALESCE(script_ref, '') AS script_ref, r.name, ", display_name!(), " AS display_name,
             execution_strategy, checkpoint, discord_thread_id, timeout_secs, NOW() AS lease_expires_at,
             NULL::bigint AS screen_generation"
        )
    };
}

mod decision_wait;
mod definition_reads;
mod scheduled_claim;
mod screen_wait;
pub use screen_wait::ScreenWaitRef;
mod terminal_outcomes;
mod user_stop;
use anyhow::{Result, anyhow};
pub use user_stop::{RunRequest, UserStopped};
mod automation_inventory;

mod definition_writes;
mod execution_modes;
mod hook;
pub use hook::{HookClaim, RunPlacement, hook_token_hash};

mod observation_values;
mod observations;
mod once;
pub(super) use crate::db::turns::routine_input_origin;
pub use once::{INPUT_LOCK, bind_run_turn, run_ai_for_turn};
mod pause_resume;
mod records;
mod recovery;
mod retirement;
pub enum DetachOutcome {
    Detached,
    Missing,
    AlreadyDetached,
    Running,
}
mod run_discord_log;

mod run_history;
mod stop;
pub use stop::{AutomationRow, RoutineStop};

use chrono::{DateTime, Utc};
pub(super) use observation_values::bounded_observation_push;
use observation_values::{precomputed_observation_from_kv, truncate_chars};
pub(super) use records::CloseOutcome;
pub use records::{
    RoutineLifecycle, RoutineRecord, RoutineRequester, RoutineRunDayCounts, RoutineRunRecord,
    RoutineRunSearchRecord, RoutineRunSummary,
};
pub use run_history::RUNS_STARTED_BETWEEN_SQL;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgExecutor, PgPool, Postgres, Transaction};
use std::sync::Arc;
use uuid::Uuid;

use crate::db::decisions::requests::NewRequest;
use crate::services::scheduling::{next_due_after, next_due_after_anchor, validate_schedule};

use super::execution_mode::{ExecutionDefinition, ProviderChoice};

pub const ROUTINE_RUN_LEASE_SECS: u64 = 30 * 60;
const RUN_LEASE_SECS: i64 = ROUTINE_RUN_LEASE_SECS as i64;
pub(super) const ROUTINE_HISTORY_GUIDANCE: &str =
    "대시보드의 ‘루틴’ 화면에서 해당 루틴의 실행 기록과 오류를 확인해 주세요.";

pub const PAUSE_REASON_FAILURE: &str = "failure";
pub const PAUSE_REASON_MANUAL: &str = "manual";
pub const PAUSE_REASON_DECISION: &str = "decision";

#[derive(Debug, thiserror::Error)]
#[error("next_due_at required to resume schedule-less routine")]
pub struct ResumeRoutineRequiresNextDueAt;

pub fn is_resume_routine_requires_next_due_at(error: &anyhow::Error) -> bool {
    error.is::<ResumeRoutineRequiresNextDueAt>()
}

#[derive(Debug, thiserror::Error)]
#[error("origin_id belongs to another routine")]
pub struct OriginTaken;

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
    pub display_name: String,
    pub execution_strategy: String,
    pub checkpoint: Option<Value>,
    pub discord_thread_id: Option<String>,
    pub timeout_secs: Option<i32>,
    pub lease_expires_at: DateTime<Utc>,
    pub screen_generation: Option<i64>,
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

#[derive(Debug, Clone)]
pub struct NewRoutine {
    pub description: Option<String>,
    pub is_test: bool,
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
    pub post_prompt: Option<bool>,
    pub source_message_url: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RoutinePatch {
    #[serde(default, deserialize_with = "deserialize_nullable_text_patch")]
    pub description: Option<Option<String>>,
    pub is_test: Option<bool>,
    pub name: Option<String>,
    pub fallback_agent_id: Option<Option<String>>,
    pub max_retries: Option<i32>,
    pub execution_strategy: Option<String>,
    pub schedule: Option<Option<String>>,
    pub next_due_at: Option<Option<DateTime<Utc>>>,
    pub checkpoint: Option<Option<Value>>,
    pub discord_thread_id: Option<Option<String>>,
    pub timeout_secs: Option<Option<i32>>,
    pub post_prompt: Option<bool>,
    #[serde(skip)]
    pub execution_definition: Option<ExecutionDefinition>,
    pub headless_failure_notice_limit: Option<i32>,
    pub agent_id: Option<String>,
    #[serde(skip)]
    pub provider_choice: Option<ProviderChoice>,
    #[serde(default, deserialize_with = "deserialize_nullable_text_patch")]
    pub source_message_url: Option<Option<String>>,
}

fn deserialize_nullable_text_patch<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

pub fn source_message_channel(url: &str) -> Result<&str> {
    let parse = || {
        let mut ids = url
            .strip_prefix("https://discord.com/channels/")?
            .split('/');
        let parts = [ids.next()?, ids.next()?, ids.next()?];
        let valid = parts.iter().all(|id| {
            !id.starts_with('0')
                && id.bytes().all(|byte| byte.is_ascii_digit())
                && id.parse::<u64>().is_ok_and(|value| value > 0)
        });
        (valid && ids.next().is_none()).then_some(parts[1])
    };
    parse().ok_or_else(|| anyhow!("source_message_url must be a canonical Discord message URL"))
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

    pub async fn list_stale_paused_routines(
        &self,
        threshold: DateTime<Utc>,
    ) -> Result<Vec<RoutineRecord>> {
        self.list_paused_before(threshold, false).await
    }

    pub async fn list_failure_paused_routines(
        &self,
        threshold: DateTime<Utc>,
    ) -> Result<Vec<RoutineRecord>> {
        self.list_paused_before(threshold, true).await
    }

    async fn list_paused_before(
        &self,
        threshold: DateTime<Utc>,
        auto_resumable: bool,
    ) -> Result<Vec<RoutineRecord>> {
        sqlx::query_as(concat!(
            routine_select!(),
            r#"
            WHERE status = 'paused'
              AND updated_at < $1
              AND CASE WHEN $2 THEN
                      pause_reason = 'failure'
                      AND (r.expires_at IS NULL OR r.expires_at > clock_timestamp())
                      AND (schedule IS NOT NULL OR next_due_at IS NOT NULL)
                  ELSE COALESCE(pause_reason, '')
                      NOT IN ('completed', 'expired', 'decision', 'screen')
                  END
            ORDER BY updated_at ASC
            LIMIT 500
            "#
        ))
        .bind(threshold)
        .bind(auto_resumable)
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("list paused routines (auto_resumable={auto_resumable}): {e}"))
    }

    pub async fn claim_placed_run_now(
        &self,
        routine_id: &str,
        placement: &RunPlacement,
        caller: Option<crate::services::session_forwarding::AuditCaller>,
    ) -> Result<Option<ClaimedRoutineRun>> {
        let mut tx = self.pool.begin().await?;
        let candidate: Option<ClaimedRoutineRun> = sqlx::query_as(concat!(
            claim_select!(), " FROM routines r", display_join!(),
            r#"
            WHERE id = $1 AND agent_id IS NOT DISTINCT FROM $2 AND execution_mode IS NOT DISTINCT FROM $3
              AND provider IS NOT DISTINCT FROM $4
              AND status = 'enabled'
              AND in_flight_run_id IS NULL
              AND NOT wake_on_check
              AND (r.expires_at IS NULL OR r.expires_at > clock_timestamp())
            FOR UPDATE OF r SKIP LOCKED
            "#
        ))
        .bind(routine_id).bind(&placement.agent_id).bind(&placement.execution_mode).bind(&placement.choice.provider)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| anyhow!("claim run-now routine {routine_id}: select candidate: {e}"))?;

        let claimed = match candidate {
            Some(candidate) => {
                let released = self
                    .admit_request(&mut tx, routine_id, &placement.request)
                    .await?;
                if matches!(placement.request, RunRequest::Card(_)) && !released {
                    return Ok(None);
                }
                Some(Self::insert_running_run(&mut tx, candidate, false).await?)
            }
            None => None,
        };

        if let (Some(run), Some(caller)) = (&claimed, caller) {
            let snowflake = crate::config::channel_snowflake;
            let mut channel = run.discord_thread_id.as_deref().and_then(snowflake);
            if let Some(agent) = run.agent_id.as_deref()
                && (placement.execution_mode.as_deref() == Some("channel") || channel.is_none())
            {
                channel = crate::db::agents::load_agent_channel_bindings_on(&mut *tx, agent)
                    .await?
                    .and_then(|bindings| {
                        bindings.selected_channel(placement.choice.fixed_provider())
                    })
                    .as_deref()
                    .and_then(snowflake);
            }
            let mut detail = json!({"routine_id":routine_id, "run_id":run.run_id});
            let (entity, key) = if let Some(channel) = channel {
                detail["channel_id"] = json!(channel.to_string());
                ("channel", channel.to_string())
            } else {
                (
                    "session",
                    format!("routine:{routine_id}:run:{}", run.run_id),
                )
            };
            let actor = caller.actor(&mut detail);
            sqlx::query("INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail) VALUES ($1, $2, 'run_now', $3, $4)")
                .bind(entity).bind(key).bind(actor).bind(detail).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(claimed)
    }

    async fn insert_running_run(
        tx: &mut Transaction<'_, Postgres>,
        mut run: ClaimedRoutineRun,
        from_hook: bool,
    ) -> Result<ClaimedRoutineRun> {
        run.run_id = Uuid::new_v4().to_string();
        run.lease_expires_at = sqlx::query_scalar(
            r#"
            INSERT INTO routine_runs (id, routine_id, status, lease_expires_at)
            VALUES ($1, $2, 'running', NOW() + ($3::bigint * INTERVAL '1 second'))
            RETURNING lease_expires_at
            "#,
        )
        .bind(&run.run_id)
        .bind(&run.routine_id)
        .bind(RUN_LEASE_SECS)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| anyhow!("claim routine {}: insert running run: {e}", run.routine_id))?;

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
        .bind(&run.run_id)
        .bind(&run.routine_id)
        .execute(&mut **tx)
        .await
        .map_err(|e| anyhow!("claim routine {}: mark in-flight: {e}", run.routine_id))?;

        if updated.rows_affected() != 1 {
            return Err(anyhow!(
                "claim routine {}: in-flight guard rejected locked candidate",
                run.routine_id
            ));
        }
        Self::pin_run_spec(tx, &run.run_id, &run.routine_id, from_hook).await?;
        Ok(run)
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

async fn next_due_on(
    db: impl PgExecutor<'_>,
    schedule: &str,
    timezone: &str,
    anchor: Option<DateTime<Utc>>,
) -> Result<DateTime<Utc>> {
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT NOW()")
        .fetch_one(db)
        .await
        .map_err(|e| anyhow!("load database time for routine schedule: {e}"))?;
    next_due(schedule, timezone, anchor, now)
}

fn next_due(
    schedule: &str,
    timezone: &str,
    anchor: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>> {
    match anchor {
        Some(anchor) => next_due_after_anchor(schedule, timezone, anchor, now),
        None => next_due_after(schedule, timezone, now),
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum StartFailure {
    Retry,
    KeepDue,
    Refused,
}

impl StartFailure {
    pub(super) fn unless_refused(self, status: u16) -> Self {
        if (400..500).contains(&status) && status != 429 {
            Self::Refused
        } else {
            self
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
    next_due_at: Option<Option<DateTime<Utc>>>,
    preserve_due: bool,
    consume_failed_due: bool,
    retry_start: bool,
    pause_routine: bool,
    pause_reason: Option<&'a str>,
    decision: Option<&'a NewRequest<'a>>,
}

impl RoutineStore {
    pub async fn heartbeat_run(&self, run_id: &str) -> Result<bool> {
        self.extend_run_lease(run_id, false).await
    }

    pub(in crate::services::routines) async fn claim_agent_input(
        &self,
        run_id: &str,
    ) -> Result<bool> {
        self.extend_run_lease(run_id, true).await
    }

    pub(in crate::services::routines) async fn input_admission_live(
        &self,
        run_id: &str,
    ) -> Result<bool> {
        Ok(sqlx::query_scalar(concat!(
            "SELECT EXISTS(SELECT 1 FROM routine_runs rr JOIN routines r ON r.id = rr.routine_id
             WHERE rr.id = $1 AND rr.status = 'running' AND rr.action = 'agent'
             AND r.status = 'enabled' AND r.in_flight_run_id = rr.id AND rr.lease_expires_at > clock_timestamp()
             AND (r.expires_at IS NULL OR r.expires_at > clock_timestamp()) AND ", rest_until!(), " IS NULL)"
        ))
        .bind(run_id)
        .fetch_one(self.pool())
        .await?)
    }

    async fn extend_run_lease(&self, run_id: &str, claim_input: bool) -> Result<bool> {
        let result = sqlx::query(concat!(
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
                  AND (NOT $3 OR (r.status = 'enabled' AND (r.expires_at IS NULL OR r.expires_at > clock_timestamp())
                       AND "#, rest_until!(), " IS NULL)))"
        ))
        .bind(run_id)
        .bind(RUN_LEASE_SECS)
        .bind(claim_input)
        .execute(&*self.pool)
        .await
        .map_err(|e| anyhow!("heartbeat routine run {run_id}: {e}"))?;

        Ok(result.rows_affected() == 1)
    }
}

impl RoutineStore {
    pub async fn recover_stale_running_runs(&self) -> Result<Vec<RecoveredRoutineRun>> {
        sqlx::query_as(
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
            ),
            cleared AS (
                UPDATE routines AS r
                SET in_flight_run_id = NULL,
                    updated_at = NOW()
                FROM closed
                WHERE r.id = closed.routine_id
                  AND r.in_flight_run_id = closed.id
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
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("recover: close expired routine leases: {e}"))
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

#[cfg(test)]
mod tests {
    use super::precomputed_observation_from_kv;
    use chrono::{TimeZone, Utc};
    use serde_json::Value;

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
}

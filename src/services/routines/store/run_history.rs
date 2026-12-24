use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};

use super::{RoutineRunDayCounts, RoutineRunRecord, RoutineRunSearchRecord, RoutineStore};
use crate::utils::api::clamp_api_limit;

impl RoutineStore {
    pub async fn list_runs(&self, routine_id: &str, limit: i64) -> Result<Vec<RoutineRunRecord>> {
        let limit = clamp_api_limit(usize::try_from(limit).ok()) as i64;
        sqlx::query_as(
            r#"
            SELECT id, routine_id, status, action, turn_id, lease_expires_at,
                   retry_count, next_retry_at, attempts,
                   result_json, error, discord_log_status, discord_log_error,
                   discord_message_id, discord_log_sections, run_spec, started_at,
                   finished_at, created_at, updated_at,
                   CASE WHEN screen_state IS NOT NULL THEN jsonb_build_object(
                     'run_id', id, 'generation', screen_generation, 'handoff_ref', screen_ref) END AS routine_wait,
                   (SELECT CASE
                        WHEN m.transport_state = 'acked' THEN 'posted_turn_unconfirmed'
                        WHEN m.transport_state = 'unknown' THEN 'completion_unconfirmed'
                        WHEN m.transport_state = 'posting' THEN 'posting'
                        WHEN m.status = 'failed' THEN 'delivery_failed'
                        ELSE 'reserved' END
                      FROM message_outbox m
                      WHERE m.reason_code = 'routine_failure_incident'
                        AND m.session_key = 'routine:' || routine_runs.routine_id || ':failure_incident:' || routine_runs.id
                      ORDER BY m.id DESC LIMIT 1) AS failure_incident
            FROM routine_runs
            WHERE routine_id = $1
            ORDER BY started_at DESC, created_at DESC
            LIMIT $2
            "#,
        )
        .bind(routine_id)
        .bind(limit)
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("list routine runs {routine_id}: {e}"))
    }

    /// The newest run of each listed routine, ordered as `list_runs` orders them.
    pub async fn latest_runs(&self, routine_ids: &[String]) -> Result<Vec<RoutineRunRecord>> {
        sqlx::query_as(
            r#"
            SELECT DISTINCT ON (routine_id)
                   id, routine_id, status, action, turn_id, lease_expires_at,
                   retry_count, next_retry_at, attempts,
                   result_json, error, discord_log_status, discord_log_error,
                   discord_message_id, discord_log_sections, run_spec, started_at,
                   finished_at, created_at, updated_at
            FROM routine_runs
            WHERE routine_id = ANY($1)
            ORDER BY routine_id, started_at DESC, created_at DESC
            "#,
        )
        .bind(routine_ids)
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("list latest routine runs: {e}"))
    }

    pub async fn run_day_counts(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<RoutineRunDayCounts>> {
        sqlx::query_as(
            r#"
            SELECT ((rr.started_at AT TIME ZONE 'UTC') + INTERVAL '9 hours')::date AS date,
                   COUNT(*) AS total,
                   COUNT(*) FILTER (WHERE rr.status = 'succeeded') AS succeeded,
                   COUNT(*) FILTER (WHERE rr.status IN ('failed', 'error')) AS failed,
                   COUNT(*) FILTER (WHERE rr.status = 'interrupted') AS interrupted,
                   COUNT(*) FILTER (WHERE rr.status = 'paused') AS paused
            FROM routines r
            JOIN routine_runs rr
              ON rr.routine_id = r.id AND rr.started_at >= $1 AND rr.started_at < $2
            GROUP BY 1
            ORDER BY 1
            "#,
        )
        .bind(start)
        .bind(end)
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("count routine runs by KST day: {e}"))
    }

    pub async fn runs_started_between(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<RoutineRunSearchRecord>> {
        let limit = clamp_api_limit(usize::try_from(limit).ok()) as i64;
        sqlx::query_as(RUNS_STARTED_BETWEEN_SQL)
            .bind(start)
            .bind(end)
            .bind(limit)
            .fetch_all(&*self.pool)
            .await
            .map_err(|e| anyhow!("list routine runs started between {start} and {end}: {e}"))
    }

    pub async fn search_run_results(
        &self,
        query: &str,
        agent_id: Option<&str>,
        status: Option<&str>,
        since: Option<DateTime<Utc>>,
        limit: i64,
    ) -> Result<Vec<RoutineRunSearchRecord>> {
        let limit = clamp_api_limit(usize::try_from(limit).ok()) as i64;
        let pattern = format!("%{}%", escape_like_pattern(query));
        sqlx::query_as(
            r#"
            SELECT
                rr.id,
                rr.routine_id,
                r.agent_id,
                r.script_ref,
                r.name,
                rr.status,
                rr.action,
                rr.result_json,
                rr.error,
                rr.started_at,
                rr.finished_at,
                rr.created_at,
                rr.updated_at
            FROM routine_runs rr
            JOIN routines r ON r.id = rr.routine_id
            WHERE rr.result_json IS NOT NULL
              AND rr.result_json::text ILIKE $1 ESCAPE '\'
              AND ($2::text IS NULL OR r.agent_id = $2)
              AND ($3::text IS NULL OR rr.status = $3)
              AND ($4::timestamptz IS NULL OR rr.created_at >= $4)
            ORDER BY rr.created_at DESC
            LIMIT $5
            "#,
        )
        .bind(pattern)
        .bind(agent_id)
        .bind(status)
        .bind(since)
        .bind(limit)
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("search routine run results: {e}"))
    }
}

pub const RUNS_STARTED_BETWEEN_SQL: &str = r#"
    SELECT rr.id, rr.routine_id, r.agent_id, r.script_ref, r.name, rr.status, rr.action,
           rr.result_json, rr.error, rr.started_at, rr.finished_at, rr.created_at, rr.updated_at
    FROM routines r
    JOIN routine_runs rr
      ON rr.routine_id = r.id AND rr.started_at >= $1 AND rr.started_at < $2
    ORDER BY rr.started_at DESC, rr.created_at DESC, rr.id DESC
    LIMIT $3
"#;

fn escape_like_pattern(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{RUN_LEASE_SECS, RoutineStore, RunningAgentRoutineRun};

impl RoutineStore {
    pub async fn list_running_agent_runs(&self, limit: u32) -> Result<Vec<RunningAgentRoutineRun>> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        sqlx::query_as(
            r#"
            SELECT rr.id AS run_id,
                   rr.routine_id,
                   CASE WHEN rr.run_spec IS NULL THEN r.agent_id
                        ELSE rr.run_spec ->> 'agent_id' END AS agent_id,
                   CASE WHEN rr.run_spec IS NULL THEN r.fallback_agent_id
                        ELSE rr.run_spec ->> 'fallback_agent_id' END AS fallback_agent_id,
                   CASE WHEN rr.run_spec IS NULL THEN r.max_retries
                        ELSE (rr.run_spec ->> 'max_retries')::int END AS max_retries,
                   rr.retry_count,
                   r.script_ref,
                   r.name,
                   CASE WHEN rr.run_spec IS NULL THEN r.execution_strategy
                        ELSE rr.run_spec ->> 'execution_strategy' END AS execution_strategy,
                   CASE WHEN rr.run_spec IS NULL THEN r.discord_thread_id
                        ELSE rr.run_spec ->> 'discord_thread_id' END AS discord_thread_id,
                   rr.turn_id,
                   rr.next_retry_at,
                   rr.attempts,
                   rr.result_json,
                   rr.started_at,
                   CASE WHEN rr.run_spec IS NULL THEN r.timeout_secs
                        ELSE (rr.run_spec ->> 'timeout_secs')::int END AS timeout_secs
            FROM routine_runs rr
            JOIN routines r ON r.id = rr.routine_id
            WHERE rr.status = 'running'
              AND rr.action = 'agent'
              AND rr.result_json->>'owner_recovering' IS DISTINCT FROM 'true'
              AND (
                    rr.turn_id IS NOT NULL
                    OR (rr.next_retry_at IS NOT NULL AND rr.next_retry_at <= NOW())
                  )
            ORDER BY COALESCE(rr.next_retry_at, rr.started_at) ASC, rr.created_at ASC
            LIMIT $1
            "#,
        )
        .bind(i64::from(limit))
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("list running agent routine runs: {e}"))
    }

    pub async fn heartbeat_running_agent_runs(&self) -> Result<u64> {
        let result = sqlx::query(
            r#"
            UPDATE routine_runs
            SET lease_expires_at = NOW() + ($1::bigint * INTERVAL '1 second'),
                updated_at = NOW()
            WHERE status = 'running'
              AND action = 'agent'
              AND result_json->>'owner_recovering' IS DISTINCT FROM 'true'
              AND (turn_id IS NOT NULL OR next_retry_at IS NOT NULL)
            "#,
        )
        .bind(RUN_LEASE_SECS)
        .execute(&*self.pool)
        .await
        .map_err(|e| anyhow!("heartbeat running agent routine runs: {e}"))?;

        Ok(result.rows_affected())
    }

    pub async fn schedule_agent_retry(
        &self,
        run_id: &str,
        next_retry_at: DateTime<Utc>,
        result_json: Option<Value>,
        error: &str,
        failed_agent_id: Option<&str>,
        attempt_kind: &str,
    ) -> Result<bool> {
        let result = sqlx::query(
            r#"
            UPDATE routine_runs
            SET action = 'agent',
                turn_id = NULL,
                next_retry_at = $2,
                retry_count = retry_count + 1,
                result_json = $3,
                error = $4,
                owned_tmux_session = NULL,
                lease_expires_at = NOW() + ($5::bigint * INTERVAL '1 second'),
                attempts = COALESCE(attempts, '[]'::jsonb) || jsonb_build_array(
                    jsonb_build_object(
                        'event', 'retry_scheduled',
                        'agent_id', $6,
                        'kind', $7,
                        'error', $4,
                        'next_retry_at', $2,
                        'at', NOW()
                    )
                ),
                updated_at = NOW()
            WHERE id = $1
              AND status = 'running'
            "#,
        )
        .bind(run_id)
        .bind(next_retry_at)
        .bind(result_json)
        .bind(error)
        .bind(RUN_LEASE_SECS)
        .bind(failed_agent_id)
        .bind(attempt_kind)
        .execute(&*self.pool)
        .await
        .map_err(|e| anyhow!("schedule routine agent retry {run_id}: {e}"))?;

        Ok(result.rows_affected() == 1)
    }
}

use anyhow::{Error, Result};

use super::{RUN_LEASE_SECS, RoutineStore};

impl RoutineStore {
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
        .map_err(|e| {
            Error::msg(["heartbeat running agent routine runs: ", &e.to_string()].concat())
        })?;

        Ok(result.rows_affected())
    }

    /// Extend the lease for a running routine run.
    ///
    /// Executors must call this periodically while JS execution is active.
    /// Boot recovery only interrupts rows whose lease has expired.
    pub async fn heartbeat_run(&self, run_id: &str) -> Result<bool> {
        let result = sqlx::query(
            r#"
            UPDATE routine_runs
            SET lease_expires_at = NOW() + ($2::bigint * INTERVAL '1 second'),
                updated_at = NOW()
            WHERE id = $1
              AND status = 'running'
            "#,
        )
        .bind(run_id)
        .bind(RUN_LEASE_SECS)
        .execute(&*self.pool)
        .await
        .map_err(|e| {
            Error::msg(["heartbeat routine run ", run_id, ": ", &e.to_string()].concat())
        })?;

        Ok(result.rows_affected() == 1)
    }
}

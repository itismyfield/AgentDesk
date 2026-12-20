use anyhow::{Error, Result};

use super::{RUN_LEASE_SECS, RoutineStore};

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

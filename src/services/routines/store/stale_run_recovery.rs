use anyhow::{Error, Result};

use super::{RecoveredRoutineRun, RoutineStore};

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
                  AND (run_spec->>'retry_after_start' IS DISTINCT FROM 'false'
                       OR action IS DISTINCT FROM 'agent' OR turn_id IS NULL
                       OR jsonb_typeof(result_json->'owner_input') IS DISTINCT FROM 'object')
                FOR UPDATE SKIP LOCKED
            ),
            closed AS (
                UPDATE routine_runs AS rr
                SET status = 'interrupted',
                    result_json = CASE WHEN rr.result_json->>'status'='start_pending'
                        THEN jsonb_set(rr.result_json,'{status}','"completion_unconfirmed"') ELSE rr.result_json END,
                    finished_at = NOW(),
                    updated_at = NOW(),
                    lease_expires_at = NULL,
                    error = 'interrupted by expired routine lease'
                FROM expired
                WHERE rr.id = expired.id
                  AND rr.status = 'running'
                  AND rr.lease_expires_at IS NOT NULL
                  AND rr.lease_expires_at < NOW()
                RETURNING rr.id, rr.routine_id, rr.owned_tmux_session, rr.run_spec
            )
            SELECT closed.id AS run_id,
                   r.id AS routine_id,
                   CASE WHEN closed.run_spec IS NULL THEN r.agent_id
                        ELSE closed.run_spec ->> 'agent_id' END AS agent_id,
                   COALESCE(r.script_ref, r.runner->>'program') AS script_ref,
                   r.name,
                   CASE WHEN closed.run_spec IS NULL THEN r.discord_thread_id
                        ELSE closed.run_spec ->> 'discord_thread_id' END AS discord_thread_id,
                   CASE WHEN closed.run_spec IS NULL THEN r.execution_strategy
                        ELSE closed.run_spec ->> 'execution_strategy' END AS execution_strategy,
                   closed.owned_tmux_session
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

        Self::record_late_completions(&mut tx).await?;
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

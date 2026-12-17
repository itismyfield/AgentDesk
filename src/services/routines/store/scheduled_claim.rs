use anyhow::{Result, anyhow};
use sqlx::{Postgres, Transaction};

use super::{ClaimedRoutineRun, RoutineClaimCandidate, RoutineStore};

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

        let mut tx = self.pool.begin().await?;
        Self::seed_scheduled_due_times(&mut tx, &self.default_timezone).await?;
        let candidates: Vec<RoutineClaimCandidate> = sqlx::query_as(
            r#"
            SELECT id, agent_id, fallback_agent_id, max_retries,
                   COALESCE(script_ref, runner->>'program') AS script_ref, name,
                   execution_strategy, checkpoint, discord_thread_id, timeout_secs
            FROM routines
            WHERE status = 'enabled'
              AND next_due_at IS NOT NULL
              AND next_due_at <= NOW()
              AND in_flight_run_id IS NULL
            ORDER BY next_due_at ASC, created_at ASC
            LIMIT $1
            FOR UPDATE SKIP LOCKED
            "#,
        )
        .bind(i64::from(limit))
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

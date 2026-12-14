use anyhow::{Result, anyhow};
use sqlx::{Postgres, Transaction};

use super::{ClaimedRoutineRun, RoutineClaimCandidate, RoutineStore};

#[derive(sqlx::FromRow)]
pub struct SchedulerDeadlines {
    pub observed_at: chrono::DateTime<chrono::Utc>,
    pub due: Option<chrono::DateTime<chrono::Utc>>,
    pub active_agent: bool,
    pub retry: Option<chrono::DateTime<chrono::Utc>>,
    pub lease: Option<chrono::DateTime<chrono::Utc>>,
    pub stale_alert: Option<chrono::DateTime<chrono::Utc>>,
    pub stale_paused: bool,
    pub auto_resume: Option<chrono::DateTime<chrono::Utc>>,
}

impl RoutineStore {
    pub async fn scheduler_deadlines(
        &self,
        stale_paused_after: Option<i64>,
        resume_after: Option<i64>,
    ) -> Result<SchedulerDeadlines> {
        Ok(sqlx::query_as(
            r#"
            SELECT NOW() AS observed_at,
                (SELECT next_due_at FROM routines
                 WHERE status = 'enabled' AND next_due_at IS NOT NULL AND in_flight_run_id IS NULL
                 ORDER BY next_due_at LIMIT 1) AS due,
                EXISTS (SELECT 1 FROM routine_runs
                        WHERE status = 'running' AND action = 'agent'
                          AND result_json->>'owner_recovering' IS DISTINCT FROM 'true'
                          AND (turn_id IS NOT NULL OR next_retry_at IS NOT NULL)) AS active_agent,
                (SELECT MIN(next_retry_at) FROM routine_runs
                 WHERE status = 'running' AND action = 'agent'
                   AND result_json->>'owner_recovering' IS DISTINCT FROM 'true') AS retry,
                (SELECT lease_expires_at FROM routine_runs
                 WHERE status = 'running' AND lease_expires_at IS NOT NULL
                 ORDER BY lease_expires_at LIMIT 1) AS lease,
                (SELECT MIN(updated_at) + ($1::bigint * INTERVAL '1 second')
                 FROM routines WHERE $1 IS NOT NULL AND status = 'paused'
                   AND updated_at >= $3::timestamptz - ($1::bigint * INTERVAL '1 second')) AS stale_alert,
                EXISTS (SELECT 1 FROM routines WHERE $1 IS NOT NULL AND status = 'paused'
                        AND updated_at < $3::timestamptz - ($1::bigint * INTERVAL '1 second')) AS stale_paused,
                (SELECT MIN(updated_at) + ($2::bigint * INTERVAL '1 second')
                 FROM routines WHERE $2 IS NOT NULL AND status = 'paused' AND pause_reason = 'failure'
                   AND (schedule IS NOT NULL OR next_due_at IS NOT NULL)) AS auto_resume
            "#,
        )
        .bind(stale_paused_after)
        .bind(resume_after)
        .bind(chrono::Utc::now())
        .fetch_one(self.pool())
        .await?)
    }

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
            claimed.push(self.insert_scheduled_run(&mut tx, candidate).await?);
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

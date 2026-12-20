use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use sqlx::{Postgres, Transaction};

use super::{ClaimedRoutineRun, RoutineClaimCandidate, RoutineStore};

type PlacementCandidate = (String, Option<String>, Option<String>);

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
        let mut ids = Vec::new();
        let mut cursor: Option<(DateTime<Utc>, DateTime<Utc>, String)> = None;
        while ids.len() < limit as usize {
            let page: Vec<(String, Option<String>, Option<String>, DateTime<Utc>, DateTime<Utc>)> = sqlx::query_as(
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
                if is_local((id.clone(), agent, mode)).await? {
                    ids.push(id);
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
              AND id = ANY($2)
            ORDER BY next_due_at ASC, created_at ASC, id ASC
            LIMIT $1
            FOR UPDATE SKIP LOCKED
            "#,
        )
        .bind(i64::from(limit))
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| anyhow!("claim due routines: select candidates: {e}"))?;

        let mut claimed = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            let Some(definition): Option<Option<String>> = sqlx::query_scalar(
                "SELECT execution_mode FROM routines WHERE id = $1
                 AND (expires_at IS NULL OR expires_at > clock_timestamp())",
            )
            .bind(&candidate.id)
            .fetch_optional(&mut *tx)
            .await?
            else {
                continue;
            };
            if is_local((candidate.id.clone(), candidate.agent_id.clone(), definition)).await? {
                let still_eligible: bool = sqlx::query_scalar(
                    "SELECT expires_at IS NULL OR expires_at > clock_timestamp() FROM routines WHERE id = $1",
                )
                .bind(&candidate.id)
                .fetch_one(&mut *tx)
                .await?;
                if still_eligible {
                    claimed.push(Self::insert_scheduled_run(&mut tx, candidate).await?);
                }
            }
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

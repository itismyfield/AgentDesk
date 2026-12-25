use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use sqlx::{Postgres, Transaction};

use super::{ClaimedRoutineRun, RoutineStore, next_due_on};

type PlacementCandidate = (String, Option<String>, Option<String>, Option<String>);
type DueRow = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    DateTime<Utc>,
    DateTime<Utc>,
    Option<String>,
);

impl RoutineStore {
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
        let (mut ids, mut agents, mut modes, mut providers) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut screens = Vec::new();
        let mut cursor: Option<(DateTime<Utc>, DateTime<Utc>, String)> = None;
        while ids.len() + screens.len() < limit as usize {
            let page: Vec<DueRow> = sqlx::query_as(
                "SELECT * FROM (
                     SELECT id, agent_id, execution_mode, provider, next_due_at, created_at, NULL::text AS screen_run
                     FROM routines WHERE status='enabled' AND next_due_at<=NOW() AND in_flight_run_id IS NULL
                       AND (expires_at IS NULL OR expires_at>clock_timestamp())
                     UNION ALL
                     SELECT r.id, rr.run_spec->>'agent_id', rr.run_spec->>'execution_mode', r.provider, rr.updated_at,r.created_at,rr.id
                     FROM routine_runs rr JOIN routines r ON r.id=rr.routine_id AND r.in_flight_run_id=rr.id
                     WHERE rr.screen_state='ready' AND r.status='paused' AND r.pause_reason='screen'
                       AND (r.expires_at IS NULL OR r.expires_at>clock_timestamp())
                 ) due WHERE NOT EXISTS (SELECT 1 FROM global_stop)
                   AND ($1::timestamptz IS NULL OR (next_due_at, created_at, id) > ($1, $2, $3))
                 ORDER BY next_due_at, created_at, id LIMIT 64",
            )
            .bind(cursor.as_ref().map(|(due, _, _)| *due))
            .bind(cursor.as_ref().map(|(_, created, _)| *created))
            .bind(cursor.as_ref().map(|(_, _, id)| id.as_str()))
            .fetch_all(self.pool())
            .await?;
            let size = page.len();
            for (id, agent, mode, provider, due, created, screen) in page {
                cursor = Some((due, created, id.clone()));
                if is_local((id.clone(), agent.clone(), mode.clone(), provider.clone())).await? {
                    if let Some(run) = screen {
                        screens.push((run, agent, mode, provider));
                    } else {
                        ids.push(id);
                        agents.push(agent);
                        modes.push(mode);
                        providers.push(provider);
                    }
                    if ids.len() + screens.len() >= limit as usize {
                        break;
                    }
                }
            }
            if size < 64 {
                break;
            }
        }
        if ids.is_empty() && screens.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.pool.begin().await?;
        let candidates: Vec<ClaimedRoutineRun> = sqlx::query_as(concat!(
            "SELECT ",
            claim_columns!(),
            r#"
            FROM routines
            WHERE status = 'enabled'
              AND next_due_at IS NOT NULL
              AND next_due_at <= NOW()
              AND in_flight_run_id IS NULL
              AND (expires_at IS NULL OR expires_at > clock_timestamp())
              AND EXISTS (SELECT 1 FROM unnest($2::text[], $3::text[], $4::text[], $5::text[]) AS placed(rid, agent, mode, chosen_provider)
                          WHERE rid = routines.id AND agent IS NOT DISTINCT FROM routines.agent_id
                            AND mode IS NOT DISTINCT FROM routines.execution_mode
                            AND chosen_provider IS NOT DISTINCT FROM routines.provider)
            ORDER BY next_due_at ASC, created_at ASC, id ASC
            LIMIT $1
            FOR UPDATE SKIP LOCKED
            "#
        ))
        .bind(i64::from(limit))
        .bind(ids)
        .bind(agents)
        .bind(modes)
        .bind(providers)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| anyhow!("claim due routines: select candidates: {e}"))?;

        if sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM global_stop)")
            .fetch_one(&mut *tx)
            .await?
        {
            tx.commit().await?;
            return Ok(Vec::new());
        }
        let mut claimed = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            claimed.push(Self::insert_scheduled_run(&mut tx, candidate).await?);
        }
        for (run, agent, mode, provider) in screens {
            if let Some(resumed) = self
                .resume_screen(&mut tx, &run, &agent, &mode, &provider)
                .await?
            {
                claimed.push(resumed);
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
            let next_due_at = match next_due_on(&mut **tx, &schedule, default_timezone, None).await
            {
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

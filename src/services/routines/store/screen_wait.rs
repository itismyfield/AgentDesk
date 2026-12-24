use super::*;
use crate::services::routines::action::checkpoint::{
    quiet_until, script_checkpoint, with_quiet_until,
};

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenWaitRef {
    pub run_id: String,
    pub generation: i64,
    pub handoff_ref: Uuid,
}

#[derive(sqlx::FromRow)]
struct ScreenSchedule {
    absolute: bool,
    hook: bool,
    schedule: Option<String>,
    next_due_at: Option<DateTime<Utc>>,
    started_at: DateTime<Utc>,
    observed: DateTime<Utc>,
}

impl ScreenSchedule {
    fn next_due(self, timezone: &str, expired: bool) -> Result<Option<DateTime<Utc>>> {
        if self.absolute || (expired && self.schedule.is_none()) {
            return Ok(None);
        }
        if self.hook || self.next_due_at.is_some_and(|due| due > self.started_at) {
            return Ok(self.next_due_at);
        }
        self.schedule
            .map(|schedule| match self.next_due_at {
                Some(due) => next_due_after_anchor(&schedule, timezone, due, self.observed),
                None => next_due_after(&schedule, timezone, self.observed),
            })
            .transpose()
    }
}

#[derive(sqlx::FromRow)]
struct ScreenClaim {
    screen_generation: i64,
    screen_checkpoint: Option<Value>,
    screen_quiet_until: Option<DateTime<Utc>>,
    #[sqlx(flatten)]
    schedule: ScreenSchedule,
}

async fn lock_owner(tx: &mut sqlx::PgConnection, run: &str, skip: bool) -> Result<Option<String>> {
    macro_rules! sql {
        ($mode:literal) => {
            concat!("WITH run AS MATERIALIZED (SELECT id, routine_id FROM routine_runs WHERE id=$1 FOR UPDATE", $mode,
                ") SELECT r.id FROM run JOIN routines r ON r.id=run.routine_id AND r.in_flight_run_id=run.id FOR UPDATE OF r", $mode)
        };
    }
    let sql = if skip { sql!(" SKIP LOCKED") } else { sql!("") };
    Ok(sqlx::query_scalar(sql).bind(run).fetch_optional(tx).await?)
}

impl RoutineStore {
    pub(in crate::services::routines) async fn pause_for_screen(
        &self,
        claim: &ClaimedRoutineRun,
        checkpoint: Option<Value>,
    ) -> Result<bool> {
        let agent = claim
            .agent_id
            .as_deref()
            .ok_or_else(|| anyhow!("screen wait requires a pinned agent"))?;
        let until = quiet_until(checkpoint.as_ref());
        let checkpoint = checkpoint
            .and_then(script_checkpoint)
            .or_else(|| claim.checkpoint.clone().and_then(script_checkpoint));
        if let Some(value) = &checkpoint
            && let Some(error) = checkpoint_size_error(value, self.max_checkpoint_bytes)?
        {
            return Err(anyhow!(error));
        }
        let mut tx = self.pool.begin().await?;
        if lock_owner(&mut tx, &claim.run_id, false).await?.as_ref() != Some(&claim.routine_id) {
            return Ok(false);
        }
        let registered: Option<i64> = sqlx::query_scalar(
            "WITH t AS MATERIALIZED (SELECT clock_timestamp() AS now)
             UPDATE routine_runs rr SET screen_state='waiting', status='paused', action='pause',
                 screen_generation=screen_generation+1, screen_ref=$3,
                 screen_expires_at=LEAST(t.now + interval '10 minutes', r.expires_at),
                 screen_checkpoint=$4, screen_quiet_until=$5, lease_expires_at=NULL, updated_at=t.now
             FROM routines r, t WHERE rr.id=$1 AND rr.routine_id=r.id AND r.in_flight_run_id=rr.id
                 AND rr.run_spec->>'agent_id'=$2 AND r.agent_id=$2 AND rr.run_spec->>'execution_mode' IS NOT DISTINCT FROM r.execution_mode
                 AND (r.name, r.fallback_agent_id, r.max_retries, r.timeout_secs, COALESCE(r.script_ref,''),r.execution_strategy)
                     IS NOT DISTINCT FROM ($6,$7,$8,$9,$10,$11)
                 AND r.status='enabled' AND rr.status='running' AND rr.action IS NULL
                 AND rr.finished_at IS NULL AND rr.decision_request_id IS NULL AND rr.screen_state IS NULL AND rr.screen_generation=$12
                 AND rr.lease_expires_at > t.now AND (r.expires_at IS NULL OR r.expires_at > t.now)
             RETURNING screen_generation"
        ).bind(&claim.run_id).bind(agent).bind(Uuid::new_v4()).bind(checkpoint).bind(until)
            .bind(&claim.name).bind(&claim.fallback_agent_id).bind(claim.max_retries).bind(claim.timeout_secs).bind(&claim.script_ref).bind(&claim.execution_strategy).bind(claim.screen_generation.unwrap_or(0))
            .fetch_optional(&mut *tx).await?;
        if registered.is_none() {
            let live: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM routine_runs rr JOIN routines r ON r.in_flight_run_id=rr.id AND r.id=rr.routine_id
                 WHERE rr.id=$1 AND rr.screen_generation=$2 AND rr.status='running' AND rr.action IS NULL
                 AND rr.lease_expires_at>clock_timestamp() AND r.status='enabled')"
            ).bind(&claim.run_id).bind(claim.screen_generation.unwrap_or(0)).fetch_one(&mut *tx).await?;
            return if live {
                Err(anyhow!("screen wait definition or deadline changed"))
            } else {
                Ok(false)
            };
        }
        sqlx::query_scalar::<_, String>(
            "UPDATE routines SET status='paused', pause_reason='screen', updated_at=clock_timestamp()
             WHERE id=$1 AND status='enabled' AND in_flight_run_id=$2 RETURNING id"
        ).bind(&claim.routine_id).bind(&claim.run_id).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(true)
    }

    pub(crate) async fn screen_link_available(
        &self,
        wait: &ScreenWaitRef,
        agent: &str,
    ) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM routine_runs rr JOIN routines r ON r.in_flight_run_id=rr.id AND r.id=rr.routine_id
             WHERE rr.id=$1 AND rr.screen_generation=$2 AND rr.screen_ref=$3 AND rr.run_spec->>'agent_id'=$4
                 AND rr.screen_state='waiting' AND r.status='paused' AND r.pause_reason='screen'
                 AND rr.screen_expires_at>clock_timestamp() AND (r.expires_at IS NULL OR r.expires_at>clock_timestamp()))"
        ).bind(&wait.run_id).bind(wait.generation).bind(wait.handoff_ref).bind(agent).fetch_one(self.pool()).await?)
    }

    pub(crate) async fn bind_screen(
        &self,
        wait: &ScreenWaitRef,
        agent: &str,
    ) -> Result<Option<(DateTime<Utc>, std::time::Instant)>> {
        self.advance_screen(wait, agent, false).await
    }

    pub(crate) async fn complete_screen(&self, wait: &ScreenWaitRef, agent: &str) -> Result<bool> {
        Ok(self.advance_screen(wait, agent, true).await?.is_some())
    }

    async fn advance_screen(
        &self,
        wait: &ScreenWaitRef,
        agent: &str,
        done: bool,
    ) -> Result<Option<(DateTime<Utc>, std::time::Instant)>> {
        let mut tx = self.pool.begin().await?;
        if lock_owner(&mut tx, &wait.run_id, false).await?.is_none() {
            return Ok(None);
        }
        let (before, after) = if done {
            ("linked", "ready")
        } else {
            ("waiting", "linked")
        };
        let started = std::time::Instant::now();
        let change: Option<(DateTime<Utc>, DateTime<Utc>)> = sqlx::query_as(
            "WITH t AS MATERIALIZED (SELECT clock_timestamp() AS now)
             UPDATE routine_runs rr SET screen_state=$6, updated_at=t.now FROM routines r,t
             WHERE rr.id=$1 AND rr.screen_generation=$2 AND rr.screen_ref=$3 AND rr.run_spec->>'agent_id'=$4
                 AND r.id=rr.routine_id AND r.in_flight_run_id=rr.id AND r.status='paused' AND r.pause_reason='screen'
                 AND rr.status='paused' AND rr.screen_state=$5 AND rr.screen_expires_at>t.now
                 AND (r.expires_at IS NULL OR r.expires_at>t.now)
             RETURNING rr.screen_expires_at,t.now"
        ).bind(&wait.run_id).bind(wait.generation).bind(wait.handoff_ref).bind(agent)
            .bind(before).bind(after).fetch_optional(&mut *tx).await?;
        if change.is_some() && done {
            sqlx::query("SELECT pg_notify('adk_routine_due','')")
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        change
            .map(|(expires, observed)| Ok((expires, started + (expires - observed).to_std()?)))
            .transpose()
    }

    pub(super) async fn resume_screen(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        run: &str,
        placed_agent: &Option<String>,
        placed_mode: &Option<String>,
    ) -> Result<Option<ClaimedRoutineRun>> {
        let Some(owner) = lock_owner(tx, run, true).await? else {
            return Ok(None);
        };
        let recovered: Option<ScreenClaim> = sqlx::query_as(
            "SELECT rr.screen_generation, rr.screen_checkpoint, rr.screen_quiet_until, false AS absolute,
                 COALESCE(rr.run_spec->>'source'='hook',false) AS hook, r.schedule, r.next_due_at, rr.started_at, clock_timestamp() AS observed
                 FROM routine_runs rr
             JOIN routines r ON r.id=rr.routine_id AND r.in_flight_run_id=rr.id
             WHERE rr.id=$1 AND rr.screen_state='ready' AND r.status='paused' AND r.pause_reason='screen'
                 AND rr.run_spec->>'agent_id' IS NOT DISTINCT FROM $2 AND rr.run_spec->>'execution_mode' IS NOT DISTINCT FROM $3
                 AND (r.expires_at IS NULL OR r.expires_at>clock_timestamp())"
        ).bind(run).bind(placed_agent).bind(placed_mode).fetch_optional(&mut **tx).await?;
        let Some(ScreenClaim {
            screen_generation: generation,
            screen_checkpoint: checkpoint,
            screen_quiet_until: quiet,
            schedule,
        }) = recovered
        else {
            return Ok(None);
        };
        let claim: Option<ClaimedRoutineRun> = sqlx::query_as(
            "UPDATE routine_runs rr SET status='running', action=NULL, lease_expires_at=clock_timestamp()+($2::bigint * interval '1 second'),
                 screen_state=NULL, screen_expires_at=NULL, screen_ref=NULL, screen_checkpoint=NULL, screen_quiet_until=NULL,
                 updated_at=clock_timestamp()
             FROM routines r WHERE rr.id=$1 AND r.id=rr.routine_id AND r.in_flight_run_id=rr.id
                 AND rr.screen_state='ready' AND rr.screen_generation=$3 AND (r.expires_at IS NULL OR r.expires_at>clock_timestamp())
             RETURNING rr.id AS run_id, rr.routine_id, rr.run_spec->>'agent_id' AS agent_id,
                 r.fallback_agent_id, r.max_retries, COALESCE(r.script_ref,'') AS script_ref, r.name, r.execution_strategy,
                 NULL::jsonb AS checkpoint, rr.run_spec->>'discord_thread_id' AS discord_thread_id,
                 r.timeout_secs, rr.lease_expires_at, rr.screen_generation"
        ).bind(run).bind(RUN_LEASE_SECS).bind(generation).fetch_optional(&mut **tx).await?;
        let Some(mut claim) = claim else {
            return Ok(None);
        };
        claim.checkpoint = match quiet {
            Some(until) => Some(with_quiet_until(checkpoint, until)),
            None => checkpoint,
        };
        sqlx::query_scalar::<_, String>(
            "UPDATE routines SET status='enabled', pause_reason=NULL, next_due_at=$3, updated_at=clock_timestamp()
             WHERE id=$1 AND in_flight_run_id=$2 AND status='paused' AND pause_reason='screen' RETURNING id"
        ).bind(owner).bind(run).bind(schedule.next_due(&self.default_timezone,false)?).fetch_one(&mut **tx).await?;
        Ok(Some(claim))
    }

    pub async fn expire_screen_waits(&self) -> Result<u64> {
        let clock = crate::services::routines::check_window::clock_override();
        let due: Vec<String> = sqlx::query_scalar(
            "SELECT rr.id FROM routine_runs rr JOIN routines r ON rr.routine_id=r.id AND r.in_flight_run_id=rr.id
             WHERE rr.screen_state IS NOT NULL AND (r.expires_at<=COALESCE($1,clock_timestamp()) OR
                 (rr.screen_state IN ('waiting','linked') AND rr.screen_expires_at<=COALESCE($1,clock_timestamp())))
             ORDER BY rr.screen_expires_at, rr.id"
        ).bind(clock).fetch_all(self.pool()).await?;
        let mut expired = 0;
        for run in due {
            let mut tx = self.pool.begin().await?;
            let Some(owner) = lock_owner(&mut tx, &run, true).await? else {
                continue;
            };
            let row: Option<ScreenSchedule> = sqlx::query_as(
                "WITH t AS MATERIALIZED (SELECT COALESCE($2,clock_timestamp()) AS now)
                 UPDATE routine_runs rr SET status='skipped', action='skip', finished_at=t.now, updated_at=t.now,
                    screen_state=NULL, screen_ref=NULL, screen_expires_at=NULL, screen_checkpoint=NULL, screen_quiet_until=NULL,
                    result_json=jsonb_build_object('reason','screen_expired'::text)
                 FROM routines r,t WHERE rr.id=$1 AND rr.routine_id=r.id AND r.in_flight_run_id=rr.id
                    AND r.status='paused' AND r.pause_reason='screen' AND rr.screen_state IS NOT NULL
                    AND (r.expires_at<=t.now OR (rr.screen_state IN ('waiting','linked') AND rr.screen_expires_at<=t.now))
                 RETURNING COALESCE(r.expires_at<=t.now,false) AS absolute, COALESCE(rr.run_spec->>'source'='hook',false) AS hook,
                    r.schedule, r.next_due_at, rr.started_at, t.now AS observed"
            ).bind(&run).bind(clock).fetch_optional(&mut *tx).await?;
            let Some(schedule) = row else { continue };
            let absolute = schedule.absolute;
            let due = schedule.next_due(&self.default_timezone, true)?;
            sqlx::query_scalar::<_, String>(
                "UPDATE routines SET in_flight_run_id=NULL, status=CASE WHEN $3 THEN 'paused' ELSE 'enabled' END,
                 pause_reason=CASE WHEN $3 THEN 'expired' END, next_due_at=$4, last_result='screen_expired', updated_at=clock_timestamp()
                 WHERE id=$1 AND in_flight_run_id=$2 AND status='paused' AND pause_reason='screen' RETURNING id"
            ).bind(owner).bind(&run).bind(absolute).bind(due).fetch_one(&mut *tx).await?;
            tx.commit().await?;
            expired += 1;
        }
        Ok(expired)
    }
}

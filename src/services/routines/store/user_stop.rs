use super::*;

pub use crate::domain::human_input::UserStopped;

#[derive(Default)]
pub enum RunRequest {
    #[default]
    Automatic,
    Direct,
    Card(DateTime<Utc>),
    Message(DateTime<Utc>),
}

impl RoutineStore {
    pub async fn stopped_input(
        pool: &PgPool,
        timezone: &str,
        origin: &str,
        user: impl std::fmt::Display,
    ) -> Result<Option<DateTime<Utc>>> {
        let Some((id, run)) = origin.strip_prefix("routine:").and_then(|s| {
            s.rsplit_once(":run:")
                .map(|(id, run)| (id, Some(run)))
                .or_else(|| {
                    let (id, seq) = s.rsplit_once(":seq:")?;
                    seq.parse::<u64>().ok().map(|_| (id, None))
                })
        }) else {
            return Ok(None);
        };
        let mut tx = pool.begin().await?;
        let target: Option<String> = sqlx::query_scalar(
            "SELECT rr.id FROM routine_runs rr JOIN routines r ON r.id=rr.routine_id
             WHERE r.id=$1 AND (rr.id=$2 OR ($2::text IS NULL AND rr.run_spec->>'input_origin'=$3))
             AND rr.status IN ('running','succeeded') AND r.status='enabled' AND rr.action='agent'
             AND NOT r.one_shot AND (r.schedule IS NOT NULL OR r.runner #>> '{$adk,hook,tokenSha256}' IS NOT NULL)
             AND (r.expires_at IS NULL OR r.expires_at>clock_timestamp()) ORDER BY rr.started_at DESC LIMIT 1 FOR UPDATE OF rr,r",
        )
        .bind(id)
        .bind(run)
        .bind(origin)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(run) = target else {
            return Ok(None);
        };
        let stopped: Option<DateTime<Utc>> = sqlx::query_scalar(
            "UPDATE routine_runs SET result_json=COALESCE(result_json,'{}'::jsonb)
              || jsonb_build_object('user_stopped_at',clock_timestamp())
             WHERE id=$1 AND routine_id=$2 AND action='agent' AND status IN ('succeeded','running')
               AND NOT COALESCE(result_json ? 'user_stopped_at',false)
             RETURNING (result_json->>'user_stopped_at')::timestamptz",
        )
        .bind(&run)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(stopped) = stopped else {
            return Ok(None);
        };
        let until = stopped + chrono::Duration::hours(24);
        Self::respect_rest(&mut tx, id, timezone).await?;
        tx.commit().await?;
        tracing::info!(%id,%run,%user,%until,"user stopped a routine input");
        Ok(Some(until))
    }

    pub(super) async fn respect_rest(
        tx: &mut Transaction<'_, Postgres>,
        id: &str,
        timezone: &str,
    ) -> Result<()> {
        type ScheduleRow = (String, Option<DateTime<Utc>>, Option<DateTime<Utc>>);
        let target: Option<ScheduleRow> = sqlx::query_as(concat!(
            "SELECT r.schedule,r.next_due_at,",
            rest_until!(),
            " FROM routines r WHERE r.id=$1 AND r.schedule IS NOT NULL"
        ))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some((schedule, anchor, Some(until))) = target
            && anchor.is_none_or(|at| at < until)
        {
            let due = next_due(
                &schedule,
                timezone,
                Some(anchor.unwrap_or(until - chrono::Duration::hours(24))),
                until - chrono::Duration::microseconds(1),
            )?;
            sqlx::query(
                "UPDATE routines SET next_due_at=$2,updated_at=clock_timestamp() WHERE id=$1",
            )
            .bind(id)
            .bind(due)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }

    pub(super) async fn rest_deadline(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: &str,
    ) -> Result<Option<DateTime<Utc>>> {
        Ok(sqlx::query_scalar(concat!(
            "SELECT ",
            rest_until!(),
            " FROM routines r WHERE r.id=$1"
        ))
        .bind(id)
        .fetch_one(&mut **tx)
        .await?)
    }

    pub async fn restart_watch(&self, id: &str, request: &RunRequest) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let target: Option<String> = sqlx::query_scalar(
            "SELECT id FROM routines WHERE id=$1 AND wake_on_check AND status='enabled'
               AND in_flight_run_id IS NULL AND (expires_at IS NULL OR expires_at>clock_timestamp())
               FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if target.is_none() || !self.admit_request(&mut tx, id, request).await? {
            return Ok(false);
        }
        sqlx::query("UPDATE routines SET next_due_at=clock_timestamp(),updated_at=clock_timestamp() WHERE id=$1")
            .bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(true)
    }

    pub(super) async fn admit_request(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: &str,
        request: &RunRequest,
    ) -> Result<bool> {
        let mut until = self.rest_deadline(tx, id).await?;
        if until.is_none() && !matches!(request, RunRequest::Automatic) {
            until = sqlx::query_scalar::<_, Option<DateTime<Utc>>>(concat!("SELECT ",restart_key!("$1")))
                .bind(id).fetch_one(&mut **tx).await?
                .filter(|key| !matches!(request, RunRequest::Message(at) if *at <= *key - chrono::Duration::hours(24)));
        }
        let Some(until) = until else { return Ok(false) };
        let authorized = match request {
            RunRequest::Card(expected) if *expected != until => return Ok(false),
            RunRequest::Direct | RunRequest::Card(_) => true,
            RunRequest::Message(at) => *at > until - chrono::Duration::hours(24),
            RunRequest::Automatic => false,
        };
        if !authorized {
            return Err(UserStopped(until).into());
        }
        sqlx::query(
            "UPDATE routine_runs SET result_json=result_json || jsonb_build_object('user_released_at',clock_timestamp())
             WHERE routine_id=$1 AND action='agent' AND result_json ? 'user_stopped_at'
               AND NOT result_json ? 'user_released_at'")
            .bind(id).execute(&mut **tx).await?;
        let schedule: Option<String> =
            sqlx::query_scalar("SELECT schedule FROM routines WHERE id=$1")
                .bind(id)
                .fetch_one(&mut **tx)
                .await?;
        if let Some(schedule) = schedule {
            let due = next_due_on(&mut **tx, &schedule, &self.default_timezone, None).await?;
            sqlx::query("UPDATE routines SET next_due_at=$2 WHERE id=$1")
                .bind(id)
                .bind(due)
                .execute(&mut **tx)
                .await?;
        }
        Ok(true)
    }
}

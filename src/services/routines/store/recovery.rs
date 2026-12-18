use super::*;
use crate::services::message_outbox::{OutboxMessage, enqueue_outbox_pg_on_tx};
use crate::services::routines::action::checkpoint;

#[derive(sqlx::FromRow)]
struct ClosingRun {
    routine_id: String,
    schedule: Option<String>,
    next_due_at: Option<DateTime<Utc>>,
    started_at: DateTime<Utc>,
    checkpoint: Option<Value>,
    from_hook: bool,
}

impl RoutineStore {
    pub(super) async fn close_run_guarded(
        &self,
        run_id: &str,
        close: CloseRun<'_>,
        input: Option<OutboxMessage<'_>>,
    ) -> Result<bool> {
        let agent_completion = close
            .result_json
            .as_ref()
            .filter(|_| close.action == Some("agent") && close.run_status == "succeeded");
        let (mut checkpoint, mut quiet_until) =
            checkpoint::settled_checkpoint(close.checkpoint, agent_completion);
        let checkpoint_size_error = match checkpoint.as_ref() {
            Some(checkpoint) => checkpoint_size_error(checkpoint, self.max_checkpoint_bytes)?,
            None => None,
        };
        let mut result_json = close.result_json;
        if let Some(message) = checkpoint_size_error.as_deref() {
            result_json = Some(json!({
                "status": "failed",
                "error": message,
                "checkpoint_rejected": true,
                "max_checkpoint_bytes": self.max_checkpoint_bytes,
            }));
            checkpoint = None;
            quiet_until = None;
        }
        let run_status = if checkpoint_size_error.is_some() {
            "failed"
        } else {
            close.run_status
        };
        let error = checkpoint_size_error.as_deref().or(close.error);
        let last_result = checkpoint_size_error.as_deref().or(close.last_result);

        let mut tx = self.pool.begin().await?;

        let target: Option<ClosingRun> = sqlx::query_as(
            r#"
            SELECT r.id AS routine_id, r.schedule, r.next_due_at, rr.started_at,
                   r.checkpoint,
                   COALESCE(rr.run_spec->>'source' = 'hook', FALSE) AS from_hook
            FROM routine_runs rr
            JOIN routines r ON r.id = rr.routine_id
            WHERE rr.id = $1
              AND rr.status = 'running'
              AND r.in_flight_run_id = rr.id
              AND (NOT $2 OR (rr.action = 'agent' AND rr.lease_expires_at > NOW()))
            FOR UPDATE OF rr, r
            "#,
        )
        .bind(run_id)
        .bind(input.is_some())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| anyhow!("close run {run_id}: lock running run: {e}"))?;

        let Some(ClosingRun {
            routine_id,
            schedule,
            next_due_at: current_next_due_at,
            started_at,
            checkpoint: previous_checkpoint,
            from_hook,
        }) = target
        else {
            tx.commit().await?;
            return Ok(false);
        };
        let scheduled_next_due_at = if from_hook {
            None
        } else if close.next_due_at.should_update() {
            close.next_due_at.value()
        } else if let Some(schedule) = schedule.as_deref() {
            match current_next_due_at {
                Some(anchor) if anchor <= started_at => Some(
                    Self::next_due_from_schedule_anchor_tx(
                        &mut tx,
                        schedule,
                        &self.default_timezone,
                        anchor,
                    )
                    .await?,
                ),
                Some(_) => None,
                None => Some(
                    Self::next_due_from_schedule_tx(&mut tx, schedule, &self.default_timezone)
                        .await?,
                ),
            }
        } else {
            None
        };
        let should_update_next_due_at =
            !from_hook && (close.next_due_at.should_update() || scheduled_next_due_at.is_some());
        let checkpoint =
            checkpoint::preserve_quiet_until(checkpoint, quiet_until, previous_checkpoint);

        let routine_updated = sqlx::query(
            r#"
            UPDATE routines
            SET in_flight_run_id = NULL,
                status = CASE WHEN $5 THEN 'paused' ELSE status END,
                next_due_at = CASE WHEN $7 THEN $2 ELSE next_due_at END,
                checkpoint = COALESCE($3, checkpoint),
                last_result = $4,
                pause_reason = CASE WHEN $5 THEN $8 ELSE pause_reason END,
                updated_at = NOW()
            WHERE id = $1
              AND in_flight_run_id = $6
            "#,
        )
        .bind(&routine_id)
        .bind(scheduled_next_due_at)
        .bind(&checkpoint)
        .bind(last_result)
        .bind(close.pause_routine)
        .bind(run_id)
        .bind(should_update_next_due_at)
        .bind(close.pause_reason)
        .execute(&mut *tx)
        .await
        .map_err(|e| anyhow!("close run {run_id}: update routine {routine_id}: {e}"))?;

        if routine_updated.rows_affected() != 1 {
            tx.commit().await?;
            return Ok(false);
        }

        let run_updated = sqlx::query(
            r#"
            UPDATE routine_runs
            SET status = $2,
                action = $3,
                result_json = $4,
                error = $5,
                attempts = CASE
                    WHEN $3 = 'agent' THEN COALESCE(attempts, '[]'::jsonb) || jsonb_build_array(
                        jsonb_build_object(
                            'event', 'closed',
                            'agent_id', COALESCE($4::jsonb ->> 'agent_id', $4::jsonb ->> 'failed_agent_id'),
                            'kind', COALESCE($4::jsonb ->> 'attempt_kind', 'primary'),
                            'outcome', $2::text,
                            'error', $5::text,
                            'at', NOW()
                        )
                    )
                    ELSE attempts
                END,
                finished_at = NOW(),
                lease_expires_at = NULL,
                next_retry_at = NULL,
                updated_at = NOW()
            WHERE id = $1
              AND status = 'running'
            "#,
        )
        .bind(run_id)
        .bind(run_status)
        .bind(close.action)
        .bind(&result_json)
        .bind(error)
        .execute(&mut *tx)
        .await
        .map_err(|e| anyhow!("close run {run_id}: update run: {e}"))?;

        if run_updated.rows_affected() != 1 {
            return Err(anyhow!("close run {run_id}: running run guard lost row"));
        }
        if run_status == "succeeded"
            && let Some(input) = input
        {
            enqueue_outbox_pg_on_tx(&mut tx, input).await?;
        }
        tx.commit().await?;
        Ok(true)
    }
}

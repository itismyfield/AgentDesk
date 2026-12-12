//! Expired owner runs keep their database claim until the exact owner acknowledges settlement.
use super::*;
use crate::services::routines::action::checkpoint;

#[derive(sqlx::FromRow)]
struct ClosingRun {
    routine_id: String,
    schedule: Option<String>,
    next_due_at: Option<DateTime<Utc>>,
    started_at: DateTime<Utc>,
    result_json: Option<Value>,
    checkpoint: Option<Value>,
    from_hook: bool,
}

#[derive(sqlx::FromRow)]
pub(in crate::services::routines) struct RecoveringOwnerRun {
    pub(super) run_id: String,
    pub(super) turn_id: String,
    pub(super) owner_input: Value,
    pub(in crate::services::routines) owner_confirmed: bool,
}

impl RecoveringOwnerRun {
    pub(in crate::services::routines) fn identity(&self) -> (&str, &str) {
        (&self.run_id, &self.turn_id)
    }

    pub(in crate::services::routines) fn owner_input(&self) -> &Value {
        &self.owner_input
    }
}

impl RoutineStore {
    pub(super) async fn close_run_guarded(
        &self,
        run_id: &str,
        close: CloseRun<'_>,
        owner: Option<(&str, &Value)>,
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
            SELECT r.id AS routine_id, r.schedule, r.next_due_at, rr.started_at, rr.result_json,
                   r.checkpoint,
                   COALESCE(rr.run_spec->>'source' = 'hook', FALSE) AS from_hook
            FROM routine_runs rr
            JOIN routines r ON r.id = rr.routine_id
            WHERE rr.id = $1
              AND rr.status = 'running'
              AND rr.result_json->>'owner_recovering' IS DISTINCT FROM 'true'
              AND ($2::text IS NULL OR (rr.turn_id = $2 AND rr.result_json->'owner_input' = $3))
            FOR UPDATE OF rr, r
            "#,
        )
        .bind(run_id)
        .bind(owner.map(|(turn, _)| turn))
        .bind(owner.map(|(_, intent)| intent))
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| anyhow!("close run {run_id}: lock running run: {e}"))?;

        let Some(ClosingRun {
            routine_id,
            schedule,
            next_due_at: current_next_due_at,
            started_at,
            result_json: current_result_json,
            checkpoint: previous_checkpoint,
            from_hook,
        }) = target
        else {
            tx.commit().await?;
            return Ok(false);
        };
        let mut confirmed_turn = None;
        if let Some(intent) = current_result_json
            .as_ref()
            .filter(|v| v["status"] == "start_pending")
            && let Some(result) = result_json.as_mut()
            && result["run_id"] == run_id
            && result["turn_id"] == intent["turn_id"]
        {
            match result["status"].as_str() {
                Some("completed" | "provider_error" | "turn_failed") => {
                    confirmed_turn = intent["turn_id"].as_str()
                }
                Some("consumed" | "failed_to_start") => {}
                _ => result["status"] = json!("completion_unconfirmed"),
            }
        }
        result_json = preserve_fresh_context_evidence(result_json, current_result_json.as_ref());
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
            checkpoint::preserve_engine_state(checkpoint, quiet_until, previous_checkpoint);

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
                            'outcome', $2,
                            'error', $5,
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
        if let Some(turn) = confirmed_turn {
            Self::apply_conditional(&mut tx, run_id, Some(turn), None).await?;
        }
        if run_status == "failed" {
            Self::reserve_headless_failure_event(&mut tx, &routine_id, run_id, close.pause_routine)
                .await?;
        }

        tx.commit().await?;
        Ok(true)
    }

    pub(in crate::services::routines) async fn begin_owner_recovery(
        &self,
    ) -> Result<Vec<RecoveringOwnerRun>> {
        Ok(sqlx::query_as(
            "WITH expired AS (
                SELECT id FROM routine_runs
                WHERE status = 'running' AND action = 'agent' AND turn_id IS NOT NULL
                  AND run_spec->>'retry_after_start' = 'false'
                  AND jsonb_typeof(result_json->'owner_input') = 'object'
                  AND (result_json->>'owner_recovering' = 'true' OR lease_expires_at < NOW())
                FOR UPDATE SKIP LOCKED
             )
             UPDATE routine_runs rr
             SET result_json = jsonb_set(rr.result_json, '{owner_recovering}', 'true'),
                 updated_at = NOW()
             FROM expired WHERE rr.id = expired.id
             RETURNING rr.id AS run_id, rr.turn_id, rr.result_json->'owner_input' AS owner_input,
                       COALESCE(rr.result_json->>'status' IN ('accepted', 'started'), FALSE)
                           AS owner_confirmed",
        )
        .fetch_all(&*self.pool)
        .await?)
    }

    pub(in crate::services::routines) async fn finish_owner_recovery(
        &self,
        run: RecoveringOwnerRun,
        (status, error): (&str, &str),
        submitted: bool,
    ) -> Result<Option<RecoveredRoutineRun>> {
        let mut tx = self.pool.begin().await?;
        let recovered = sqlx::query_as(
            "WITH exact AS (
                SELECT rr.id FROM routine_runs rr JOIN routines r ON r.id = rr.routine_id
                WHERE rr.id = $1 AND rr.turn_id = $2 AND rr.status = 'running'
                  AND r.in_flight_run_id = rr.id
                  AND rr.result_json->>'owner_recovering' = 'true'
                  AND rr.result_json->'owner_input' = $3
                FOR UPDATE OF rr, r
             ), closed AS (
                UPDATE routine_runs rr
                SET status = CASE WHEN $4::text = 'failed_to_start' THEN 'failed' ELSE 'interrupted' END,
                    error = $5, finished_at = NOW(),
                    updated_at = NOW(), lease_expires_at = NULL,
                    result_json = (rr.result_json - 'owner_recovering')
                        || jsonb_build_object('status', $4::text, 'error', $5::text)
                FROM exact WHERE rr.id = exact.id
                RETURNING rr.id, rr.routine_id, rr.run_spec
             ), cleared AS (
                UPDATE routines r SET in_flight_run_id = NULL, updated_at = NOW()
                FROM closed WHERE r.id = closed.routine_id AND r.in_flight_run_id = closed.id
                RETURNING r.id, r.script_ref, r.name
             )
             SELECT closed.id AS run_id, cleared.id AS routine_id, cleared.script_ref, cleared.name,
                    closed.run_spec->>'agent_id' AS agent_id,
                    closed.run_spec->>'discord_thread_id' AS discord_thread_id,
                    closed.run_spec->>'execution_strategy' AS execution_strategy,
                    NULL::text AS owned_tmux_session
             FROM closed JOIN cleared ON cleared.id = closed.routine_id",
        )
        .bind(&run.run_id)
        .bind(&run.turn_id)
        .bind(run.owner_input)
        .bind(status)
        .bind(error)
        .fetch_optional(&mut *tx)
        .await?;
        if submitted && recovered.is_some() {
            Self::apply_conditional(&mut tx, &run.run_id, Some(&run.turn_id), None).await?;
        }
        tx.commit().await?;
        Ok(recovered)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn record_late_owner_completions_for_test(&self) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        Self::record_late_completions(&mut tx).await?;
        Ok(tx.commit().await?)
    }

    /// Late evidence annotates the exact closed run without changing its terminal outcome.
    pub(super) async fn record_late_completions(tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        let receipts: Vec<(String, String)> = sqlx::query_as(
            "WITH evidence AS (
                SELECT rr.id, observed.created_at, observed.kind
                FROM routine_runs rr
                CROSS JOIN LATERAL (
                    SELECT created_at, 'transcript' AS kind
                    FROM session_transcripts
                    WHERE turn_id = rr.turn_id AND created_at >= rr.started_at
                      AND BTRIM(assistant_message) <> ''
                    UNION ALL
                    SELECT created_at, 'empty_response' AS kind
                    FROM agent_quality_event
                    WHERE correlation_id = rr.turn_id AND source_event_id = rr.turn_id
                      AND created_at >= rr.started_at AND event_type = 'turn_error'
                      AND payload #>> '{details,outcome}' = 'empty_response'
                    ORDER BY created_at ASC, kind DESC
                    LIMIT 1
                ) observed
                WHERE rr.status IN ('failed', 'interrupted')
                  AND rr.result_json->>'status' = 'completion_unconfirmed'
                  AND ((rr.result_json#>>'{owner_input,context,run_id}' = rr.id
                    AND rr.result_json#>>'{owner_input,context,turn_id}' = rr.turn_id)
                    OR (rr.result_json->'owner_input' IS NULL AND rr.result_json->>'run_id' = rr.id
                        AND rr.result_json->>'turn_id' = rr.turn_id))
                  AND NOT (rr.result_json ? 'late_completion')
             )
             UPDATE routine_runs rr SET result_json = jsonb_set(
                rr.result_json, '{late_completion}',
                jsonb_build_object('observed_at', evidence.created_at, 'kind', evidence.kind)
             ), updated_at = NOW()
             FROM evidence WHERE rr.id = evidence.id AND NOT (rr.result_json ? 'late_completion')
             RETURNING rr.id, rr.turn_id",
        )
        .fetch_all(&mut **tx)
        .await?;
        for (run_id, turn_id) in receipts {
            Self::apply_conditional(tx, &run_id, Some(&turn_id), None).await?;
        }
        Ok(())
    }

    pub(in crate::services::routines) async fn close_owner_delivery(
        &self,
        run: &RunningAgentRoutineRun,
        owner: &Value,
        (error, result, pause): (&str, Value, bool),
    ) -> Result<bool> {
        let Some(turn) = run.turn_id.as_deref() else {
            return Ok(false);
        };
        self.close_run_guarded(
            &run.run_id,
            CloseRun {
                run_status: "failed",
                action: Some("agent"),
                result_json: Some(result),
                error: Some(error),
                checkpoint: None,
                last_result: Some(error),
                next_due_at: NextDueAtUpdate::Preserve,
                pause_routine: pause,
                pause_reason: terminal_failure_pause_reason(pause),
            },
            Some((turn, owner)),
        )
        .await
    }
}

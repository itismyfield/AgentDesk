use super::*;
use crate::db::decisions::requests;
use crate::services::routines::action::checkpoint;

const START_RETRY_SECS: [i64; 3] = [30, 60, 120];

#[derive(sqlx::FromRow)]
struct ClosingRun {
    routine_id: String,
    schedule: Option<String>,
    next_due_at: Option<DateTime<Utc>>,
    started_at: DateTime<Utc>,
    checkpoint: Option<Value>,
    from_hook: bool,
    pause_reason: Option<String>,
    one_shot: bool,
    current_one_shot: bool,
    scheduled_start: bool,
    retry_count: i32,
    occurrence: Option<DateTime<Utc>>,
    expires_at: Option<DateTime<Utc>>,
    observed: DateTime<Utc>,
    expired: bool,
}

impl RoutineStore {
    pub(super) async fn close_run_guarded(
        &self,
        run_id: &str,
        mut close: CloseRun<'_>,
        expected_claim: Option<bool>,
        only_if_expired: bool,
    ) -> Result<CloseOutcome> {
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
            WITH locked AS (SELECT r.id AS routine_id, r.schedule, r.next_due_at, rr.started_at,
                   r.checkpoint, r.expires_at, r.pause_reason, r.one_shot AS current_one_shot,
                   COALESCE(rr.run_spec->>'scheduled_start' = 'true', FALSE) AS scheduled_start,
                   rr.retry_count,
                   CASE WHEN rr.retry_count > 0 THEN to_timestamp((rr.run_spec->>'scheduled_for')::double precision) END AS occurrence,
                   COALESCE(rr.run_spec->>'one_shot' = 'true', FALSE) AS one_shot,
                   COALESCE(rr.run_spec->>'source' = 'hook', FALSE) AS from_hook
            FROM routine_runs rr
            JOIN routines r ON r.id = rr.routine_id
            WHERE rr.id = $1
              AND rr.status = 'running'
              AND r.in_flight_run_id = rr.id
              AND ($2::boolean IS NULL OR (rr.lease_expires_at > clock_timestamp()
                   AND CASE WHEN $2 THEN rr.action = 'agent' ELSE rr.action IS NULL END))
            FOR UPDATE OF rr, r)
            SELECT locked.*, clock_timestamp() AS observed, COALESCE(expires_at <= clock_timestamp(), FALSE) AS expired FROM locked
            "#,
        )
        .bind(run_id)
        .bind(expected_claim)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| anyhow!("close run {run_id}: lock running run: {e}"))?;

        let Some(run) = target else {
            tx.commit().await?;
            return Ok(CloseOutcome::Unchanged);
        };
        if only_if_expired && !run.expired {
            return Ok(CloseOutcome::Unchanged);
        }
        let accepting_input = expected_claim == Some(true) && run_status == "succeeded";
        let expired = run.expired && !accepting_input;
        let asked = match close.decision {
            Some(new) if !expired && run_status == "paused" => {
                let asked = requests::create_on_tx(&mut tx, new).await?;
                Some(asked.ok_or_else(|| anyhow!("routine run {run_id} asked twice"))?)
            }
            _ => None,
        };
        let terminal = if expired {
            if let Some(result) = result_json
                .as_mut()
                .filter(|v| v.get("prompt_post").is_some())
            {
                result["reason"] = json!("expired");
            } else {
                result_json = Some(json!({"reason": "expired"}));
            }
            Some("expired")
        } else if run.one_shot && accepting_input {
            Some("completed")
        } else {
            None
        };
        let due_started = run.next_due_at.is_some_and(|due| due <= run.started_at);
        let start_failed = close.retry_start
            && terminal.is_none()
            && run.scheduled_start
            && !run.from_hook
            && due_started;
        let anchor = run.occurrence.or(run.next_due_at);
        let mut retry_at = None;
        let mut start_due = None;
        if start_failed {
            let regular = match run.schedule.as_deref() {
                Some(schedule) => Some(next_due(
                    schedule,
                    &self.default_timezone,
                    anchor,
                    run.observed,
                )?),
                None => None,
            };
            retry_at = usize::try_from(run.retry_count)
                .ok()
                .and_then(|count| START_RETRY_SECS.get(count))
                .map(|secs| run.observed + chrono::Duration::seconds(*secs))
                .filter(|at| {
                    regular.is_none_or(|due| *at < due)
                        && run.expires_at.is_none_or(|end| *at < end)
                });
            close.preserve_due = false;
            close.consume_failed_due = retry_at.is_none();
            start_due = retry_at.or(regular);
        }
        if close.retry_start && (start_due.is_some() || close.preserve_due) {
            close.pause_routine = false;
            close.pause_reason = None;
            close.next_due_at = None;
        }
        let scheduled_next_due_at = if run.from_hook || terminal.is_some() || close.preserve_due {
            None
        } else if start_due.is_some() {
            start_due
        } else if let Some(next_due_at) = close.next_due_at {
            next_due_at
        } else if let Some(schedule) = run.schedule.as_deref()
            && run.next_due_at.is_none_or(|due| due <= run.started_at)
        {
            let due = next_due_on(&mut *tx, schedule, &self.default_timezone, anchor);
            Some(due.await?)
        } else {
            None
        };
        let answered_once = run.schedule.is_none()
            && !run.from_hook
            && run_status != "failed"
            && decision_wait::decision_answer(&mut *tx, run_id)
                .await?
                .is_some();
        let consumed_due = run.scheduled_start
            && (close.consume_failed_due || (run_status == "succeeded" && !run.current_one_shot))
            && run.schedule.is_none()
            && due_started
            && close.next_due_at.is_none();
        let keep_manual = run.pause_reason.as_deref() == Some(PAUSE_REASON_MANUAL)
            && (close.consume_failed_due || close.pause_reason == Some(PAUSE_REASON_FAILURE));
        let should_update_next_due_at = terminal.is_some()
            || answered_once
            || retry_at.is_some()
            || (!keep_manual
                && !run.from_hook
                && (consumed_due
                    || close.next_due_at.is_some()
                    || scheduled_next_due_at.is_some()));
        let checkpoint = if expired {
            None
        } else {
            checkpoint::preserve_quiet_until(checkpoint, quiet_until, run.checkpoint)
        };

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
        .bind(&run.routine_id)
        .bind(scheduled_next_due_at)
        .bind(&checkpoint)
        .bind(if expired {
            Some("expired")
        } else {
            last_result
        })
        .bind(terminal.is_some() || (close.pause_routine && !keep_manual))
        .bind(run_id)
        .bind(should_update_next_due_at)
        .bind(
            terminal
                .or(asked.map(|_| PAUSE_REASON_DECISION))
                .or(close.pause_reason),
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| anyhow!("close run {run_id}: update routine {}: {e}", run.routine_id))?;

        if routine_updated.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(CloseOutcome::Unchanged);
        }

        if close.next_due_at.is_some() && should_update_next_due_at && terminal.is_none() {
            Self::respect_rest(&mut tx, &run.routine_id, &self.default_timezone).await?;
        }
        let run_updated = sqlx::query(
            r#"
            UPDATE routine_runs
            SET status = $2,
                action = $3,
                turn_id = COALESCE($6::text, turn_id),
                result_json = CASE WHEN result_json ? 'user_stopped_at'
                    THEN COALESCE($4::jsonb,'{}'::jsonb) || result_json ELSE $4 END,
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
                next_retry_at = $8,
                decision_request_id = $7,
                updated_at = NOW()
            WHERE id = $1
              AND status = 'running'
            "#,
        )
        .bind(run_id)
        .bind(if expired { "skipped" } else { run_status })
        .bind(if expired { Some("skip") } else { close.action })
        .bind(&result_json)
        .bind(if expired { None } else { error })
        .bind(result_json.as_ref().filter(|_| accepting_input).and_then(|result| result["turn_id"].as_str()))
        .bind(asked)
        .bind(retry_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| anyhow!("close run {run_id}: update run: {e}"))?;

        if run_updated.rows_affected() != 1 {
            return Err(anyhow!("close run {run_id}: running run guard lost row"));
        }
        tx.commit().await?;
        Ok(if expired {
            CloseOutcome::Expired
        } else {
            CloseOutcome::Closed
        })
    }

    pub async fn expire_inactive_routines(&self) -> Result<u64> {
        Ok(sqlx::query(
            "UPDATE routines SET status = 'paused', pause_reason = 'expired',
             last_result = 'expired', next_due_at = NULL, updated_at = NOW()
             WHERE in_flight_run_id IS NULL AND status IN ('enabled', 'paused')
               AND COALESCE(pause_reason, '') NOT IN ('expired', 'completed')
               AND expires_at <= clock_timestamp()",
        )
        .execute(self.pool())
        .await?
        .rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_postgres_db::TestPostgresDb;

    #[tokio::test(flavor = "current_thread")]
    async fn expiring_routine_keeps_a_live_claim_but_cannot_accept_late_input_pg() {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
            Arc::new(pool.clone()),
            "UTC",
            4096,
        );
        let routine = |name: &str| NewRoutine {
            description: None,
            is_test: false,
            agent_id: None,
            fallback_agent_id: None,
            max_retries: None,
            script_ref: Some(format!("{name}.js")),
            name: name.into(),
            status: None,
            execution_strategy: "fresh".into(),
            post_prompt: None,
            source_message_url: None,
            schedule: Some("@every 60s".into()),
            next_due_at: Some(Utc::now() - chrono::Duration::minutes(1)),
            checkpoint: None,
            discord_thread_id: None,
            timeout_secs: None,
        };
        let live = routine("late");
        let live = store.attach_routine(live).await.unwrap();
        let claim = store.claim_run_now(&live.id).await.unwrap().unwrap();
        assert!(store.claim_agent_input(&claim.run_id).await.unwrap());
        sqlx::query("UPDATE routines SET expires_at = clock_timestamp() WHERE id = $1")
            .bind(&live.id)
            .execute(&pool)
            .await
            .unwrap();
        let never_started = store.attach_routine(routine("old")).await.unwrap();
        sqlx::query("UPDATE routines SET expires_at = clock_timestamp() WHERE id = $1")
            .bind(&never_started.id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            store
                .claim_run_now(&never_started.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(store.claim_due_runs(5).await.unwrap().is_empty());
        assert_eq!(store.expire_inactive_routines().await.unwrap(), 1);
        let waiting = store.get_routine(&live.id).await.unwrap().unwrap();
        assert_eq!(
            waiting.in_flight_run_id.as_deref(),
            Some(claim.run_id.as_str())
        );
        assert!(!store.input_admission_live(&claim.run_id).await.unwrap());
        assert!(matches!(
            store
                .fail_claimed_run(
                    &claim.run_id,
                    "expired before admission",
                    None,
                    false,
                    Some(true),
                    None,
                )
                .await
                .unwrap(),
            CloseOutcome::Expired
        ));
        let final_row = store.get_routine(&live.id).await.unwrap().unwrap();
        assert_eq!(final_row.pause_reason.as_deref(), Some("expired"));
        assert_eq!(final_row.next_due_at, None);
        assert_eq!(final_row.checkpoint, None);
        assert!(
            !store
                .resume_routine(&live.id, None, Default::default())
                .await
                .unwrap()
        );
        let runs = store.list_runs(&live.id, 5).await.unwrap();
        assert_eq!(runs[0].status, "skipped");
        assert_eq!(runs[0].result_json.as_ref().unwrap()["reason"], "expired");
        let admitted = store.attach_routine(routine("accepted")).await.unwrap();
        let admitted_claim = store.claim_run_now(&admitted.id).await.unwrap().unwrap();
        assert!(
            store
                .claim_agent_input(&admitted_claim.run_id)
                .await
                .unwrap()
        );
        assert!(
            store
                .input_admission_live(&admitted_claim.run_id)
                .await
                .unwrap()
        );
        let receipt = json!({
            "reason": "input_enqueued",
            "completion_evidence": "input_enqueued",
            "delivery": "turn_start",
            "start_status": "accepted",
            "turn_id": "accepted-before-expiry",
        });
        sqlx::query("UPDATE routines SET expires_at = clock_timestamp() WHERE id = $1")
            .bind(&admitted.id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            !store
                .input_admission_live(&admitted_claim.run_id)
                .await
                .unwrap()
        );
        assert!(matches!(
            store
                .complete_agent_input(
                    &admitted_claim.run_id,
                    receipt.clone(),
                    Some(json!({"checkpointAfterDelivery": {"cursor": "advanced"}})),
                    None,
                )
                .await
                .unwrap(),
            CloseOutcome::Closed
        ));
        let finalized = store.get_routine(&admitted.id).await.unwrap().unwrap();
        assert!(finalized.in_flight_run_id.is_none());
        assert_eq!(finalized.checkpoint, Some(json!({"cursor": "advanced"})));
        let runs = store.list_runs(&admitted.id, 5).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, admitted_claim.run_id);
        assert_eq!(runs[0].status, "succeeded");
        assert_eq!(runs[0].turn_id.as_deref(), Some("accepted-before-expiry"));
        assert_eq!(runs[0].result_json.as_ref(), Some(&receipt));

        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);

        pool.close().await;
        db.drop().await;
    }
}

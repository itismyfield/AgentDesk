use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{
    CloseOutcome, CloseRun, NewRequest, PAUSE_REASON_FAILURE, PAUSE_REASON_MANUAL, RoutineStore,
};

impl RoutineStore {
    pub async fn finish_run(
        &self,
        run_id: &str,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<&str>,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<bool> {
        self.finish_script_run(
            run_id,
            result_json,
            checkpoint,
            last_result,
            next_due_at,
            false,
        )
        .await
    }

    pub(in crate::services::routines) async fn finish_script_run(
        &self,
        run_id: &str,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<&str>,
        next_due_at: Option<DateTime<Utc>>,
        skipped: bool,
    ) -> Result<bool> {
        let (run_status, action) = if skipped {
            ("skipped", "skip")
        } else {
            ("succeeded", "complete")
        };
        self.close_run(
            run_id,
            CloseRun {
                run_status,
                action: Some(action),
                result_json,
                checkpoint,
                last_result,
                next_due_at: next_due_at.map(Some),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn pause_after_run(
        &self,
        run_id: &str,
        result_json: Option<Value>,
        checkpoint: Option<Value>,
        last_result: Option<&str>,
    ) -> Result<bool> {
        self.pause_run(run_id, (result_json, checkpoint), last_result, None)
            .await
    }

    pub(super) async fn pause_run(
        &self,
        run_id: &str,
        (result_json, checkpoint): (Option<Value>, Option<Value>),
        last_result: Option<&str>,
        decision: Option<&NewRequest<'_>>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "paused",
                action: Some("pause"),
                result_json,
                checkpoint,
                last_result,
                next_due_at: Some(None),
                pause_routine: true,
                pause_reason: Some(PAUSE_REASON_MANUAL),
                decision,
                ..Default::default()
            },
        )
        .await
    }

    pub async fn fail_run(
        &self,
        run_id: &str,
        error: &str,
        result_json: Option<Value>,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<bool> {
        self.close_run(
            run_id,
            CloseRun {
                run_status: "failed",
                result_json,
                error: Some(error),
                last_result: Some(error),
                next_due_at: next_due_at.map(Some),
                ..Default::default()
            },
        )
        .await
    }

    pub(in crate::services::routines) fn validate_agent_input_checkpoint(
        &self,
        checkpoint: Option<&Value>,
    ) -> Result<()> {
        use crate::services::routines::action::checkpoint;
        let checkpoint = checkpoint
            .cloned()
            .map(checkpoint::after_confirmed_delivery);
        let evidence = serde_json::json!({"completion_evidence": "input_enqueued"});
        let (settled, _) = checkpoint::settled_checkpoint(checkpoint, Some(&evidence));
        if let Some(settled) = settled
            && let Some(error) = super::checkpoint_size_error(&settled, self.max_checkpoint_bytes)?
        {
            anyhow::bail!(error);
        }
        Ok(())
    }

    pub(in crate::services::routines) async fn complete_agent_input(
        &self,
        run_id: &str,
        result: Value,
        checkpoint: Option<Value>,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<CloseOutcome> {
        self.close_run_guarded(
            run_id,
            CloseRun {
                run_status: "succeeded",
                action: Some("agent"),
                result_json: Some(result),
                checkpoint: checkpoint
                    .map(crate::services::routines::action::checkpoint::after_confirmed_delivery),
                last_result: Some("input_enqueued"),
                next_due_at: next_due_at.map(Some),
                ..Default::default()
            },
            Some(true),
            false,
        )
        .await
    }

    pub async fn settle_agent_answers(&self) -> Result<u64> {
        let count = sqlx::query_scalar::<_, i64>(
            r#"
            WITH ready AS (
                SELECT rr.id, receipt.turn_id, receipt.terminal_confirmed_at, receipt.answer_retried,
                    CASE WHEN rr.result_json ? 'user_stopped_at' THEN 'cancelled'
                         WHEN receipt.retained_reason IS NOT NULL THEN 'retained'
                         WHEN receipt.terminal_outcome = 'failed' AND receipt.before_start THEN 'prestart_failed'
                         ELSE receipt.terminal_outcome END AS answer_state,
                    NOT (rr.result_json ? 'user_stopped_at')
                        AND (receipt.terminal_outcome IN ('failed', 'retained')
                            OR receipt.retained_reason IS NOT NULL) AS failed
                FROM routine_runs rr
                CROSS JOIN LATERAL (
                    SELECT found.*, COUNT(*) OVER () AS matches
                    FROM (
                        SELECT turn_id, terminal_outcome, terminal_confirmed_at, retained_reason,
                            consumed_origin_ids @> ARRAY[(rr.result_json->'answer_tracking'->>'origin') || '#answer-retry'] AS answer_retried,
                            started_at = terminal_confirmed_at AND finished_at = terminal_confirmed_at
                                AND session_key IS NULL AND duration_ms IS NULL
                                AND output_tokens = 0 AS before_start
                        FROM (
                            SELECT turn_id, terminal_outcome, terminal_confirmed_at, retained_reason,
                                consumed_origin_ids,
                                started_at, finished_at, session_key, duration_ms, output_tokens,
                                channel_id, thread_id, agent_id, provider
                            FROM turns WHERE consumed_origin_ids @> ARRAY[rr.result_json->'answer_tracking'->>'origin']
                            UNION
                            SELECT turn_id, terminal_outcome, terminal_confirmed_at, retained_reason,
                                consumed_origin_ids,
                                started_at, finished_at, session_key, duration_ms, output_tokens,
                                channel_id, thread_id, agent_id, provider
                            FROM turns_archive WHERE consumed_origin_ids @> ARRAY[rr.result_json->'answer_tracking'->>'origin']
                        ) receipts
                        WHERE terminal_confirmed_at IS NOT NULL AND terminal_outcome IS NOT NULL
                            AND provider = rr.result_json->'answer_tracking'->>'provider'
                            AND COALESCE(thread_id, channel_id) = rr.result_json->'answer_tracking'->>'channel'
                            AND channel_id IN (rr.result_json->'answer_tracking'->>'parent',
                                               rr.result_json->'answer_tracking'->>'channel')
                            AND (agent_id IS NULL OR agent_id = rr.result_json->'answer_tracking'->>'agent')
                            AND (rr.result_json->>'start_status' IS DISTINCT FROM 'started'
                                OR turn_id = rr.turn_id)
                            AND (terminal_confirmed_at >= rr.created_at
                                OR turn_id = rr.turn_id
                                OR rr.result_json->>'recovered_run' IS NOT NULL)
                    ) found
                ) receipt
                WHERE rr.status = 'succeeded' AND rr.action = 'agent'
                    AND rr.result_json->>'answer_state' = 'pending'
                    AND NULLIF(rr.result_json->'answer_tracking'->>'origin', '') IS NOT NULL
                    AND NULLIF(rr.result_json->'answer_tracking'->>'agent', '') IS NOT NULL
                    AND receipt.matches = 1
                ORDER BY rr.started_at, rr.id
                LIMIT 64 FOR UPDATE OF rr SKIP LOCKED
            ), settled AS (
                UPDATE routine_runs rr SET
                    turn_id = ready.turn_id,
                    status = CASE WHEN ready.failed THEN 'failed' ELSE rr.status END,
                    error = CASE WHEN ready.failed THEN 'routine_answer_failed' ELSE rr.error END,
                    retry_count = CASE WHEN ready.answer_retried THEN rr.retry_count + 1 ELSE rr.retry_count END,
                    discord_log_status = CASE WHEN ready.failed THEN
                        CASE WHEN EXISTS (SELECT FROM audit_logs a
                            WHERE a.entity_type='routine_card'
                              AND a.entity_id=rr.result_json->'answer_tracking'->>'origin'
                              AND (a.detail->>'post' IN ('posted','done')
                                   OR a.detail->>'message_id' IS NOT NULL
                                   OR (a.detail->>'post'='unknown' AND a.detail->>'post_started_at' IS NOT NULL)))
                            THEN 'skipped' ELSE NULL END
                        ELSE rr.discord_log_status END,
                    discord_log_error = CASE WHEN ready.failed THEN NULL ELSE rr.discord_log_error END,
                    result_json = rr.result_json || jsonb_build_object(
                        'answer_state', ready.answer_state,
                        'answer_turn_id', ready.turn_id,
                        'answer_confirmed_at', ready.terminal_confirmed_at
                    ) || CASE WHEN ready.answer_retried
                        THEN jsonb_build_object('answer_retry_count', 1)
                        ELSE '{}'::jsonb END
                      || CASE WHEN ready.failed
                        THEN jsonb_build_object('reason', 'routine_answer_failed', 'error', 'routine_answer_failed')
                        ELSE '{}'::jsonb END,
                    attempts = (CASE WHEN ready.failed
                        AND rr.attempts->-1->>'event' = 'closed'
                        AND rr.attempts->-1->>'outcome' = 'succeeded'
                        THEN jsonb_set(rr.attempts, ARRAY['-1'], (rr.attempts->-1) ||
                            jsonb_build_object('outcome', 'failed', 'error', 'routine_answer_failed'))
                        ELSE COALESCE(rr.attempts, '[]'::jsonb) END)
                        || CASE WHEN ready.answer_retried THEN jsonb_build_array(jsonb_build_object(
                            'event', 'answer_retry',
                            'agent_id', rr.result_json->'answer_tracking'->>'agent',
                            'kind', 'answer_retry',
                            'outcome', CASE ready.answer_state
                                WHEN 'completed' THEN 'succeeded'
                                WHEN 'cancelled' THEN 'cancelled'
                                ELSE 'failed' END,
                            'error', CASE WHEN ready.failed THEN 'routine_answer_failed' ELSE NULL END,
                            'at', ready.terminal_confirmed_at
                        )) ELSE '[]'::jsonb END,
                    updated_at = NOW()
                FROM ready WHERE rr.id = ready.id
                    AND rr.status = 'succeeded' AND rr.result_json->>'answer_state' = 'pending'
                RETURNING rr.id, rr.routine_id, rr.finished_at, rr.status
            ), latest AS (
                UPDATE routines r SET
                    last_result = 'routine_answer_failed',
                    pause_reason = CASE WHEN r.status = 'paused' AND r.pause_reason = 'completed'
                        THEN 'failure' ELSE r.pause_reason END,
                    updated_at = NOW()
                FROM settled s WHERE s.status = 'failed' AND r.id = s.routine_id
                    AND r.in_flight_run_id IS NULL AND r.last_result = 'input_enqueued'
                    AND r.updated_at = s.finished_at
            )
            SELECT COUNT(*) FROM settled
            "#,
        )
        .fetch_one(self.pool())
        .await?;
        Ok(count as u64)
    }

    pub(in crate::services::routines) async fn expire_run_if_due(
        &self,
        run_id: &str,
    ) -> Result<bool> {
        Ok(self
            .close_run_guarded(
                run_id,
                CloseRun {
                    run_status: "skipped",
                    action: Some("skip"),
                    next_due_at: Some(None),
                    pause_routine: true,
                    ..Default::default()
                },
                Some(false),
                true,
            )
            .await?
            == CloseOutcome::Expired)
    }

    pub(in crate::services::routines) async fn fail_claimed_run(
        &self,
        run_id: &str,
        error: &str,
        result_json: Option<Value>,
        pause: bool,
        claimed_input: Option<bool>,
        retry_thread: Option<bool>,
    ) -> Result<CloseOutcome> {
        self.close_run_guarded(
            run_id,
            CloseRun {
                run_status: "failed",
                preserve_due: retry_thread == Some(true),
                consume_failed_due: retry_thread == Some(false),
                retry_start: claimed_input.is_some() && retry_thread != Some(false),
                action: claimed_input.map(|_| "agent"),
                result_json,
                error: Some(error),
                last_result: Some(error),
                next_due_at: pause.then_some(None),
                pause_routine: pause,
                pause_reason: pause.then_some(PAUSE_REASON_FAILURE),
                ..Default::default()
            },
            Some(claimed_input.unwrap_or(false)),
            false,
        )
        .await
    }
}

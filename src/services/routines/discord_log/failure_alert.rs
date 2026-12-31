use super::*;

pub(crate) const CONSECUTIVE_FAILURES_REASON_CODE: &str = "routine_consecutive_failures";
const CONSECUTIVE_FAILURES_ALERT_TTL_SECS: i64 = 24 * 60 * 60;

pub(super) async fn consecutive_failed_runs(
    pool: &PgPool,
    routine_id: &str,
    run_id: &str,
    limit: i64,
    pre_delivery: bool,
    first_card: bool,
) -> Result<(usize, Option<String>)> {
    let runs: Vec<(String, bool, Option<String>)> = sqlx::query_as(
        r#"
        SELECT rr.id, rr.status = 'failed' AND (NOT $3 OR rr.result_json -> 'delivery' IS NULL)
                      AND ($5 OR lookup_retry OR repeats AND $2 > 2), rr.error
        FROM routine_runs rr JOIN routines r ON r.id = rr.routine_id,
             LATERAL (SELECT COALESCE(rr.result_json -> 'thread_lookup_retry' = 'true'::jsonb, FALSE),
                             r.schedule IS NOT NULL OR r.runner #>> '{$adk,hook,tokenSha256}' IS NOT NULL)
             kind(lookup_retry, repeats)
        WHERE rr.routine_id = $1
          AND rr.status NOT IN ('running', 'interrupted')
          AND (rr.created_at, rr.id) <= (SELECT created_at, id FROM routine_runs WHERE id = $4)
          AND NOT ($5 AND (lookup_retry OR NOT repeats AND rr.id <> $4))
        ORDER BY rr.created_at DESC, rr.id DESC
        LIMIT $2
        "#,
    )
    .bind(routine_id)
    .bind(limit)
    .bind(pre_delivery)
    .bind(run_id)
    .bind(first_card)
    .fetch_all(pool)
    .await
    .map_err(|error| anyhow!("count consecutive failed routine runs {routine_id}: {error}"))?;
    let Some((latest_id, _, latest_error)) = runs.first() else {
        return Ok((0, None));
    };
    if latest_id != run_id {
        return Ok((0, None));
    }
    let streak = runs.iter().take_while(|(_, failed, _)| *failed).count();
    Ok((streak, latest_error.clone()))
}

pub(super) fn failure_message(
    routine: &RoutineRecord,
    summary: &str,
    error: Option<&str>,
) -> String {
    let next = match routine.status.as_str() {
        "paused" => "\n예약 작업이 멈췄어요.",
        "enabled" if routine.next_due_at.is_some() => "\n예약은 켜져 있고 다음 시각에 다시 해요.",
        _ => "",
    };
    let reason = failure_reason(error);
    presentation::attention_message(routine, &format!("{summary}{reason}{next}"))
}

pub fn failure_reason(error: Option<&str>) -> &'static str {
    use super::super::builtin_check::{WEB_OPEN_ERROR, WEB_PRIVATE, WEB_TIMEOUT};
    match error {
        Some(error) if error.starts_with(WEB_OPEN_ERROR) => WEB_OPEN_ERROR,
        Some(WEB_PRIVATE) => WEB_PRIVATE,
        Some(WEB_TIMEOUT) => WEB_TIMEOUT,
        Some(super::super::loader::ROUTINE_TICK_ERROR_PUBLIC_REASON) => {
            "예약 조건을 확인하지 못했어요."
        }
        _ => "예약 실행을 시작하거나 마치지 못했어요.",
    }
}

impl RoutineDiscordLogger {
    pub async fn alert_consecutive_failures(
        &self,
        store: &RoutineStore,
        outcome: &RoutineRunOutcome,
        threshold: u32,
    ) -> RoutineDiscordLogStatus {
        self.post_consecutive_failures(store, outcome, threshold)
            .await
            .into()
    }

    async fn post_consecutive_failures(
        &self,
        store: &RoutineStore,
        outcome: &RoutineRunOutcome,
        threshold: u32,
    ) -> LogResult {
        if threshold == 0 {
            return Ok(false);
        }
        let routine = load_logged_routine(store, &outcome.routine_id, "failure streak").await?;
        let mode = store
            .run_execution_mode(&outcome.run_id)
            .await
            .map_err(|e| e.to_string())?;
        let attention = attention_target(mode.as_deref(), routine.requester_thread_id.is_some());
        if attention == AttentionTarget::None {
            return Ok(false);
        }
        let limit = i64::from(threshold) + 1;
        let (streak, stored_error) = consecutive_failed_runs(
            &self.pool,
            &outcome.routine_id,
            &outcome.run_id,
            limit,
            attention == AttentionTarget::Channel,
            false,
        )
        .await
        .map_err(|error| error.to_string())?;
        if streak != threshold as usize {
            return Ok(false);
        }
        let subject = self
            .run_log_subject(store, &routine, &outcome.run_id, attention)
            .await?;
        let session_key = format!(
            "routine:{}:consecutive_failures:{}",
            routine.id, outcome.run_id
        );
        let message = failure_message(
            &routine,
            &format!("{threshold}번 연속으로 실행에 실패했어요.\n마지막 실패 이유: "),
            stored_error.as_deref().or(outcome.error.as_deref()),
        );
        let posted = self
            .log_to_routine_target(
                subject,
                CONSECUTIVE_FAILURES_REASON_CODE,
                &session_key,
                &message,
                LogDedupe::AlertTtl(CONSECUTIVE_FAILURES_ALERT_TTL_SECS),
            )
            .await;
        if posted != Ok(true) {
            tracing::warn!(
                routine_id = %routine.id,
                routine = %routine.name,
                consecutive_failures = threshold,
                error = ?stored_error.as_deref().or(outcome.error.as_deref()),
                "routine consecutive-failure alert could not be enqueued"
            );
        }
        posted
    }
}

use super::*;

pub(crate) const CONSECUTIVE_FAILURES_REASON_CODE: &str = "routine_consecutive_failures";
const CONSECUTIVE_FAILURES_ALERT_TTL_SECS: i64 = 24 * 60 * 60;

async fn consecutive_failed_runs(
    pool: &PgPool,
    routine_id: &str,
    run_id: &str,
    limit: i64,
    pre_delivery: bool,
) -> Result<(usize, Option<String>)> {
    let runs: Vec<(String, bool, Option<String>)> = sqlx::query_as(
        r#"
        SELECT id, status = 'failed' AND (NOT $3 OR result_json -> 'delivery' IS NULL), error
        FROM routine_runs
        WHERE routine_id = $1
          AND status NOT IN ('running', 'interrupted')
        ORDER BY created_at DESC, id DESC
        LIMIT $2
        "#,
    )
    .bind(routine_id)
    .bind(limit)
    .bind(pre_delivery)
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
        let routine = store.get_routine(&outcome.routine_id).await;
        let Some(routine) = routine.map_err(|error| error.to_string())? else {
            return Ok(false);
        };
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
        let message = presentation::attention_message(
            &routine,
            &format!("{threshold}회 연속 실패 · 점검이 필요합니다"),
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

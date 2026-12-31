use super::*;

pub(crate) const CONSECUTIVE_FAILURES_REASON_CODE: &str = "routine_consecutive_failures";
pub(super) const CONSECUTIVE_FAILURES_ALERT_TTL_SECS: i64 = 24 * 60 * 60;

pub(super) async fn consecutive_failed_runs(
    pool: &PgPool,
    routine_id: &str,
    run_id: &str,
    limit: i64,
    pre_delivery: bool,
    skip_lookup_retries: bool,
) -> Result<(usize, Option<String>)> {
    let runs: Vec<(String, bool, Option<String>)> = sqlx::query_as(
        r#"
        SELECT id, status = 'failed' AND (NOT $3 OR result_json -> 'delivery' IS NULL), error
        FROM routine_runs
        WHERE routine_id = $1
          AND status NOT IN ('running', 'interrupted')
          AND (created_at, id) <= (SELECT created_at, id FROM routine_runs WHERE id = $4)
          AND NOT ($5 AND COALESCE(result_json -> 'thread_lookup_retry' = 'true'::jsonb, FALSE))
        ORDER BY created_at DESC, id DESC
        LIMIT $2
        "#,
    )
    .bind(routine_id)
    .bind(limit)
    .bind(pre_delivery)
    .bind(run_id)
    .bind(skip_lookup_retries)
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
        if threshold < 2 {
            return LogResult::Ok(false).into();
        }
        self.post_run_notice(store, outcome, threshold).await.into()
    }
}

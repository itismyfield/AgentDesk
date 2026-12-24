//! Consecutive-failure alert: one actionable notice when a routine's streak of failed runs
//! reaches the configured threshold, independent of the pause and stale-paused knobs.
use super::*;

pub(crate) const CONSECUTIVE_FAILURES_REASON_CODE: &str = "routine_consecutive_failures";
const CONSECUTIVE_FAILURES_ALERT_TTL_SECS: i64 = 24 * 60 * 60;

/// Stored leading `failed` count (up to `limit`, `interrupted` ignored) and latest error;
/// 0 unless `run_id` is the routine's latest terminal run.
async fn consecutive_failed_runs(
    pool: &PgPool,
    routine_id: &str,
    run_id: &str,
    limit: i64,
) -> Result<(usize, Option<String>)> {
    let runs: Vec<(String, String, Option<String>)> = sqlx::query_as(
        r#"
        SELECT id, status, error
        FROM routine_runs
        WHERE routine_id = $1
          AND status NOT IN ('running', 'interrupted')
        ORDER BY created_at DESC, id DESC
        LIMIT $2
        "#,
    )
    .bind(routine_id)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|error| anyhow!("count consecutive failed routine runs {routine_id}: {error}"))?;
    let Some((latest_id, _, latest_error)) = runs.first() else {
        return Ok((0, None));
    };
    if latest_id != run_id {
        return Ok((0, None));
    }
    let streak = runs
        .iter()
        .take_while(|(_, status, _)| status == "failed")
        .count();
    Ok((streak, latest_error.clone()))
}

impl RoutineDiscordLogger {
    /// Alerts once when `outcome`'s run brings the stored failure streak to exactly `threshold`
    /// (0 disables); stored status, since the store can fail a run the outcome calls succeeded.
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
        if threshold == 0 || !run_attention_in_thread(store, &outcome.run_id).await? {
            return Ok(false);
        }
        let limit = i64::from(threshold) + 1;
        let (streak, stored_error) =
            consecutive_failed_runs(&self.pool, &outcome.routine_id, &outcome.run_id, limit)
                .await
                .map_err(|error| error.to_string())?;
        if streak != threshold as usize {
            return Ok(false);
        }
        let routine = store.get_routine(&outcome.routine_id).await;
        let Some(routine) = routine.map_err(|error| error.to_string())? else {
            return Ok(false);
        };
        let subject = self
            .run_log_subject(store, &routine, &outcome.run_id)
            .await?;
        // Keyed by the run that completed the streak, so re-logging that outcome cannot repeat it.
        let session_key = format!(
            "routine:{}:consecutive_failures:{}",
            routine.id, outcome.run_id
        );
        let posted = self
            .log_to_routine_target(
                subject,
                CONSECUTIVE_FAILURES_REASON_CODE,
                &session_key,
                &consecutive_failures_message(&routine, threshold),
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

fn consecutive_failures_message(routine: &RoutineRecord, threshold: u32) -> String {
    presentation::attention_message(
        routine,
        &format!("{threshold}회 연속 실패 · 점검이 필요합니다"),
    )
}

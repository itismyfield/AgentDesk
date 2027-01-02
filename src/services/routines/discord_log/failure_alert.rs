use super::*;

pub(crate) const CONSECUTIVE_FAILURES_REASON_CODE: &str = "routine_consecutive_failures";
pub(super) const CONSECUTIVE_FAILURES_ALERT_TTL_SECS: i64 = 24 * 60 * 60;

pub(super) async fn failure_streak(
    pool: &PgPool,
    routine_id: &str,
    run_id: &str,
    pre_delivery: bool,
    include_delivered_run: bool,
) -> sqlx::Result<(i64, Option<String>)> {
    sqlx::query_as(
        r#"
        WITH recent AS (
            SELECT id, error,
                   COUNT(*) FILTER (WHERE NOT failed) OVER (ORDER BY created_at DESC, id DESC) AS breaks
            FROM (SELECT id, error, created_at,
                         status = 'failed' AND (NOT $3 OR retry_count > 0 OR result_json -> 'delivery' IS NULL OR $4 AND id = $2) AS failed
                  FROM routine_runs
                  WHERE routine_id = $1
                    AND status NOT IN ('running', 'interrupted')
                    AND next_retry_at IS NULL
                    AND (created_at, id) <= (SELECT created_at, id FROM routine_runs WHERE id = $2)
                  ORDER BY created_at DESC, id DESC
                  LIMIT 1000) runs)
        SELECT COUNT(*), MAX(error) FILTER (WHERE id = $2)
        FROM recent WHERE breaks = 0
        "#,
    )
    .bind(routine_id)
    .bind(run_id)
    .bind(pre_delivery)
    .bind(include_delivered_run)
    .fetch_one(pool)
    .await
}

pub fn failure_reason<'a>(
    error: Option<&'a str>,
    unknown: &'static str,
    answer_retried: bool,
) -> &'a str {
    use super::super::builtin_check::{WEB_HTTPS, WEB_OPEN_ERROR, WEB_PRIVATE, WEB_TIMEOUT};
    match error {
        Some("routine_answer_failed") if answer_retried => {
            "답을 만드는 중 오류가 나 같은 대화에서 한 번 다시 시도했지만 끝내지 못했어요. 끝난 일을 확인하고 답만 다시 요청해 주세요."
        }
        Some("routine_answer_failed") => {
            "답을 끝내지 못했어요. 끝난 일을 확인하고 답만 다시 요청해 주세요."
        }
        Some(error) if error.starts_with(WEB_OPEN_ERROR) => error,
        Some(WEB_HTTPS) => WEB_HTTPS,
        Some(WEB_PRIVATE) => WEB_PRIVATE,
        Some(WEB_TIMEOUT) => WEB_TIMEOUT,
        Some(super::super::loader::ROUTINE_TICK_ERROR_PUBLIC_REASON) => {
            "예약 조건을 확인하지 못했어요."
        }
        _ => unknown,
    }
}

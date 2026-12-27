use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde_json::json;
use sqlx::PgPool;

use super::{InvariantSeverity, RELAY_SIGNAL_REPEAT_WARN_SECS};

const SIGNAL_KEY: &str = "task_card_post_ambiguous";
const SIGNAL_LABEL: &str = "태스크 카드 전송 결과 불명(중복 위험 격리)";
const SIGNAL_STATUSES: &[&str] = &["task_card_post_delivery_ambiguous"];

pub(super) const RELAY_SIGNAL_THRESHOLD_EVENT_TYPE: &str = "relay_signal_threshold_crossed";

pub(super) const IDLE_CLEANUP_PRESERVED_EVENT_TYPE: &str = "idle_cleanup_preserved";

const IDLE_CLEANUP_PRESERVED_WARN_INTERVAL: Duration =
    Duration::from_secs(RELAY_SIGNAL_REPEAT_WARN_SECS);

async fn relay_alert_threshold_pg(pool: &PgPool) -> Result<u32> {
    let value = sqlx::query_scalar::<_, String>(
        "SELECT value
         FROM kv_meta
         WHERE key = 'kanban_relay_alert_threshold'
           AND value IS NOT NULL
           AND btrim(value) <> ''
         LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .map_err(|error| anyhow!("load relay alert threshold override: {error}"))?;
    Ok(value
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .unwrap_or(1)
        .max(1))
}

async fn count_signal_last_hour_pg(pool: &PgPool) -> Result<i64> {
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::bigint
         FROM observability_events
         WHERE event_type = $1
           AND status = ANY($2)
           AND (event_type <> 'invariant_violation'
                OR payload_json ->> 'severity' IS DISTINCT FROM $3)
           AND created_at >= NOW() - INTERVAL '1 hour'",
    )
    .bind("invariant_violation")
    .bind(SIGNAL_STATUSES)
    .bind(InvariantSeverity::Debug.as_str())
    .fetch_one(pool)
    .await
    .map_err(|error| anyhow!("count relay signal {SIGNAL_KEY}: {error}"))?;
    Ok(count)
}

pub async fn report_relay_signal_threshold_crossings_pg(pool: &PgPool) -> Result<u64> {
    let threshold = relay_alert_threshold_pg(pool).await?;
    let count = count_signal_last_hour_pg(pool).await?;
    Ok(report_threshold_crossing(count, threshold))
}

fn report_threshold_crossing(count: i64, threshold: u32) -> u64 {
    if count < i64::from(threshold) {
        return 0;
    }
    let summary = format!(
        "릴레이 누락 신호 임계 초과: `{SIGNAL_KEY}` ({SIGNAL_LABEL}) 최근 1시간 {count}건 (임계 {threshold}). 운영 점검 필요."
    );
    tracing::warn!(
        signal = SIGNAL_KEY,
        count,
        threshold,
        "[relay-signal] relay-loss signal crossed threshold: {summary}"
    );
    super::emit::emit_event(
        RELAY_SIGNAL_THRESHOLD_EVENT_TYPE,
        None,
        None,
        None,
        None,
        Some(SIGNAL_KEY),
        None,
        json!({
            "signal": SIGNAL_KEY,
            "label": SIGNAL_LABEL,
            "count": count,
            "threshold": threshold,
            "window_secs": 3600,
        }),
    );
    1
}

pub(super) fn idle_cleanup_preserved_summary(
    channel: &str,
    preserved_reason: &str,
    unobserved_minutes: Option<u64>,
) -> String {
    let duration = match unobserved_minutes {
        Some(minutes) if minutes >= 60 => format!("{}시간 {}분", minutes / 60, minutes % 60),
        Some(minutes) => format!("{minutes}분"),
        None => "알 수 없음".to_string(),
    };
    format!(
        "idle 자동 정리 보류: 채널 `{channel}` 사유 `{preserved_reason}` — 마지막 heartbeat 이후 {duration}, tmux 유지."
    )
}

static PRESERVED_WARN: Mutex<(Option<Instant>, u64)> = Mutex::new((None, 0));

pub fn record_idle_cleanup_preserved(
    session_key: &str,
    channel: &str,
    preserved_reason: &str,
    unobserved_minutes: Option<u64>,
) {
    let now = Instant::now();
    let (key, reason, minutes) = (session_key, preserved_reason, unobserved_minutes);
    record_idle_cleanup_preserved_with(&PRESERVED_WARN, now, key, channel, reason, minutes);
}

fn record_idle_cleanup_preserved_with(
    last_warn: &Mutex<(Option<Instant>, u64)>,
    now: Instant,
    session_key: &str,
    channel: &str,
    preserved_reason: &str,
    unobserved_minutes: Option<u64>,
) {
    let suppressed = {
        let mut last = last_warn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match last.0 {
            Some(at)
                if now.saturating_duration_since(at) < IDLE_CLEANUP_PRESERVED_WARN_INTERVAL =>
            {
                last.1 += 1;
                None
            }
            _ => Some(std::mem::replace(&mut *last, (Some(now), 0)).1),
        }
    };
    if let Some(suppressed) = suppressed {
        let summary = idle_cleanup_preserved_summary(channel, preserved_reason, unobserved_minutes);
        tracing::warn!(
            session_key,
            channel,
            preserved_reason,
            unobserved_minutes,
            suppressed_since_last_warn = suppressed,
            "[relay-signal] {summary}"
        );
    }
    super::emit::emit_event(
        IDLE_CLEANUP_PRESERVED_EVENT_TYPE,
        None,
        None,
        Some(session_key),
        None,
        Some(preserved_reason),
        None,
        json!({
            "channel": channel,
            "preserved_reason": preserved_reason,
            "unobserved_minutes": unobserved_minutes,
        }),
    );
}

#[cfg(any(test, feature = "test-support"))]
pub fn idle_cleanup_preserved_count(session_key: &str) -> usize {
    super::events::recent(10_000)
        .into_iter()
        .filter(|event| event.event_type == IDLE_CLEANUP_PRESERVED_EVENT_TYPE)
        .filter(|event| event.payload["session_key"] == session_key)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::dispatch_test_db::DispatchPostgresTestDb;

    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn capture_logs() -> (Captured, tracing::Dispatch) {
        crate::logging::test_capture::pin_callsite_interest();
        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(captured.clone())
            .finish();
        (captured, tracing::Dispatch::new(subscriber))
    }

    fn warn_lines(captured: &Captured, needle: &str) -> Vec<String> {
        String::from_utf8(captured.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .filter(|line| line.trim_start().starts_with("WARN") && line.contains(needle))
            .map(str::to_string)
            .collect()
    }

    fn recent_events(
        event_type: &str,
    ) -> Vec<crate::services::observability::events::StructuredEvent> {
        crate::services::observability::events::recent(10_000)
            .into_iter()
            .filter(|event| event.event_type == event_type)
            .collect()
    }

    #[test]
    fn idle_cleanup_preserved_burst_warns_once_per_interval_and_records_every_event() {
        let _runtime = crate::services::observability::test_runtime_lock();
        let (captured, dispatch) = capture_logs();
        let _guard = tracing::dispatcher::set_default(&dispatch);
        let (last_warn, t0) = (Mutex::new((None, 0)), Instant::now());
        let session_key = format!("host:AgentDesk-claude-{}", uuid::Uuid::new_v4().simple());
        let record = |now| {
            let reason = "transcript_unresolved";
            record_idle_cleanup_preserved_with(
                &last_warn,
                now,
                &session_key,
                "adk-cc",
                reason,
                Some(435),
            );
        };
        for i in 0..50 {
            record(t0 + Duration::from_secs(i * 60));
        }

        let warns = warn_lines(&captured, &session_key);
        assert_eq!(warns.len(), 1, "{warns:?}");
        for part in [
            "idle 자동 정리 보류",
            "adk-cc",
            "transcript_unresolved",
            "7시간 15분",
        ] {
            assert!(warns[0].contains(part), "{warns:?}");
        }
        assert_eq!(idle_cleanup_preserved_count(&session_key), 50);

        record(t0 + Duration::from_secs(50 * 60) + IDLE_CLEANUP_PRESERVED_WARN_INTERVAL);
        let warns = warn_lines(&captured, &session_key);
        assert_eq!(warns.len(), 2, "{warns:?}");
        assert!(
            warns[1].contains("suppressed_since_last_warn=49"),
            "{warns:?}"
        );
        let events = recent_events(IDLE_CLEANUP_PRESERVED_EVENT_TYPE);
        let event = events
            .iter()
            .find(|event| event.payload["session_key"] == session_key.as_str());
        let payload = &event.expect("preservation event").payload;
        assert_eq!(payload["status"], "transcript_unresolved");
        assert_eq!(payload["channel"], "adk-cc");
        assert_eq!(payload["unobserved_minutes"], 435);
    }

    #[test]
    fn threshold_report_warns_and_records_event_per_crossed_signal() {
        let _runtime = crate::services::observability::test_runtime_lock();
        let (captured, dispatch) = capture_logs();
        let _guard = tracing::dispatcher::set_default(&dispatch);
        let (_, events) =
            crate::services::observability::events::test_capture::capture_sync(|| {
                assert_eq!(report_threshold_crossing(2, 3), 0);
                assert_eq!(report_threshold_crossing(4, 3), 1);
            });

        assert_eq!(warn_lines(&captured, SIGNAL_KEY).len(), 1);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].event_type, RELAY_SIGNAL_THRESHOLD_EVENT_TYPE);
        assert_eq!(events[0].payload["status"], SIGNAL_KEY);
        assert_eq!(events[0].payload["count"], 4);
        assert_eq!(events[0].payload["threshold"], 3);
    }

    #[tokio::test]
    async fn hourly_signal_excludes_debug_and_counts_warn_error_and_legacy_pg() {
        let db = DispatchPostgresTestDb::create("relay_signal", "signal severity").await;
        let pool = db.connect_and_migrate().await;
        sqlx::query(
            "INSERT INTO observability_events (event_type, status, payload_json)
             VALUES ('invariant_violation', 'task_card_post_delivery_ambiguous', '{\"severity\":\"debug\"}'),
                    ('invariant_violation', 'task_card_post_delivery_ambiguous', '{\"severity\":\"debug\"}')",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            report_relay_signal_threshold_crossings_pg(&pool)
                .await
                .unwrap(),
            0
        );

        sqlx::query(
            "INSERT INTO observability_events (event_type, status, payload_json)
             VALUES ('invariant_violation', 'task_card_post_delivery_ambiguous', '{\"severity\":\"warn\"}'),
                    ('invariant_violation', 'task_card_post_delivery_ambiguous', '{\"severity\":\"error\"}'),
                    ('invariant_violation', 'task_card_post_delivery_ambiguous', '{}')",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(count_signal_last_hour_pg(&pool).await.unwrap(), 3);

        pool.close().await;
        db.drop().await;
    }
}

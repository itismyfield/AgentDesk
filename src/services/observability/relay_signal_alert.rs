use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde_json::json;
use sqlx::PgPool;

use super::{
    CounterDelta, InvariantSeverity, RELAY_SIGNAL_DEFINITIONS, RELAY_SIGNAL_REPEAT_WARN_SECS,
    RelaySignal,
};

pub(super) const RELAY_SIGNAL_THRESHOLD_EVENT_TYPE: &str = "relay_signal_threshold_crossed";

pub(super) const IDLE_CLEANUP_PRESERVED_EVENT_TYPE: &str = "idle_cleanup_preserved";

const IDLE_CLEANUP_PRESERVED_WARN_INTERVAL: Duration =
    Duration::from_secs(RELAY_SIGNAL_REPEAT_WARN_SECS);

async fn relay_alert_threshold_override_pg(pool: &PgPool) -> Result<Option<u32>> {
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
    Ok(value.and_then(|raw| raw.trim().parse::<u32>().ok()))
}

pub(super) fn effective_threshold(signal: &RelaySignal, override_threshold: Option<u32>) -> u32 {
    match override_threshold {
        Some(value) if value > 0 => value,
        _ => signal.default_threshold,
    }
}

async fn count_signal_last_hour_pg(pool: &PgPool, signal: &RelaySignal) -> Result<i64> {
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::bigint
         FROM observability_events
         WHERE event_type = $1
           AND status = ANY($2)
           AND (event_type <> 'invariant_violation'
                OR payload_json ->> 'severity' IS DISTINCT FROM $3)
           AND created_at >= NOW() - INTERVAL '1 hour'",
    )
    .bind(signal.event_type)
    .bind(signal.statuses)
    .bind(InvariantSeverity::Debug.as_str())
    .fetch_one(pool)
    .await
    .map_err(|error| anyhow!("count relay signal {}: {error}", signal.key))?;
    Ok(count)
}

pub(super) fn relay_signal_threshold_summary(
    signal: &RelaySignal,
    count: i64,
    threshold: u32,
) -> String {
    format!(
        "릴레이 누락 신호 임계 초과: `{}` ({}) 최근 1시간 {count}건 (임계 {threshold}). 운영 점검 필요.",
        signal.key, signal.label,
    )
}

pub async fn report_relay_signal_threshold_crossings_pg(pool: &PgPool) -> Result<u64> {
    let override_threshold = relay_alert_threshold_override_pg(pool).await?;
    let mut counts = Vec::with_capacity(RELAY_SIGNAL_DEFINITIONS.len());
    for signal in RELAY_SIGNAL_DEFINITIONS {
        counts.push((signal, count_signal_last_hour_pg(pool, signal).await?));
    }
    Ok(report_threshold_crossings(&counts, override_threshold))
}

fn report_threshold_crossings(
    counts: &[(&RelaySignal, i64)],
    override_threshold: Option<u32>,
) -> u64 {
    let mut crossed = 0u64;
    for &(signal, count) in counts {
        let threshold = effective_threshold(signal, override_threshold);
        if count < i64::from(threshold) {
            continue;
        }
        crossed = crossed.saturating_add(1);
        let summary = relay_signal_threshold_summary(signal, count, threshold);
        tracing::warn!(
            signal = signal.key,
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
            Some(signal.key),
            CounterDelta::default(),
            json!({
                "signal": signal.key,
                "label": signal.label,
                "count": count,
                "threshold": threshold,
                "window_secs": 3600,
            }),
        );
    }
    crossed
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
        CounterDelta::default(),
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
    fn idle_cleanup_preserved_summary_is_one_line() {
        let summary = idle_cleanup_preserved_summary("adk-cc", "transcript_unresolved", Some(435));
        assert!(!summary.contains('\n'));
        for part in ["adk-cc", "transcript_unresolved", "7시간 15분"] {
            assert!(summary.contains(part), "{summary}");
        }
        assert!(idle_cleanup_preserved_summary("c", "r", None).contains("알 수 없음"));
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
        let key: &'static str =
            Box::leak(format!("test_signal_{}", uuid::Uuid::new_v4().simple()).into_boxed_str());
        let under: &'static str =
            Box::leak(format!("test_signal_{}", uuid::Uuid::new_v4().simple()).into_boxed_str());
        let crossed_signal = signal(key, 3);
        let quiet_signal = signal(under, 3);

        let crossed = report_threshold_crossings(&[(&crossed_signal, 4), (&quiet_signal, 2)], None);

        assert_eq!(crossed, 1);
        let warns = warn_lines(&captured, key);
        assert_eq!(warns.len(), 1, "{warns:?}");
        assert!(warns[0].contains("crossed threshold"), "{warns:?}");
        assert!(warn_lines(&captured, under).is_empty());
        let events: Vec<_> = recent_events(RELAY_SIGNAL_THRESHOLD_EVENT_TYPE)
            .into_iter()
            .filter(|event| event.payload["status"] == key)
            .collect();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].payload["count"], 4);
        assert_eq!(events[0].payload["threshold"], 3);
        assert!(
            recent_events(RELAY_SIGNAL_THRESHOLD_EVENT_TYPE)
                .iter()
                .all(|event| event.payload["status"] != under)
        );
    }

    fn signal(key: &'static str, default_threshold: u32) -> RelaySignal {
        RelaySignal {
            key,
            event_type: "invariant_violation",
            statuses: &["task_card_post_delivery_ambiguous"],
            default_threshold,
            label: "test signal",
        }
    }

    #[tokio::test]
    async fn hourly_signal_excludes_debug_and_counts_warn_error_and_legacy_pg() {
        let db = DispatchPostgresTestDb::create("relay_signal", "signal severity").await;
        let pool = db.connect_and_migrate().await;
        let signal = RELAY_SIGNAL_DEFINITIONS
            .iter()
            .find(|signal| signal.key == "task_card_post_ambiguous")
            .unwrap();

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
        assert_eq!(count_signal_last_hour_pg(&pool, signal).await.unwrap(), 3);

        pool.close().await;
        db.drop().await;
    }

    #[test]
    fn effective_threshold_prefers_positive_override() {
        let sig = signal("s", 5);
        assert_eq!(effective_threshold(&sig, Some(2)), 2);
    }

    #[test]
    fn effective_threshold_ignores_zero_and_missing_override() {
        let sig = signal("s", 5);
        assert_eq!(
            effective_threshold(&sig, None),
            5,
            "absent override falls back to the conservative default"
        );
        assert_eq!(
            effective_threshold(&sig, Some(0)),
            5,
            "a 0 override must not turn every window into a warn storm"
        );
    }

    #[test]
    fn threshold_summary_names_the_signal_and_counts() {
        let sig = signal("task_card_post_ambiguous", 5);
        let content = relay_signal_threshold_summary(&sig, 7, 5);
        assert!(content.contains("task_card_post_ambiguous"));
        assert!(content.contains('7'));
        assert!(content.contains('5'));
    }

    #[test]
    fn signal_statuses_match_emit_path_names() {
        let statuses: Vec<&str> = RELAY_SIGNAL_DEFINITIONS
            .iter()
            .flat_map(|s| s.statuses.iter().copied())
            .collect();
        assert_eq!(statuses, ["task_card_post_delivery_ambiguous"]);
    }
}

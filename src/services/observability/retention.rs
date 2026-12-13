//! Bounded retention for PostgreSQL observability tables. The worker schedules
//! sweeps in a separate task so cleanup can run alongside ingestion.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use sqlx::{AssertSqlSafe, PgPool};

use crate::utils::retention_days::env_retention_days_or_off;

use super::worker::storage_handles;
use super::{
    DEFAULT_COUNTER_SNAPSHOT_RETENTION_DAYS, DEFAULT_OBSERVABILITY_EVENT_RETENTION_DAYS,
    DEFAULT_QUALITY_EVENT_RETENTION_DAYS, ObservabilityRuntime,
};

const EVENT_RETENTION_BATCH: i64 = 5_000;
const EVENT_RETENTION_BUDGET: Duration = Duration::from_secs(30);

pub(super) fn spawn_retention_sweep(runtime: &Arc<ObservabilityRuntime>) {
    let Some(pool) = storage_handles(runtime).pg_pool else {
        return;
    };
    if runtime.sweep_running.swap(true, Ordering::AcqRel) {
        return;
    }
    let runtime = Arc::clone(runtime);
    tokio::spawn(async move {
        sweep_pool(&pool).await;
        runtime.sweep_running.store(false, Ordering::Release);
    });
}

pub async fn sweep_pool(pool: &PgPool) {
    let event_days = env_retention_days_or_off(
        "ADK_OBSERVABILITY_EVENT_RETENTION_DAYS",
        DEFAULT_OBSERVABILITY_EVENT_RETENTION_DAYS,
    );
    let quality_days = env_retention_days_or_off(
        "ADK_OBSERVABILITY_QUALITY_RETENTION_DAYS",
        DEFAULT_QUALITY_EVENT_RETENTION_DAYS,
    );
    let snapshot_days = env_retention_days_or_off(
        "ADK_OBSERVABILITY_COUNTER_SNAPSHOT_RETENTION_DAYS",
        DEFAULT_COUNTER_SNAPSHOT_RETENTION_DAYS,
    );

    if event_days > 0 {
        let started = Instant::now();
        let result = prune_events_batched(pool, event_days, EVENT_RETENTION_BATCH, || {
            started.elapsed() >= EVENT_RETENTION_BUDGET
                || crate::db::postgres::background_should_yield(pool)
        })
        .await;
        match result {
            Ok((0, _)) => {}
            Ok((deleted, drained)) => tracing::info!(
                drained,
                "[observability] retention sweep deleted {deleted} rows from observability_events (>{event_days}d)"
            ),
            Err(error) => tracing::warn!(
                "[observability] retention sweep on observability_events failed (days={event_days}): {error}"
            ),
        }
    }
    if quality_days > 0 {
        match prune_quality_events_with_turn_rollup(pool, quality_days).await {
            Ok(0) => {}
            Ok(affected) => tracing::info!(
                "[observability] retention sweep deleted {affected} rows from agent_quality_event (>{quality_days}d)"
            ),
            Err(error) => tracing::warn!(
                "[observability] retention sweep on agent_quality_event failed (days={quality_days}): {error}"
            ),
        }
    }
    if snapshot_days > 0 {
        prune_table_by_snapshot_at(pool, "observability_counter_snapshots", snapshot_days).await;
    }
}

/// Deletes aged quality events and adds the deleted `turn_*` events to their month in
/// `turn_analytics_monthly_aggregate`, in one statement: a row counts only for the sweep that removed it.
pub async fn prune_quality_events_with_turn_rollup(
    pool: &PgPool,
    days: i64,
) -> Result<u64, sqlx::Error> {
    // total_turns counts finished turns (complete + error); start_count counts starts.
    let deleted: i64 = sqlx::query_scalar(
        "WITH removed AS ( \
             DELETE FROM agent_quality_event \
             WHERE created_at < NOW() - ($1::bigint || ' days')::interval \
             RETURNING event_type, created_at \
         ), rolled AS ( \
             INSERT INTO turn_analytics_monthly_aggregate AS a \
                 (month, total_turns, success_count, error_count, start_count, aggregated_at) \
             SELECT date_trunc('month', created_at)::DATE, \
                    COUNT(*) FILTER (WHERE event_type IN ('turn_complete', 'turn_error')), \
                    COUNT(*) FILTER (WHERE event_type = 'turn_complete'), \
                    COUNT(*) FILTER (WHERE event_type = 'turn_error'), \
                    COUNT(*) FILTER (WHERE event_type = 'turn_start'), \
                    NOW() \
             FROM removed \
             WHERE event_type IN ('turn_start', 'turn_complete', 'turn_error') \
             GROUP BY date_trunc('month', created_at) \
             ON CONFLICT (month) DO UPDATE \
             SET total_turns = a.total_turns + EXCLUDED.total_turns, \
                 success_count = a.success_count + EXCLUDED.success_count, \
                 error_count = a.error_count + EXCLUDED.error_count, \
                 start_count = a.start_count + EXCLUDED.start_count, \
                 aggregated_at = EXCLUDED.aggregated_at \
         ) \
         SELECT COUNT(*)::BIGINT FROM removed",
    )
    .bind(days)
    .fetch_one(pool)
    .await?;
    Ok(deleted as u64)
}

async fn prune_events_batched(
    pool: &PgPool,
    days: i64,
    batch_size: i64,
    should_stop: impl Fn() -> bool,
) -> Result<(u64, bool), sqlx::Error> {
    let mut deleted = 0;
    loop {
        let batch = sqlx::query(
            "DELETE FROM observability_events WHERE ctid IN (
                 SELECT ctid FROM observability_events
                 WHERE created_at < NOW() - ($1::bigint || ' days')::interval
                 ORDER BY created_at LIMIT $2 FOR UPDATE SKIP LOCKED
             )",
        )
        .bind(days)
        .bind(batch_size)
        .execute(pool)
        .await?
        .rows_affected();
        deleted += batch;
        if batch < batch_size as u64 {
            return Ok((deleted, true));
        }
        if should_stop() {
            return Ok((deleted, false));
        }
    }
}

async fn prune_table_by_snapshot_at(pool: &PgPool, table: &'static str, days: i64) {
    let sql = format!(
        "DELETE FROM {table} WHERE snapshot_at < NOW() - ($1::bigint || ' days')::interval"
    );
    match sqlx::query(AssertSqlSafe(sql))
        .bind(days)
        .execute(pool)
        .await
    {
        Ok(result) => {
            let affected = result.rows_affected();
            if affected > 0 {
                tracing::info!(
                    "[observability] retention sweep deleted {affected} rows from {table} (>{days}d)"
                );
            }
        }
        Err(error) => {
            tracing::warn!(
                "[observability] retention sweep on {table} failed (days={days}): {error}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{QueuedEvent, QueuedQualityEvent, pg_io};
    use super::*;
    use crate::config::{TestEnvVarGuard, test_env_lock::acquire_shared_test_env_lock};
    use crate::db::dispatch_test_db::DispatchPostgresTestDb;
    use serde_json::{Value, json};

    #[tokio::test]
    async fn observability_insert_retry_parity_pg() {
        let db = DispatchPostgresTestDb::create("observability_retry", "event retry").await;
        let pool = db.connect_and_migrate_with_max_connections(2).await;

        let payload = json!({"attempt": 1, "ready": true});
        let event = QueuedEvent {
            event_type: "turn_started".into(),
            provider: Some("codex".into()),
            channel_id: Some("channel-1".into()),
            dispatch_id: Some("dispatch-1".into()),
            session_key: Some("session-1".into()),
            turn_id: Some("turn-1".into()),
            status: Some("running".into()),
            payload_json: payload.to_string(),
        };
        let bad_json = QueuedEvent {
            payload_json: "{".into(),
            ..event.clone()
        };
        let events = [event, bad_json];
        let stored_events = || {
            sqlx::query_scalar::<_, Value>(
                "SELECT to_jsonb(e) FROM (
                    SELECT event_type, provider, channel_id, dispatch_id, session_key, turn_id,
                           status, payload_json FROM observability_events
                 ) e",
            )
            .fetch_all(&pool)
        };
        assert!(pg_io::insert_events_pg(&pool, &events).await.is_err());
        assert!(stored_events().await.unwrap().is_empty());
        let failed = pg_io::insert_events_pg_row_isolated(&pool, &events).await;
        assert_eq!(json!(failed), json!([events[1]]));
        let mut expected = json!(events[0]);
        expected["payload_json"] = payload;
        assert_eq!(stored_events().await.unwrap(), [expected]);

        let payload = json!({"duration_ms": 42});
        let quality = QueuedQualityEvent {
            source_event_id: Some("source-2".into()),
            correlation_id: Some("correlation-2".into()),
            agent_id: Some("agent-2".into()),
            provider: Some("claude".into()),
            channel_id: Some("channel-2".into()),
            card_id: Some("card-2".into()),
            dispatch_id: Some("dispatch-2".into()),
            event_type: "turn_complete".into(),
            payload_json: payload.to_string(),
        };
        let bad_enum = QueuedQualityEvent {
            event_type: "invalid_quality_event".into(),
            ..quality.clone()
        };
        let events = [quality, bad_enum];
        let stored_quality = || {
            sqlx::query_scalar::<_, Value>(
                "SELECT to_jsonb(q) FROM (
                    SELECT source_event_id, correlation_id, agent_id, provider, channel_id,
                           card_id, dispatch_id, event_type, payload AS payload_json
                    FROM agent_quality_event
                 ) q",
            )
            .fetch_all(&pool)
        };
        assert!(
            pg_io::insert_quality_events_pg(&pool, &events)
                .await
                .is_err()
        );
        assert!(stored_quality().await.unwrap().is_empty());
        let failed = pg_io::insert_quality_events_pg_row_isolated(&pool, &events).await;
        assert_eq!(json!(failed), json!([events[1]]));
        let mut expected = json!(events[0]);
        expected["payload_json"] = payload;
        assert_eq!(stored_quality().await.unwrap(), [expected]);

        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn observability_event_sweep_deletes_in_batches_and_resumes_pg() {
        let _env = acquire_shared_test_env_lock();
        let _event_days = TestEnvVarGuard::remove_after_shared_test_env_lock(
            "ADK_OBSERVABILITY_EVENT_RETENTION_DAYS",
        );
        let db = DispatchPostgresTestDb::create("observability_retention", "event retention").await;
        let pool = db.connect_and_migrate_with_max_connections(2).await;
        sqlx::query(
            "INSERT INTO observability_events (event_type, created_at)
             SELECT 'old', NOW() - make_interval(days => age)
             FROM generate_series(31, 34) AS age
             UNION ALL SELECT 'locked', NOW() - INTERVAL '35 days'
             UNION ALL SELECT 'recent', NOW() - INTERVAL '29 days'",
        )
        .execute(&pool)
        .await
        .unwrap();

        let mut peer = pool.begin().await.unwrap();
        sqlx::query("SELECT id FROM observability_events WHERE event_type = 'locked' FOR UPDATE")
            .fetch_one(&mut *peer)
            .await
            .unwrap();
        let first_batch = tokio::time::timeout(
            Duration::from_secs(5),
            prune_events_batched(&pool, 30, 2, || true),
        )
        .await;
        peer.rollback().await.unwrap();
        assert_eq!(
            first_batch
                .expect("first batch waited on a peer row lock")
                .unwrap(),
            (2, false)
        );
        let locked: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM observability_events WHERE event_type = 'locked'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(locked, 1);

        sweep_pool(&pool).await;
        let remaining: Vec<String> =
            sqlx::query_scalar("SELECT event_type FROM observability_events ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(remaining, ["recent"]);

        pool.close().await;
        db.drop().await;
    }
}

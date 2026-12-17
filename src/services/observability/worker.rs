//! #2049: background worker loop + counter snapshot flush split out of
//! `mod.rs`. Owns batching, dead-letter JSONL fallback, and the snapshot
//! collection path. The Postgres write primitives live in `pg_io`; the
//! retention sweep lives in `retention`.

use std::sync::Arc;
use std::time::Instant;

use tokio::sync::mpsc;
use tracing::Instrument as _;

use super::events;
use super::pg_io::{
    insert_events_pg, insert_events_pg_row_isolated, insert_quality_events_pg,
    insert_quality_events_pg_row_isolated, insert_snapshots_pg,
};
use super::retention::spawn_retention_sweep;
use super::{
    EVENT_BATCH_SIZE, EVENT_FLUSH_INTERVAL, ObservabilityRuntime, QueuedEvent, QueuedQualityEvent,
    RETENTION_SWEEP_INTERVAL, SNAPSHOT_FLUSH_INTERVAL, SnapshotRow, StorageHandles, WorkerMessage,
    runtime,
};

pub(super) fn worker_sender() -> Option<mpsc::UnboundedSender<WorkerMessage>> {
    let runtime = runtime();
    ensure_worker(&runtime);
    runtime.sender.lock().ok().and_then(|sender| sender.clone())
}

pub(super) fn ensure_worker(runtime: &Arc<ObservabilityRuntime>) {
    let mut sender_guard = match runtime.sender.lock() {
        Ok(guard) => guard,
        Err(_) => return,
    };
    if sender_guard
        .as_ref()
        .is_some_and(|sender| !sender.is_closed())
    {
        return;
    }

    let (tx, rx) = mpsc::unbounded_channel();
    *sender_guard = Some(tx);
    spawn_worker(runtime.clone(), rx);
}

fn spawn_worker(runtime: Arc<ObservabilityRuntime>, rx: mpsc::UnboundedReceiver<WorkerMessage>) {
    let task = async move {
        worker_loop(runtime, rx).await;
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(task);
        return;
    }

    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        match runtime {
            Ok(runtime) => runtime.block_on(task),
            Err(error) => {
                tracing::warn!("[observability] failed to bootstrap worker runtime: {error}");
            }
        }
    });
}

async fn worker_loop(
    runtime: Arc<ObservabilityRuntime>,
    mut rx: mpsc::UnboundedReceiver<WorkerMessage>,
) {
    let mut batch = Vec::new();
    let mut quality_batch = Vec::new();
    let mut last_flushed = Vec::new();
    let mut flush_tick = tokio::time::interval(EVENT_FLUSH_INTERVAL);
    let mut snapshot_tick = tokio::time::interval(SNAPSHOT_FLUSH_INTERVAL);
    // #2049 Finding 9: hourly retention sweep.
    let mut retention_tick = tokio::time::interval(RETENTION_SWEEP_INTERVAL);
    flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    snapshot_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    retention_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // #3651: throttle for the deferrable-flush backpressure yield log.
    let mut last_pressure_log = Instant::now() - crate::db::postgres::BACKPRESSURE_LOG_THROTTLE;

    loop {
        tokio::select! {
            maybe_message = rx.recv() => {
                match maybe_message {
                    Some(WorkerMessage::Event(event)) => {
                        batch.push(event);
                        if batch.len() >= EVENT_BATCH_SIZE {
                            flush_event_batch(&runtime, &mut batch).await;
                        }
                    }
                    Some(WorkerMessage::QualityEvent(event)) => {
                        quality_batch.push(event);
                        if quality_batch.len() >= EVENT_BATCH_SIZE {
                            flush_quality_event_batch(&runtime, &mut quality_batch).await;
                        }
                    }
                    None => break,
                }
            }
            // #3651: event/quality flushes are NEVER gated — they back ingest
            // visibility and have JSONL dead-letter resilience, so dropping a
            // tick risks losing samples. Only the deferrable snapshot/retention
            // ticks yield under pool pressure (they re-run on the next tick).
            _ = flush_tick.tick() => {
                flush_event_batch(&runtime, &mut batch).await;
                flush_quality_event_batch(&runtime, &mut quality_batch).await;
            }
            _ = snapshot_tick.tick() => {
                if deferrable_flush_should_yield(&runtime, &mut last_pressure_log, "counter snapshot") {
                    continue;
                }
                flush_counter_snapshots(&runtime, &mut last_flushed).await;
            }
            _ = retention_tick.tick() => {
                if deferrable_flush_should_yield(&runtime, &mut last_pressure_log, "retention sweep") {
                    continue;
                }
                spawn_retention_sweep(&runtime);
            }
        }
    }

    flush_event_batch(&runtime, &mut batch).await;
    flush_quality_event_batch(&runtime, &mut quality_batch).await;
    flush_counter_snapshots(&runtime, &mut last_flushed).await;
}

/// #3651: returns `true` when a deferrable observability flush (counter
/// snapshot / retention sweep) should yield its tick because the Postgres pool
/// is under foreground pressure. When no PG pool is configured (standalone
/// mode) it returns `false` so behaviour is unchanged. Throttled debug log is
/// emitted at most once per `BACKPRESSURE_LOG_THROTTLE`.
fn deferrable_flush_should_yield(
    runtime: &Arc<ObservabilityRuntime>,
    last_pressure_log: &mut Instant,
    what: &str,
) -> bool {
    let handles = storage_handles(runtime);
    let Some(pool) = handles.pg_pool.as_ref() else {
        return false;
    };
    if !crate::db::postgres::background_should_yield(pool) {
        return false;
    }
    if last_pressure_log.elapsed() >= crate::db::postgres::BACKPRESSURE_LOG_THROTTLE {
        tracing::debug!("[observability] yielding {what} flush to foreground under pool pressure");
        *last_pressure_log = Instant::now();
    }
    true
}

/// #2049 Finding 1: Flush observability events with multi-tier fallback.
/// (1) Try bulk insert in one tx. (2) On bulk failure, retry each row in its
/// own tx so a single broken row does not lose its 63 healthy neighbors.
/// (3) Rows that still fail are appended to a dead-letter JSONL on disk so
/// the sample is recoverable. (4) If JSONL fallback also fails, push the
/// events back to the front of the worker batch so the next tick retries.
async fn flush_event_batch(runtime: &Arc<ObservabilityRuntime>, batch: &mut Vec<QueuedEvent>) {
    if batch.is_empty() {
        return;
    }
    let drained = std::mem::take(batch);
    let handles = storage_handles(runtime);

    let Some(pool) = handles.pg_pool.as_ref() else {
        // No PG configured (standalone mode) — preserve pre-#2049 behaviour;
        // standalone mode never persisted these events.
        return;
    };

    if let Err(error) = insert_events_pg(pool, &drained).await {
        tracing::warn!(
            "[observability] postgres event bulk flush failed ({} events): {error}; retrying per-row",
            drained.len()
        );
        let failed = insert_events_pg_row_isolated(pool, &drained).await;
        if !failed.is_empty() {
            handle_event_flush_fallback(batch, failed, "events");
        }
    }
}

/// #2049 Finding 1 — same multi-tier fallback for `agent_quality_event`.
async fn flush_quality_event_batch(
    runtime: &Arc<ObservabilityRuntime>,
    batch: &mut Vec<QueuedQualityEvent>,
) {
    if batch.is_empty() {
        return;
    }
    let drained = std::mem::take(batch);
    let handles = storage_handles(runtime);

    let Some(pool) = handles.pg_pool.as_ref() else {
        return;
    };

    if let Err(error) = insert_quality_events_pg(pool, &drained).await {
        tracing::warn!(
            "[quality] postgres event bulk flush failed ({} events): {error}; retrying per-row",
            drained.len()
        );
        let failed = insert_quality_events_pg_row_isolated(pool, &drained).await;
        if !failed.is_empty() {
            handle_quality_event_flush_fallback(batch, failed);
        }
    }
}

/// #2049 Finding 1: Dump failed event rows to JSONL; if disk fallback fails,
/// push them back to the front of `batch` so the next worker tick retries.
fn handle_event_flush_fallback(
    batch: &mut Vec<QueuedEvent>,
    failed: Vec<QueuedEvent>,
    suffix: &str,
) {
    let count = failed.len();
    match events::flush_dead_letter_jsonl(suffix, &failed) {
        Ok(()) => {
            tracing::warn!(
                "[observability] {count} events dumped to dead-letter JSONL (suffix={suffix}) after PG flush failure"
            );
        }
        Err(disk_error) => {
            tracing::error!(
                "[observability] dead-letter JSONL also failed (suffix={suffix}, {count} events): {disk_error}; pushing back to worker batch"
            );
            let mut rescued = failed;
            rescued.extend(std::mem::take(batch));
            *batch = rescued;
        }
    }
}

fn handle_quality_event_flush_fallback(
    batch: &mut Vec<QueuedQualityEvent>,
    failed: Vec<QueuedQualityEvent>,
) {
    let count = failed.len();
    match events::flush_dead_letter_jsonl("quality-events", &failed) {
        Ok(()) => {
            tracing::warn!(
                "[quality] {count} events dumped to dead-letter JSONL after PG flush failure"
            );
        }
        Err(disk_error) => {
            tracing::error!(
                "[quality] dead-letter JSONL also failed ({count} events): {disk_error}; pushing back to worker batch"
            );
            let mut rescued = failed;
            rescued.extend(std::mem::take(batch));
            *batch = rescued;
        }
    }
}

async fn flush_counter_snapshots(
    runtime: &Arc<ObservabilityRuntime>,
    last_flushed: &mut Vec<SnapshotRow>,
) {
    let snapshots = snapshot_rows(runtime);
    if snapshots.is_empty() || snapshots == *last_flushed {
        return;
    }

    let handles = storage_handles(runtime);
    if let Some(pool) = handles.pg_pool.as_ref() {
        match insert_snapshots_pg(pool, &snapshots)
            .instrument(crate::logging::pg_census::path("observability.flush"))
            .await
        {
            Ok(()) => *last_flushed = snapshots,
            Err(error) => {
                tracing::warn!("[observability] postgres snapshot flush failed: {error}");
            }
        }
    }
}

pub(super) fn storage_handles(runtime: &Arc<ObservabilityRuntime>) -> StorageHandles {
    runtime
        .storage
        .lock()
        .map(|handles| handles.clone())
        .unwrap_or_default()
}

pub(super) fn snapshot_rows(runtime: &Arc<ObservabilityRuntime>) -> Vec<SnapshotRow> {
    let mut rows = runtime
        .counters
        .iter()
        .map(|entry| SnapshotRow {
            provider: entry.key().provider.clone(),
            channel_id: entry.key().channel_id.clone(),
            values: entry.value().snapshot(),
        })
        .collect::<Vec<_>>();

    rows.sort_by(|left, right| {
        right
            .values
            .turn_attempts
            .cmp(&left.values.turn_attempts)
            .then_with(|| left.provider.cmp(&right.provider))
            .then_with(|| left.channel_id.cmp(&right.channel_id))
    });
    rows
}

#[cfg(test)]
mod tests {
    use super::super::{CounterBucket, CounterDelta, CounterKey};
    use super::*;
    use crate::db::dispatch_test_db::DispatchPostgresTestDb;

    #[tokio::test]
    async fn unchanged_snapshots_are_not_repeated_and_failed_changes_are_retried_pg() {
        let db = DispatchPostgresTestDb::create("obs_snapshots", "counter snapshots").await;
        let pool = db.connect_and_migrate_with_max_connections(2).await;
        let runtime = Arc::new(ObservabilityRuntime::default());
        runtime.storage.lock().unwrap().pg_pool = Some(pool.clone());
        let bucket = Arc::new(CounterBucket::default());
        runtime.counters.insert(
            CounterKey {
                provider: "test".into(),
                channel_id: "17".into(),
            },
            bucket.clone(),
        );
        let record = || {
            bucket.apply(CounterDelta {
                guard_fires: 1,
                ..Default::default()
            });
        };
        let stored = || {
            sqlx::query_scalar::<_, i64>(
                "SELECT guard_fires FROM observability_counter_snapshots
                 WHERE provider = 'test' AND channel_id = '17' ORDER BY id",
            )
            .fetch_all(&pool)
        };

        let mut last_flushed = Vec::new();
        record();
        flush_counter_snapshots(&runtime, &mut last_flushed).await;
        assert_eq!(stored().await.unwrap(), [1]);
        flush_counter_snapshots(&runtime, &mut last_flushed).await;
        assert_eq!(stored().await.unwrap(), [1]);

        record();
        flush_counter_snapshots(&runtime, &mut last_flushed).await;
        assert_eq!(stored().await.unwrap(), [1, 2]);

        let closed = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy_with((*pool.connect_options()).clone());
        closed.close().await;
        runtime.storage.lock().unwrap().pg_pool = Some(closed);
        record();
        flush_counter_snapshots(&runtime, &mut last_flushed).await;
        assert_eq!(stored().await.unwrap(), [1, 2]);
        runtime.storage.lock().unwrap().pg_pool = Some(pool.clone());
        flush_counter_snapshots(&runtime, &mut last_flushed).await;
        assert_eq!(stored().await.unwrap(), [1, 2, 3]);

        pool.close().await;
        db.drop().await;
    }
}

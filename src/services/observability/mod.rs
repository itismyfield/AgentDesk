use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use dashmap::DashMap;
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::mpsc;

pub mod events;
pub mod metrics;
pub mod ops_alerts;
pub mod session_inventory;
pub mod turn_lifecycle;

pub mod emit;
#[cfg(any(test, feature = "test-support"))]
pub use emit::test_support as emit_fixtures;
mod helpers;
mod pg_io;
mod relay_signal_alert;
pub mod retention;
mod worker;

#[allow(unused_imports)]
pub use emit::{
    InvariantSeverity, RecordedTurnCompletion, emit_agent_quality_event, emit_intake_latency_spans,
    emit_relay_delete, emit_relay_delete_result, emit_turn_cancelled, emit_turn_finished,
    record_cluster_event, record_invariant_check, record_invariant_check_with_severity,
    record_turn_completion,
};
#[cfg(any(test, feature = "test-support"))]
pub use relay_signal_alert::idle_cleanup_preserved_count;
pub use relay_signal_alert::{
    record_idle_cleanup_preserved, report_relay_signal_threshold_crossings_pg,
};

pub fn record_campaign_node_limit_near(campaign_id: &str, node_count: usize) {
    use crate::db::campaigns::{MAX_CAMPAIGN_NODES, NODE_WARN_THRESHOLD};

    tracing::warn!(
        campaign_id,
        node_count,
        node_limit = MAX_CAMPAIGN_NODES,
        warn_threshold = NODE_WARN_THRESHOLD,
        "campaign_node_limit_near"
    );
    emit::emit_event(
        "campaign_node_limit_near",
        None,
        None,
        None,
        None,
        Some("warn"),
        None,
        serde_json::json!({
            "campaign_id": campaign_id,
            "node_count": node_count,
            "node_limit": MAX_CAMPAIGN_NODES,
            "warn_threshold": NODE_WARN_THRESHOLD,
        }),
    );
}

pub(super) const EVENT_BATCH_SIZE: usize = 64;
pub(super) const EVENT_FLUSH_INTERVAL: Duration = Duration::from_secs(1);
pub(super) const SNAPSHOT_FLUSH_INTERVAL: Duration = Duration::from_secs(15);
pub(super) const RETENTION_SWEEP_INTERVAL: Duration = Duration::from_secs(3600);
pub(super) const DEFAULT_OBSERVABILITY_EVENT_RETENTION_DAYS: i64 = 30;
pub(super) const DEFAULT_QUALITY_EVENT_RETENTION_DAYS: i64 = 90;
pub(super) const DEFAULT_COUNTER_SNAPSHOT_RETENTION_DAYS: i64 = 7;

pub(super) const RELAY_SIGNAL_REPEAT_WARN_SECS: u64 = 60 * 60;

pub(super) const AGENT_QUALITY_EVENT_TYPES: &[&str] = &[
    "turn_start",
    "turn_complete",
    "turn_error",
    "review_pass",
    "review_fail",
    "dispatch_dispatched",
    "dispatch_completed",
    "dispatch_failed",
    "recovery_fired",
    "escalation",
    "card_transitioned",
    "stream_reattached",
    "watcher_lost",
    "outbox_delivery_failed",
    "agy_delivery_unconfirmed_post",
    "ci_check_red",
    "queue_stuck",
];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct CounterKey {
    pub(super) provider: String,
    pub(super) channel_id: String,
}

#[derive(Debug, Default)]
pub(super) struct CounterBucket {
    guard_fires: AtomicU64,
    turn_successes: AtomicU64,
    turn_failures: AtomicU64,
}

impl CounterBucket {
    pub(super) fn apply(&self, delta: CounterDelta) {
        let counter = match delta {
            CounterDelta::GuardFire => &self.guard_fires,
            CounterDelta::TurnSuccess => &self.turn_successes,
            CounterDelta::TurnFailure => &self.turn_failures,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum CounterDelta {
    GuardFire,
    TurnSuccess,
    TurnFailure,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct QueuedEvent {
    pub(super) event_type: String,
    pub(super) provider: Option<String>,
    pub(super) channel_id: Option<String>,
    pub(super) session_key: Option<String>,
    pub(super) turn_id: Option<String>,
    pub(super) status: Option<String>,
    pub(super) payload_json: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct QueuedQualityEvent {
    pub(super) source_event_id: Option<String>,
    pub(super) correlation_id: Option<String>,
    pub(super) agent_id: Option<String>,
    pub(super) provider: Option<String>,
    pub(super) channel_id: Option<String>,
    pub(super) card_id: Option<String>,
    pub(super) event_type: String,
    pub(super) payload_json: String,
}

#[derive(Debug)]
pub(super) enum WorkerMessage {
    Event(QueuedEvent),
    QualityEvent(QueuedQualityEvent),
}

#[derive(Default)]
pub(super) struct ObservabilityRuntime {
    pub(super) counters: DashMap<CounterKey, Arc<CounterBucket>>,
    pub(super) pg_pool: Mutex<Option<PgPool>>,
    pub(super) sender: Mutex<Option<mpsc::UnboundedSender<WorkerMessage>>>,
    pub(super) sweep_running: AtomicBool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SnapshotRow {
    pub(super) provider: String,
    pub(super) channel_id: String,
    pub(super) guard_fires: u64,
    pub(super) turn_successes: u64,
    pub(super) turn_failures: u64,
}

pub struct InvariantViolation<'a> {
    pub provider: Option<&'a str>,
    pub channel_id: Option<u64>,
    pub session_key: Option<&'a str>,
    pub turn_id: Option<&'a str>,
    pub invariant: &'a str,
    pub code_location: &'static str,
    pub message: &'a str,
    pub details: Value,
}

#[derive(Debug, Clone)]
pub struct AgentQualityEvent {
    pub source_event_id: Option<String>,
    pub correlation_id: Option<String>,
    pub agent_id: Option<String>,
    pub provider: Option<String>,
    pub channel_id: Option<String>,
    pub card_id: Option<String>,
    pub event_type: String,
    pub payload: Value,
}

static OBSERVABILITY_RUNTIME: OnceLock<Arc<ObservabilityRuntime>> = OnceLock::new();

pub(super) fn runtime() -> Arc<ObservabilityRuntime> {
    OBSERVABILITY_RUNTIME
        .get_or_init(|| Arc::new(ObservabilityRuntime::default()))
        .clone()
}

pub fn init_observability(pg_pool: Option<PgPool>) {
    let runtime = runtime();
    if let Ok(mut storage) = runtime.pg_pool.lock() {
        *storage = pg_pool;
    }
    worker::ensure_worker(&runtime);
    events::ensure_flusher();
}

#[cfg(any(test, feature = "test-support"))]
pub fn reset_for_tests() {
    let runtime = runtime();
    runtime.counters.clear();
    events::global().clear();
    if let Ok(mut sender) = runtime.sender.lock() {
        *sender = None;
    }
    if let Ok(mut storage) = runtime.pg_pool.lock() {
        *storage = None;
    }
}

#[cfg(any(test, feature = "test-support"))]
mod test_support;
#[cfg(any(test, feature = "test-support"))]
pub use test_support::{async_test_runtime_lock, lock_env_then_runtime, test_runtime_lock};

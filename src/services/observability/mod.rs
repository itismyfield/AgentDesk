use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use dashmap::DashMap;
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::mpsc;

// Foundation observability layer introduced by #1070 (Epic #905 Phase 1).
// `metrics` → lightweight channel/provider atomic counters for hot paths.
// `events`  → bounded in-memory structured event log + periodic JSONL flush.
// `watcher_latency` → #1134 attach→first-relay latency histogram + counters.
// `turn_lifecycle` → durable turn lifecycle event model for session/context transitions.
pub mod events;
pub mod metrics;
pub mod session_inventory;
pub mod turn_lifecycle;
pub mod watcher_latency;

// #2049: mod.rs was a 3,946-line monolith. Splitting along responsibility
// boundaries (helpers / emit / worker / retention / pg I/O) without
// changing the public API. Global state (`OnceLock` runtime) stays in this
// module to avoid relocating the singleton.
pub mod emit;
/// Emit-surface scenarios for the capture stress tests mounted in the services test host.
#[cfg(any(test, feature = "test-support"))]
pub use emit::test_support as emit_fixtures;
mod helpers;
mod pg_io;
mod relay_signal_alert;
pub mod retention;
mod worker;

// Public surface re-exports — keep `crate::services::observability::*`
// import paths working unchanged. `#[allow(unused_imports)]` because some
// of these are only consumed by narrow test modules or by downstream crates
// that ship outside the default build profile.
#[allow(unused_imports)]
pub use emit::{InvariantSeverity, emit_agent_quality_event, emit_intake_latency_spans, emit_intake_placeholder_post_failed, emit_relay_delete, emit_relay_delete_result, emit_turn_cancelled, emit_turn_finished_with_dispatch_kind, emit_watcher_replaced, record_cluster_event, record_invariant_check, record_invariant_check_with_severity};
// #3561 — operator relay-loss signal monitor. Driven by the hourly
// `RelaySignalAlerterJob` maintenance job (see `server::maintenance`). #5993:
// reports are WARN lines plus observability events, never Discord messages.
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
        None,
        Some("warn"),
        CounterDelta::default(),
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
// Hourly retention sweep. Windows are tunable via `ADK_OBSERVABILITY_*_RETENTION_DAYS`.
pub(super) const RETENTION_SWEEP_INTERVAL: Duration = Duration::from_secs(3600);
pub(super) const DEFAULT_OBSERVABILITY_EVENT_RETENTION_DAYS: i64 = 30;
pub(super) const DEFAULT_QUALITY_EVENT_RETENTION_DAYS: i64 = 90;
pub(super) const DEFAULT_COUNTER_SNAPSHOT_RETENTION_DAYS: i64 = 7;

// #3561 — relay-loss operator monitor. The hourly job reports each signal at
// most once per run; `RELAY_SIGNAL_REPEAT_WARN_SECS` bounds how often the
// idle-cleanup preservation WARN line repeats, process-wide (#5993). The per-signal
// `default_threshold` values are conservative.
// All are overridable per-deploy via `kanban.relay_alert_threshold`
// (mirrored to kv_meta `kanban_relay_alert_threshold` by `services::settings`).
pub(super) const RELAY_SIGNAL_REPEAT_WARN_SECS: u64 = 60 * 60;

/// One relay-loss signal as projected onto the `observability_events` table.
/// `event_type` + `status` uniquely identify the persisted rows that count
/// toward this signal's hourly window. `default_threshold` is the conservative
/// built-in trip point (overridable per-deploy via
/// `kanban.relay_alert_threshold`).
#[derive(Debug, Clone, Copy)]
pub(super) struct RelaySignal {
    /// Stable identifier used as the report event status and in the WARN line.
    pub(super) key: &'static str,
    /// `observability_events.event_type` filter.
    pub(super) event_type: &'static str,
    /// `observability_events.status` values that map to this signal: the
    /// invariant name (`record_invariant_check`).
    pub(super) statuses: &'static [&'static str],
    /// Conservative built-in hourly trip threshold.
    pub(super) default_threshold: u32,
    /// Human-readable label for the operator report.
    pub(super) label: &'static str,
}

/// Canonical relay-loss signal table monitored by the #3561 operator alert
/// job. Each entry maps 1:1 onto rows the emit path already persists to
/// `observability_events` (see `emit::record_invariant_check_with_severity`).
pub(super) const RELAY_SIGNAL_DEFINITIONS: &[RelaySignal] = &[
    RelaySignal {
        key: "task_card_post_ambiguous",
        event_type: "invariant_violation",
        statuses: &["task_card_post_delivery_ambiguous"],
        default_threshold: 1,
        label: "태스크 카드 전송 결과 불명(중복 위험 격리)",
    },
];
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
    turn_attempts: AtomicU64,
    guard_fires: AtomicU64,
    watcher_replacements: AtomicU64,
    recovery_fires: AtomicU64,
    turn_successes: AtomicU64,
    turn_failures: AtomicU64,
}

impl CounterBucket {
    pub(super) fn apply(&self, delta: CounterDelta) {
        if delta.turn_attempts > 0 {
            self.turn_attempts
                .fetch_add(delta.turn_attempts, Ordering::Relaxed);
        }
        if delta.guard_fires > 0 {
            self.guard_fires
                .fetch_add(delta.guard_fires, Ordering::Relaxed);
        }
        if delta.watcher_replacements > 0 {
            self.watcher_replacements
                .fetch_add(delta.watcher_replacements, Ordering::Relaxed);
        }
        if delta.recovery_fires > 0 {
            self.recovery_fires
                .fetch_add(delta.recovery_fires, Ordering::Relaxed);
        }
        if delta.turn_successes > 0 {
            self.turn_successes
                .fetch_add(delta.turn_successes, Ordering::Relaxed);
        }
        if delta.turn_failures > 0 {
            self.turn_failures
                .fetch_add(delta.turn_failures, Ordering::Relaxed);
        }
    }

    pub(super) fn snapshot(&self) -> CounterValues {
        CounterValues {
            turn_attempts: self.turn_attempts.load(Ordering::Relaxed),
            guard_fires: self.guard_fires.load(Ordering::Relaxed),
            watcher_replacements: self.watcher_replacements.load(Ordering::Relaxed),
            recovery_fires: self.recovery_fires.load(Ordering::Relaxed),
            turn_successes: self.turn_successes.load(Ordering::Relaxed),
            turn_failures: self.turn_failures.load(Ordering::Relaxed),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CounterDelta {
    pub(super) turn_attempts: u64,
    pub(super) guard_fires: u64,
    pub(super) watcher_replacements: u64,
    pub(super) recovery_fires: u64,
    pub(super) turn_successes: u64,
    pub(super) turn_failures: u64,
}

impl CounterDelta {
    pub(super) fn is_zero(self) -> bool {
        self.turn_attempts == 0
            && self.guard_fires == 0
            && self.watcher_replacements == 0
            && self.recovery_fires == 0
            && self.turn_successes == 0
            && self.turn_failures == 0
    }
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct QueuedEvent {
    pub(super) event_type: String,
    pub(super) provider: Option<String>,
    pub(super) channel_id: Option<String>,
    pub(super) dispatch_id: Option<String>,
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
    pub(super) dispatch_id: Option<String>,
    pub(super) event_type: String,
    pub(super) payload_json: String,
}

#[derive(Debug)]
pub(super) enum WorkerMessage {
    Event(QueuedEvent),
    QualityEvent(QueuedQualityEvent),
}

#[derive(Clone, Default)]
pub(super) struct StorageHandles {
    pub(super) pg_pool: Option<PgPool>,
}

#[derive(Default)]
pub(super) struct ObservabilityRuntime {
    pub(super) counters: DashMap<CounterKey, Arc<CounterBucket>>,
    pub(super) storage: Mutex<StorageHandles>,
    pub(super) sender: Mutex<Option<mpsc::UnboundedSender<WorkerMessage>>>,
    pub(super) sweep_running: AtomicBool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct CounterValues {
    pub(super) turn_attempts: u64,
    pub(super) guard_fires: u64,
    pub(super) watcher_replacements: u64,
    pub(super) recovery_fires: u64,
    pub(super) turn_successes: u64,
    pub(super) turn_failures: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SnapshotRow {
    pub(super) provider: String,
    pub(super) channel_id: String,
    pub(super) values: CounterValues,
}

pub struct InvariantViolation<'a> {
    pub provider: Option<&'a str>,
    pub channel_id: Option<u64>,
    pub dispatch_id: Option<&'a str>,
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
    pub dispatch_id: Option<String>,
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
    if let Ok(mut storage) = runtime.storage.lock() {
        storage.pg_pool = pg_pool;
    }
    worker::ensure_worker(&runtime);
    // #1070: start the periodic JSONL flush task for the in-memory event log.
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
    if let Ok(mut storage) = runtime.storage.lock() {
        *storage = StorageHandles::default();
    }
}

#[cfg(any(test, feature = "test-support"))]
mod test_support;
#[cfg(any(test, feature = "test-support"))]
pub use test_support::{async_test_runtime_lock, lock_env_then_runtime, test_runtime_lock};

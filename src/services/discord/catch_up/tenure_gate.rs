//! History catch-up waits while a non-preferred node only briefly holds the gateway.
//!
//! A deploy restart of the preferred node routinely lets this node win the lease for a minute.
//! Replaying channel history then queues inputs the preferred node handles itself, and the
//! hand-back self-fence persists them. The tenure settles once the preferred node has been silent
//! for [`SETTLE_AFTER`] or has not asked for the gateway in that time.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;

/// Longer than the longest observed deploy tenure (120 s) plus one keepalive tick.
pub(in crate::services::discord) const SETTLE_AFTER: Duration = Duration::from_secs(150);

/// The bot's current non-preferred tenure; empty for preferred, unpreferred and lease-less bots.
#[derive(Default)]
pub(in crate::services::discord) struct TenureCell(Mutex<Option<Tenure>>);

struct Tenure {
    preferred_instance_id: String,
    started: Instant,
    seq: u64,
    settled: bool,
    armed: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Settle,
    Wait(Duration),
    Deny,
}

fn cell(shared: &SharedData) -> std::sync::MutexGuard<'_, Option<Tenure>> {
    shared
        .tenure_gate
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// A lease was acquired; `preferred` names the node this one stands in for, if any.
pub(in crate::services::discord) fn begin(shared: &SharedData, preferred: Option<&str>) {
    let mut tenure = cell(shared);
    let seq = tenure.as_ref().map_or(0, |t| t.seq + 1);
    *tenure = preferred.map(|id| Tenure {
        preferred_instance_id: id.to_owned(),
        started: Instant::now(),
        seq,
        settled: false,
        armed: false,
    });
}

/// The keepalive owns the ownership gate from here on, so a closed gate means the lease is gone.
pub(in crate::services::discord) fn armed(shared: &SharedData) {
    if let Some(tenure) = cell(shared).as_mut() {
        tenure.armed = true;
    }
}

/// A re-acquired lease starts a fresh provisional tenure.
pub(in crate::services::discord) fn restart(shared: &SharedData) {
    if let Some(tenure) = cell(shared).as_mut() {
        tenure.started = Instant::now();
        tenure.settled = false;
        tenure.seq += 1;
    }
}

fn gate_lost(tenure: &Tenure, provider: &ProviderKind) -> bool {
    tenure.armed
        && crate::services::tui_o::ownership::gate(provider.as_str())
            .current()
            .epoch()
            .is_none()
}

/// Memory-only check before the queue-drain retry takes its checkpoint.
pub(in crate::services::discord) fn retry_may_take(
    shared: &SharedData,
    provider: &ProviderKind,
) -> bool {
    match cell(shared).as_ref() {
        None => true,
        Some(tenure) => !gate_lost(tenure, provider) && tenure.settled,
    }
}

fn decide(
    preferred: Option<&serde_json::Value>,
    provider: &ProviderKind,
    tenure_age: Duration,
    now: chrono::DateTime<chrono::Utc>,
) -> Decision {
    if let Some(row) = preferred {
        // The stored status is not used: the leader's stale-row GC marks a restarting node
        // offline until its next heartbeat.
        let heartbeat_age = row
            .get("last_heartbeat_at")
            .and_then(serde_json::Value::as_str)
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .and_then(|at| (now - at.with_timezone(&chrono::Utc)).to_std().ok());
        if heartbeat_age.is_some_and(|age| age >= SETTLE_AFTER) {
            return Decision::Settle;
        }
        if crate::services::cluster::node_registry::node_awaits_gateway(row, provider.as_str()) {
            return Decision::Deny;
        }
    }
    match SETTLE_AFTER.checked_sub(tenure_age) {
        Some(left) if !left.is_zero() => Decision::Wait(left),
        _ => Decision::Settle,
    }
}

/// `Ok` when history catch-up may run now, `Err(Some(wait))` when it may after `wait`.
async fn history_allowed(
    shared: &SharedData,
    provider: &ProviderKind,
) -> Result<(), Option<Duration>> {
    let (preferred_id, age, seq) = match cell(shared).as_ref() {
        None => return Ok(()),
        Some(tenure) if gate_lost(tenure, provider) => return Err(None),
        Some(tenure) if tenure.settled => return Ok(()),
        Some(tenure) => (
            tenure.preferred_instance_id.clone(),
            tenure.started.elapsed(),
            tenure.seq,
        ),
    };
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Err(None);
    };
    let ttl = crate::config::snapshot()
        .unwrap_or_default()
        .cluster
        .lease_ttl_secs
        .max(1);
    let nodes = match crate::services::cluster::node_registry::list_worker_nodes(pool, ttl).await {
        Ok(nodes) => nodes,
        Err(error) => {
            tracing::warn!(
                provider = provider.as_str(),
                "catch-up: provisional tenure kept, worker_nodes unreadable: {error}"
            );
            return Err(None);
        }
    };
    let row = nodes.iter().find(|node| {
        node.get("instance_id").and_then(serde_json::Value::as_str) == Some(preferred_id.as_str())
    });
    match decide(row, provider, age, chrono::Utc::now()) {
        Decision::Settle => {
            if let Some(tenure) = cell(shared).as_mut().filter(|t| t.seq == seq) {
                tenure.settled = true;
            }
            tracing::info!(
                provider = provider.as_str(),
                tenure_secs = age.as_secs(),
                "catch-up: non-preferred gateway tenure settled; history catch-up resumes"
            );
            Ok(())
        }
        Decision::Wait(wait) => Err(Some(wait)),
        Decision::Deny => Err(None),
    }
}

/// The first gate of every sweep: boot, periodic and queue-drain retry.
pub(in crate::services::discord) async fn sweep_allowed(
    shared: &SharedData,
    provider: &ProviderKind,
) -> bool {
    history_allowed(shared, provider).await.is_ok()
}

/// Boot catch-up; a provisional tenure runs it once more when it would settle.
pub(in crate::services::discord) async fn boot_catch_up(
    http: &Arc<poise::serenity_prelude::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    match history_allowed(shared, provider).await {
        Ok(()) => super::catch_up_missed_messages(http, shared, provider).await,
        Err(Some(wait)) => {
            let Some(seq) = cell(shared).as_ref().map(|t| t.seq) else {
                return;
            };
            let (http, shared, provider) = (http.clone(), shared.clone(), provider.clone());
            crate::services::discord::task_supervisor::spawn_observed(
                "catch_up_after_provisional_tenure",
                async move {
                    tokio::time::sleep(wait).await;
                    let current = cell(&shared).as_ref().map(|t| t.seq);
                    let stopping = shared
                        .restart
                        .shutting_down
                        .load(std::sync::atomic::Ordering::Acquire);
                    if current == Some(seq) && !stopping {
                        super::catch_up_missed_messages(&http, &shared, &provider).await;
                    }
                },
            );
        }
        Err(None) => {}
    }
}

#[cfg(test)]
pub(in crate::services::discord) fn age_for_test(shared: &SharedData, by: Duration) {
    if let Some(tenure) = cell(shared).as_mut() {
        tenure.started = Instant::now().checked_sub(by).unwrap_or(tenure.started);
    }
}

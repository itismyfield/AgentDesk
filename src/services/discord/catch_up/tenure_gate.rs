//! History catch-up waits while a non-preferred node only briefly holds the gateway, so the
//! hand-back self-fence never persists inputs the preferred node handles itself.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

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
    /// Wall time of the first refusal in this tenure, and the span it waited once settled.
    deferred_at: Option<DateTime<Utc>>,
    waited: Option<(DateTime<Utc>, DateTime<Utc>)>,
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
        deferred_at: None,
        waited: None,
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
        tenure.deferred_at = None;
        tenure.waited = None;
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
    if crate::services::tui_o::ownership::gate(provider.as_str())
        .current()
        .epoch()
        .is_none()
    {
        return false;
    }
    match cell(shared).as_ref() {
        None => true,
        Some(tenure) => !gate_lost(tenure, provider) && tenure.settled,
    }
}

/// `reference` moved back by the part of the message's life this tenure spent waiting to settle;
/// a message already past the age limit when the wait began stays past it.
pub(super) fn credited_reference(
    shared: &SharedData,
    reference: DateTime<Utc>,
    created: DateTime<Utc>,
) -> DateTime<Utc> {
    let Some((from, to)) = cell(shared).as_ref().and_then(|t| t.waited) else {
        return reference;
    };
    let overlap = to.min(reference) - from.max(created);
    if overlap > chrono::Duration::zero() {
        reference - overlap
    } else {
        reference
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
/// `(wall, instant)` is the sweep clock's sample.
async fn history_allowed(
    shared: &SharedData,
    provider: &ProviderKind,
    (wall, instant): (DateTime<Utc>, Instant),
) -> Result<(), Option<Duration>> {
    let (preferred_id, age, seq) = match cell(shared).as_ref() {
        None => return Ok(()),
        Some(tenure) if gate_lost(tenure, provider) => return Err(None),
        Some(tenure) if tenure.settled => return Ok(()),
        Some(tenure) => (
            tenure.preferred_instance_id.clone(),
            instant.saturating_duration_since(tenure.started),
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
    let decision = decide(row, provider, age, Utc::now());
    let mut guard = cell(shared);
    // The read awaited PG: a restart or a closed gate since then makes its answer stale.
    let Some(tenure) = guard
        .as_mut()
        .filter(|t| t.seq == seq && !gate_lost(t, provider))
    else {
        return Err(None);
    };
    match decision {
        Decision::Settle => {
            tenure.settled = true;
            tenure.waited = tenure.deferred_at.map(|from| (from, wall));
            tracing::info!(
                provider = provider.as_str(),
                tenure_secs = age.as_secs(),
                "catch-up: non-preferred gateway tenure settled; history catch-up resumes"
            );
            Ok(())
        }
        Decision::Wait(wait) => {
            tenure.deferred_at.get_or_insert(wall);
            Err(Some(wait))
        }
        Decision::Deny => {
            tenure.deferred_at.get_or_insert(wall);
            Err(None)
        }
    }
}

fn system_sample() -> (DateTime<Utc>, Instant) {
    (Utc::now(), Instant::now())
}

/// The first gate of every sweep, timed by the sweep's own clock.
pub(super) async fn sweep_allowed_at(
    shared: &SharedData,
    provider: &ProviderKind,
    clock: &dyn super::clock::CatchUpClock,
) -> bool {
    history_allowed(shared, provider, clock.sample())
        .await
        .is_ok()
}

/// [`sweep_allowed_at`] on the system clock.
pub(in crate::services::discord) async fn sweep_allowed(
    shared: &SharedData,
    provider: &ProviderKind,
) -> bool {
    history_allowed(shared, provider, system_sample())
        .await
        .is_ok()
}

/// Boot catch-up; a provisional tenure runs it once more when it would settle.
pub(in crate::services::discord) async fn boot_catch_up(
    http: &Arc<poise::serenity_prelude::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    match history_allowed(shared, provider, system_sample()).await {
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

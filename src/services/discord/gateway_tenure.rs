use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;

const LOG_TARGET: &str = "agentdesk::services::discord::catch_up::tenure_gate";

pub const SETTLE_AFTER: Duration = Duration::from_secs(150);

#[derive(Default)]
pub struct TenureCell(Mutex<Option<Tenure>>);

struct Tenure {
    preferred_instance_id: String,
    started: Instant,
    seq: u64,
    settled: bool,
    armed: bool,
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

pub fn tenure_sequence(shared: &SharedData) -> Option<u64> {
    cell(shared).as_ref().map(|t| t.seq)
}

pub fn begin(shared: &SharedData, preferred: Option<&str>) {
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

pub fn armed(shared: &SharedData) {
    if let Some(tenure) = cell(shared).as_mut() {
        tenure.armed = true;
    }
}

pub fn restart<E>(shared: &SharedData, resume: impl FnOnce() -> Result<(), E>) -> Result<(), E> {
    let mut locked = cell(shared);
    resume()?;
    if let Some(tenure) = locked.as_mut() {
        tenure.started = Instant::now();
        tenure.settled = false;
        tenure.seq += 1;
        tenure.deferred_at = None;
        tenure.waited = None;
    }
    Ok(())
}

fn gate_lost(tenure: &Tenure, provider: &ProviderKind) -> bool {
    tenure.armed
        && crate::services::tui_o::ownership::gate(provider.as_str())
            .current()
            .epoch()
            .is_none()
}

pub(in crate::services::discord) fn retry_may_take(
    shared: &SharedData,
    provider: &ProviderKind,
) -> bool {
    match cell(shared).as_ref() {
        None => true,
        Some(tenure) => !gate_lost(tenure, provider) && tenure.settled,
    }
}

pub fn credited_reference(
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

pub async fn history_allowed(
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
                target: LOG_TARGET,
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
                target: LOG_TARGET,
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

pub fn system_sample() -> (DateTime<Utc>, Instant) {
    (Utc::now(), Instant::now())
}

pub async fn sweep_allowed_at(
    shared: &SharedData,
    provider: &ProviderKind,
    sample: (DateTime<Utc>, Instant),
) -> bool {
    history_allowed(shared, provider, sample).await.is_ok()
}

#[cfg(any(test, feature = "test-support"))]
pub fn age_for_test(shared: &SharedData, by: Duration) {
    if let Some(tenure) = cell(shared).as_mut() {
        tenure.started = Instant::now().checked_sub(by).unwrap_or(tenure.started);
    }
}

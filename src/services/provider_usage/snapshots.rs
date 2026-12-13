use super::auth_profiles;
use super::pressure::{
    ProviderPressureSnapshot, evaluate_provider_pressure, pressure_snapshot_from_payloads,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

/// Process-wide provider -> pressure snapshot, refreshed off the hot path by
/// `rate_limit_sync_loop`. Keys are lowercased provider names.
static PROVIDER_PRESSURE: OnceLock<RwLock<HashMap<String, ProviderPressureSnapshot>>> =
    OnceLock::new();

/// Process-wide agent_id -> provider snapshot, refreshed off the hot path by
/// `rate_limit_sync_loop`. Keys are agent ids; values are lowercased provider
/// names resolved from agent/channel bindings.
static AGENT_PROVIDER: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();

pub(super) fn pressure_map() -> &'static RwLock<HashMap<String, ProviderPressureSnapshot>> {
    PROVIDER_PRESSURE.get_or_init(|| RwLock::new(HashMap::new()))
}

pub(super) fn agent_provider_map() -> &'static RwLock<HashMap<String, String>> {
    AGENT_PROVIDER.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Unix-seconds timestamp of the last process-local snapshot refresh (0 ==
/// never). Used by [`refresh_snapshots_if_stale`] to throttle the on-activation
/// refresh that keeps NON-leader serving nodes populated (the leader-only
/// `rate_limit_sync_loop` does not run on followers).
static LAST_SNAPSHOT_REFRESH_AT: AtomicU64 = AtomicU64::new(0);

/// Minimum interval (seconds) between process-local snapshot refreshes triggered
/// off the activation path. The leader's `rate_limit_sync_loop` already refreshes
/// every ~120s; this matches that cadence so a follower's lazy refresh reads the
/// shared DB cache (no provider credentials) at most once per window and never
/// adds per-entry DB cost to the dispatch loop.
pub const SNAPSHOT_REFRESH_MIN_INTERVAL_SEC: i64 = 120;

/// Replace the pressure snapshot after refreshing the Postgres cache.
pub fn set_provider_pressure_snapshot(snapshot: HashMap<String, ProviderPressureSnapshot>) {
    let lock = pressure_map();
    *lock.write().unwrap_or_else(|p| p.into_inner()) = snapshot;
}

/// Whether `provider`'s cached telemetry defers dispatch right now, at the caller's effective
/// `danger_pct` (a parameter, not a YAML-only read, so an off-activation caller cannot drift from
/// the gate; `None` when that read failed). Read by the rate-limit sync loop, which must not poll
/// below its base cadence while such pressure stands (#5727); staleness is excluded (`i64::MAX`)
/// because an aged-out row is exactly what has to be re-observed.
pub fn is_deferring(provider: &str, danger_pct: Option<u64>, now: i64) -> bool {
    let lock = pressure_map();
    let map = lock.read().unwrap_or_else(|p| p.into_inner());
    is_deferring_snapshot(provider, map.get(provider), danger_pct, now)
}

/// Pure half of [`is_deferring`], so callers can pin the contract. An unknown threshold defers: a
/// failed config read may not decide to fail open.
pub fn is_deferring_snapshot(
    provider: &str,
    snapshot: Option<&ProviderPressureSnapshot>,
    danger_pct: Option<u64>,
    now: i64,
) -> bool {
    danger_pct.is_none_or(|danger_pct| {
        evaluate_provider_pressure(provider, snapshot, danger_pct, i64::MAX, now)
            .verdict
            .is_defer()
    })
}

/// Replace the in-memory agent_id -> provider snapshot. Called off the hot path
/// by the rate-limit sync loop.
pub fn set_agent_provider_snapshot(snapshot: HashMap<String, String>) {
    let lock = agent_provider_map();
    *lock.write().unwrap_or_else(|p| p.into_inner()) = snapshot;
}

/// Clear the in-memory agent_id -> provider snapshot. Called when an
/// agent->provider refresh fails after a previous successful refresh so the gate
/// fails OPEN (unresolved provider -> allow) instead of gating on a stale
/// mapping. (P2 review fix — server/mod.rs:1047.)
pub fn clear_agent_provider_snapshot() {
    auth_profiles::clear_profiles();
    let lock = agent_provider_map();
    lock.write().unwrap_or_else(|p| p.into_inner()).clear();
}

/// Rebuild the in-memory pressure + agent->provider snapshots from the shared
/// `rate_limit_cache` DB rows and the current agent/channel bindings.
///
/// This reads ONLY the shared DB cache (no provider credentials, no live API
/// calls), so it is safe to run on EVERY serving node — not just the leader.
/// The leader's `rate_limit_sync_loop` calls it after refreshing the cache; the
/// activation path calls it (throttled, via [`refresh_snapshots_if_stale`]) so
/// non-leader nodes — where `RateLimitSync` never runs — still have populated
/// snapshots and the gate is not silently a no-op there. (P2 review fix —
/// server/mod.rs:1018.)
///
/// Fails open on every error: a payload/binding load failure leaves the gate
/// allowing dispatch rather than deferring on stale state. In particular, when
/// the agent->provider refresh fails after a previous success, the agent
/// snapshot is CLEARED so an agent moved off a pressured provider is not held by
/// a stale mapping. (P2 review fix — server/mod.rs:1047.)
pub async fn refresh_snapshots_from_db(pg_pool: &sqlx::PgPool, now: i64) {
    let payloads =
        crate::services::analytics::build_rate_limit_provider_payloads_pg(pg_pool, now).await;
    let pressure = pressure_snapshot_from_payloads(&payloads);
    set_provider_pressure_snapshot(pressure);

    refresh_agent_provider_snapshot_from_db(pg_pool).await;
}

/// Rebuild only the agent_id -> provider snapshot from current bindings.
///
/// The binding map changes independently from the shared rate-limit cache, so
/// activation refreshes it even when the provider-pressure cache is still inside
/// its throttle window. This keeps agent rebinds from being held by a stale
/// provider mapping for up to the rate-limit polling interval.
pub async fn refresh_agent_provider_snapshot_from_db(pg_pool: &sqlx::PgPool) {
    match crate::db::agents::load_all_agent_channel_bindings_pg(pg_pool).await {
        Ok(bindings) => {
            auth_profiles::refresh_profiles(&bindings);
            let mut agent_provider = HashMap::new();
            for (agent_id, binding) in bindings {
                if let Some(provider) = binding.resolved_primary_provider_kind() {
                    agent_provider.insert(agent_id, provider.as_str().to_string());
                }
            }
            set_agent_provider_snapshot(agent_provider);
        }
        Err(error) => {
            // Fail open: drop the (now possibly stale) agent->provider mapping so
            // a moved agent is treated as unresolved (allow) instead of gated on
            // an outdated provider alongside a freshly-replaced pressure snapshot.
            clear_agent_provider_snapshot();
            tracing::warn!(
                "[dispatch-gate] failed to refresh agent->provider snapshot; cleared stale mapping to fail open: {error}"
            );
        }
    }
}

/// Refresh the process-local snapshots from the shared DB cache iff the last
/// refresh was more than [`SNAPSHOT_REFRESH_MIN_INTERVAL_SEC`] ago (or has never
/// run). Returns `true` when a refresh was performed.
///
/// Called from the auto-queue activation path on whichever node serves
/// `POST /api/queue/dispatch-next`. On the leader this is a cheap no-op (the sync
/// loop already refreshed within the window); on a follower it populates the
/// snapshots the gate reads. The throttle keeps the dispatch loop DB-free in the
/// common case. `now` is unix seconds.
pub async fn refresh_snapshots_if_stale(pg_pool: &sqlx::PgPool, now: i64) -> bool {
    let last = LAST_SNAPSHOT_REFRESH_AT.load(Ordering::Relaxed) as i64;
    if last != 0 && now.saturating_sub(last) < SNAPSHOT_REFRESH_MIN_INTERVAL_SEC {
        refresh_agent_provider_snapshot_from_db(pg_pool).await;
        return false;
    }
    refresh_snapshots_from_db(pg_pool, now).await;
    // Publish freshness only after the snapshots have been loaded. Publishing
    // before the await lets a concurrent activation skip refresh and evaluate
    // against an old/empty map while this task is still reading the DB.
    mark_snapshots_refreshed(now);
    true
}

/// Mark the process-local snapshots as freshly refreshed as of `now` (unix
/// seconds) without doing any DB work. The leader's `rate_limit_sync_loop` calls
/// this after it refreshes the snapshots so the activation-path throttle in
/// [`refresh_snapshots_if_stale`] does not redundantly re-refresh on the leader.
pub fn mark_snapshots_refreshed(now: i64) {
    if now > 0 {
        LAST_SNAPSHOT_REFRESH_AT.store(now as u64, Ordering::Relaxed);
    }
}

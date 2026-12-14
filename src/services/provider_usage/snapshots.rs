use super::auth_profiles;
use super::pressure::{
    PressureCandidates, ProviderPressureSnapshot, evaluate_account_pressure,
    evaluate_provider_pressure, snapshot_from_provider_payload,
};
use super::quota_sources::{Observation, read_quota_rows};
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

static PROVIDER_PRESSURE: OnceLock<RwLock<HashMap<String, PressureCandidates>>> = OnceLock::new();

static AGENT_PROVIDER: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();

pub(super) fn pressure_map() -> &'static RwLock<HashMap<String, PressureCandidates>> {
    PROVIDER_PRESSURE.get_or_init(|| RwLock::new(HashMap::new()))
}

pub(super) fn agent_provider_map() -> &'static RwLock<HashMap<String, String>> {
    AGENT_PROVIDER.get_or_init(|| RwLock::new(HashMap::new()))
}

static LAST_SNAPSHOT_REFRESH_AT: AtomicU64 = AtomicU64::new(0);
static PUBLICATION_EPOCH: AtomicU64 = AtomicU64::new(0);

pub fn invalidate_profile_pressure(provider: &str, profile: &str) {
    let mut map = pressure_map()
        .write()
        .unwrap_or_else(|poison| poison.into_inner());
    PUBLICATION_EPOCH.fetch_add(1, Ordering::Relaxed);
    map.remove(&auth_profiles::account_key(provider, profile));
}

pub const SNAPSHOT_REFRESH_MIN_INTERVAL_SEC: i64 = 120;

pub fn set_provider_pressure_snapshot(snapshot: HashMap<String, ProviderPressureSnapshot>) {
    let lock = pressure_map();
    *lock.write().unwrap_or_else(|p| p.into_inner()) = snapshot
        .into_iter()
        .map(|(name, value)| (name, PressureCandidates::direct(value)))
        .collect();
}

pub fn is_deferring(provider: &str, danger_pct: Option<u64>, now: i64) -> bool {
    let lock = pressure_map();
    let map = lock.read().unwrap_or_else(|p| p.into_inner());
    danger_pct.is_none_or(|danger| {
        evaluate_account_pressure(provider, map.get(provider), danger, i64::MAX, now)
            .verdict
            .is_defer()
    })
}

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

pub fn set_agent_provider_snapshot(snapshot: HashMap<String, String>) {
    let lock = agent_provider_map();
    *lock.write().unwrap_or_else(|p| p.into_inner()) = snapshot;
}

pub fn clear_agent_provider_snapshot() {
    auth_profiles::clear_profiles();
    let lock = agent_provider_map();
    lock.write().unwrap_or_else(|p| p.into_inner()).clear();
}

pub async fn refresh_snapshots_from_db(pg_pool: &sqlx::PgPool, now: i64) {
    let epoch = PUBLICATION_EPOCH.load(Ordering::Relaxed);
    let pressure =
        read_quota_rows(pg_pool).await.map_or_else(
            |_| HashMap::new(),
            |rows| {
                rows.profiles
                    .into_iter()
                    .filter_map(|row| {
                        let key = auth_profiles::account_key(&row.provider, row.profile_id.trim());
                        let corroborates_fable = row.corroborates_fable();
                        let direct = row.direct.and_then(|sample| {
                            let payload = json!({
                                "provider": row.provider,
                                "fetched_at": sample.fetched_at(),
                                "buckets": sample.value.data.get("buckets"),
                                "unsupported": sample.value.data.get("unsupported"),
                            });
                            let (_, value) = snapshot_from_provider_payload(&payload)?;
                            Some(Observation {
                                available: sample.available && !value.malformed,
                                captured_ms: sample.captured_ms,
                                value,
                            })
                        });
                        let tracker = row.tracker.and_then(|sample| {
                let payload = json!({
                    "provider": row.provider,
                    "fetched_at": sample.fetched_at(),
                    "buckets": sample.value.dashboard_buckets(true, corroborates_fable),
                });
                let (_, value) = snapshot_from_provider_payload(&payload)?;
                Some(Observation {
                    available: sample.available && !value.malformed,
                    captured_ms: sample.captured_ms,
                    value,
                })
            }).filter(|sample| !sample.value.malformed);
                        (direct.is_some() || tracker.is_some())
                            .then_some((key, PressureCandidates { direct, tracker }))
                    })
                    .collect()
            },
        );
    {
        let mut guard = pressure_map()
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        if PUBLICATION_EPOCH.load(Ordering::Relaxed) == epoch {
            *guard = pressure;
        }
    }

    refresh_agent_provider_snapshot_from_db(pg_pool).await;
}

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
            clear_agent_provider_snapshot();
            tracing::warn!(
                "[dispatch-gate] failed to refresh agent->provider snapshot; cleared stale mapping to fail open: {error}"
            );
        }
    }
}

pub async fn refresh_snapshots_if_stale(pg_pool: &sqlx::PgPool, now: i64) -> bool {
    let last = LAST_SNAPSHOT_REFRESH_AT.load(Ordering::Relaxed) as i64;
    if last != 0 && now.saturating_sub(last) < SNAPSHOT_REFRESH_MIN_INTERVAL_SEC {
        refresh_agent_provider_snapshot_from_db(pg_pool).await;
        return false;
    }
    refresh_snapshots_from_db(pg_pool, now).await;
    mark_snapshots_refreshed(now);
    true
}

pub fn mark_snapshots_refreshed(now: i64) {
    if now > 0 {
        LAST_SNAPSHOT_REFRESH_AT.store(now as u64, Ordering::Relaxed);
    }
}

use super::auth_profiles;
use super::pressure::{
    ProviderPressureSnapshot, evaluate_provider_pressure, pressure_snapshot_from_payloads,
};
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

static PROVIDER_PRESSURE: OnceLock<RwLock<HashMap<String, ProviderPressureSnapshot>>> =
    OnceLock::new();

static AGENT_PROVIDER: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();

pub(super) fn pressure_map() -> &'static RwLock<HashMap<String, ProviderPressureSnapshot>> {
    PROVIDER_PRESSURE.get_or_init(|| RwLock::new(HashMap::new()))
}

pub(super) fn agent_provider_map() -> &'static RwLock<HashMap<String, String>> {
    AGENT_PROVIDER.get_or_init(|| RwLock::new(HashMap::new()))
}

pub fn set_provider_pressure_snapshot(snapshot: HashMap<String, ProviderPressureSnapshot>) {
    let lock = pressure_map();
    *lock.write().unwrap_or_else(|p| p.into_inner()) = snapshot;
}

pub fn is_deferring(provider: &str, danger_pct: Option<u64>, now: i64) -> bool {
    let lock = pressure_map();
    let map = lock.read().unwrap_or_else(|p| p.into_inner());
    is_deferring_snapshot(provider, map.get(provider), danger_pct, now)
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

pub async fn refresh_provider_pressure_from_db(pg_pool: &sqlx::PgPool) {
    static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = REFRESH_LOCK.lock().await;
    let payloads = crate::services::analytics::build_rate_limit_pressure_payloads_pg(pg_pool).await;
    let pressure = pressure_snapshot_from_payloads(&payloads);
    set_provider_pressure_snapshot(pressure);
}

pub async fn refresh_snapshots_from_db(pg_pool: &sqlx::PgPool) {
    refresh_provider_pressure_from_db(pg_pool).await;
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

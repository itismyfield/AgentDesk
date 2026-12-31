use super::pressure::{ProviderPressureSnapshot, pressure_snapshot_from_payloads};
use crate::services::analytics::build_rate_limit_pressure_payloads_pg;
use std::collections::HashMap;
use std::sync::{LazyLock, PoisonError, RwLock};

type PressureMap = HashMap<String, ProviderPressureSnapshot>;

static PROVIDER_PRESSURE: LazyLock<RwLock<PressureMap>> = LazyLock::new(RwLock::default);

pub(super) fn with_pressure<R>(read: impl FnOnce(&PressureMap) -> R) -> R {
    read(
        &PROVIDER_PRESSURE
            .read()
            .unwrap_or_else(PoisonError::into_inner),
    )
}

pub(super) fn set_provider_pressure_snapshot(snapshot: PressureMap) {
    *PROVIDER_PRESSURE
        .write()
        .unwrap_or_else(PoisonError::into_inner) = snapshot;
}

pub fn providers_tracked() -> usize {
    with_pressure(HashMap::len)
}

pub fn is_deferring(provider: &str, danger_pct: Option<u64>, now: i64) -> bool {
    with_pressure(|map| is_deferring_snapshot(map.get(provider), danger_pct, now))
}

pub fn profile_has_capacity(provider: &str, profile: &str, danger: u64, now: i64) -> bool {
    let key = super::pressure::account_key(provider, profile);
    let stale = super::policy::stale_sec();
    with_pressure(|map| {
        map.get(&key)
            .filter(|quota| quota.fetched_at <= now.saturating_add(30))
            .and_then(|quota| quota.utilization(stale, now))
            .is_some_and(|used| used < danger)
    })
}

pub fn project_reset(
    provider: &str,
    routed: bool,
    makes: bool,
    danger: Option<u64>,
    now: i64,
) -> Option<i64> {
    if !routed && danger.is_none() {
        return Some(now + 60);
    }
    let line = super::policy::work_line();
    with_pressure(|map| {
        let quota = map.get(provider)?;
        let limit = danger
            .filter(|_| !routed)
            .and_then(|pct| quota.reset(pct, i64::MAX, now));
        let work = makes
            .then(|| quota.work_reset(line.pct, line.free_sec, i64::MAX, now))
            .flatten();
        limit.max(work)
    })
}

pub fn is_deferring_snapshot(
    snapshot: Option<&ProviderPressureSnapshot>,
    danger_pct: Option<u64>,
    now: i64,
) -> bool {
    danger_pct.is_none_or(|danger_pct| {
        snapshot.is_some_and(|snapshot| snapshot.defers(danger_pct, i64::MAX, now))
    })
}

pub async fn refresh_provider_pressure_from_db(pg_pool: &sqlx::PgPool) {
    static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = REFRESH_LOCK.lock().await;
    if let Ok(payloads) = build_rate_limit_pressure_payloads_pg(pg_pool).await {
        set_provider_pressure_snapshot(pressure_snapshot_from_payloads(&payloads));
    }
}

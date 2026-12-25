use super::pressure::{ProviderPressureSnapshot, pressure_snapshot_from_payloads};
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

pub fn is_at_work_line(provider: &str, pct: u64, free_sec: i64, now: i64) -> bool {
    with_pressure(|map| {
        map.get(provider)
            .is_some_and(|snapshot| snapshot.at_work_line(pct, free_sec, i64::MAX, now))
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
    let payloads = crate::services::analytics::build_rate_limit_pressure_payloads_pg(pg_pool).await;
    set_provider_pressure_snapshot(pressure_snapshot_from_payloads(&payloads));
}

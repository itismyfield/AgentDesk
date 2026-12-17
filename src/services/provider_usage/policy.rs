use crate::services::settings;
use serde_json::Value;

pub const DEFAULT_DANGER_PCT: u64 = 100;

pub const DEFAULT_STALE_SEC: i64 = 600;

pub(super) fn live_setting<T: Copy>(
    key: &settings::RuntimeSetting<T>,
    kv: Option<T>,
) -> settings::Resolved<T> {
    let live = crate::config_live_reload::current();
    settings::resolve_with_kv(key, kv, live.as_deref())
}

pub fn stale_sec() -> i64 {
    live_setting(&settings::RATE_LIMIT_STALE_SEC, None).value
}

pub fn persisted_runtime_overrides(
    runtime_config: Option<&Value>,
) -> (Option<bool>, Option<u64>, Option<i64>) {
    (
        settings::DISPATCH_GATE_ENABLED.kv_override(runtime_config),
        settings::DISPATCH_GATE_DANGER_PCT.kv_override(runtime_config),
        settings::RATE_LIMIT_STALE_SEC.kv_override(runtime_config),
    )
}

async fn persisted_runtime_overrides_pg(
    pg_pool: &sqlx::PgPool,
) -> Option<(Option<bool>, Option<u64>, Option<i64>)> {
    let raw = sqlx::query_scalar::<_, String>(
        "SELECT value FROM kv_meta WHERE key = 'runtime-config' \
         AND (expires_at IS NULL OR expires_at > NOW()) LIMIT 1",
    )
    .fetch_optional(pg_pool)
    .await
    .inspect_err(|error| tracing::warn!(%error, "[dispatch-gate] runtime-config unreadable"))
    .ok()?;
    let parsed = raw.and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    Some(persisted_runtime_overrides(parsed.as_ref()))
}

pub async fn effective_danger_pct_pg(pg_pool: &sqlx::PgPool) -> Option<u64> {
    let (_enabled, danger, _stale) = persisted_runtime_overrides_pg(pg_pool).await?;
    Some(live_setting(&settings::DISPATCH_GATE_DANGER_PCT, danger).value)
}

pub async fn effective_stale_sec_pg(pg_pool: &sqlx::PgPool) -> Option<i64> {
    let (_enabled, _danger, stale) = persisted_runtime_overrides_pg(pg_pool).await?;
    Some(live_setting(&settings::RATE_LIMIT_STALE_SEC, stale).value)
}

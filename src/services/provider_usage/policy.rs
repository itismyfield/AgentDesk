use crate::services::settings;
use serde_json::Value;

/// Default GATE danger threshold (utilization %) used when no runtime override
/// is configured. The dispatch gate defers ONLY when a provider is fully
/// rate-limited (utilization at/above 100), so this is intentionally distinct
/// from the dashboard `rateLimitDangerPct` default (95): the gate has its own
/// `dispatch_rate_limit_gate_danger_pct` knob and never reuses
/// `rate_limit_danger_pct`, leaving other consumers of that field unaffected.
pub const DEFAULT_DANGER_PCT: u64 = 100;

/// Default staleness window (seconds). A cache row older than this is treated as
/// stale and degrades to `UnknownAllow`. Mirrors the dashboard
/// `rateLimitStaleSec` default (600).
pub const DEFAULT_STALE_SEC: i64 = 600;

/// Resolve a gate setting against the current YAML live snapshot. `kv` is the
/// persisted override from [`persisted_runtime_overrides`], when the caller has one.
pub(super) fn live_setting<T: Copy>(
    key: &settings::RuntimeSetting<T>,
    kv: Option<T>,
) -> settings::Resolved<T> {
    let live = crate::config_live_reload::current();
    settings::resolve_with_kv(key, kv, live.as_deref())
}

/// The staleness window (seconds) from the YAML live snapshot, else [`DEFAULT_STALE_SEC`].
pub fn stale_sec() -> i64 {
    live_setting(&settings::RATE_LIMIT_STALE_SEC, None).value
}

/// The gate keys' kv layer of [`settings::resolve`] from `kv_meta['runtime-config']`:
/// `Some` only when the persisted value outranks YAML, which never sees the API toggle.
pub fn persisted_runtime_overrides(
    runtime_config: Option<&Value>,
) -> (Option<bool>, Option<u64>, Option<i64>) {
    (
        settings::DISPATCH_GATE_ENABLED.kv_override(runtime_config),
        settings::DISPATCH_GATE_DANGER_PCT.kv_override(runtime_config),
        settings::RATE_LIMIT_STALE_SEC.kv_override(runtime_config),
    )
}

/// Persisted runtime-config overrides (same `kv_meta` row and parser as activation);
/// `None` means the read failed.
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

/// Effective danger threshold: persisted runtime-config, then YAML, then the default.
pub async fn effective_danger_pct_pg(pg_pool: &sqlx::PgPool) -> Option<u64> {
    let (_enabled, danger, _stale) = persisted_runtime_overrides_pg(pg_pool).await?;
    Some(live_setting(&settings::DISPATCH_GATE_DANGER_PCT, danger).value)
}

/// Effective rate-limit staleness window, resolved like [`effective_danger_pct_pg`].
pub async fn effective_stale_sec_pg(pg_pool: &sqlx::PgPool) -> Option<i64> {
    let (_enabled, _danger, stale) = persisted_runtime_overrides_pg(pg_pool).await?;
    Some(live_setting(&settings::RATE_LIMIT_STALE_SEC, stale).value)
}

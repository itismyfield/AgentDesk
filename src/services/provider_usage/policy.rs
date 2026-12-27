use crate::services::settings::{self, SettingSource};
use serde::Serialize;
use serde_json::Value;

pub const DEFAULT_DANGER_PCT: u64 = 100;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct WorkLine {
    pub pct: u64,
    pub free_sec: i64,
}

const DEFAULT_WORK_LINE: WorkLine = WorkLine {
    pct: 95,
    free_sec: 3 * 60 * 60,
};

pub fn work_line() -> WorkLine {
    let pct = crate::config_live_reload::current()
        .and_then(|config| config.runtime.work_line_pct)
        .unwrap_or(DEFAULT_WORK_LINE.pct);
    WorkLine {
        pct,
        ..DEFAULT_WORK_LINE
    }
}

pub const DEFAULT_STALE_SEC: i64 = 600;

pub(super) fn live_setting<T: Copy>(
    key: &settings::RuntimeSetting<T>,
    kv: Option<T>,
) -> settings::Resolved<T> {
    let live = crate::config_live_reload::current();
    settings::resolve_with_kv(key, kv, live.as_deref())
}

#[derive(Debug, Clone, Serialize)]
pub struct DispatchGateDiagnostics {
    pub enabled: bool,
    pub enabled_source: SettingSource,
    pub danger_pct: u64,
    pub danger_pct_source: SettingSource,
    evaluations: u64,
    deferrals: u64,
    bypasses: u64,
    providers_tracked: usize,
}

pub fn diagnostics_with_overrides(
    enabled_override: Option<bool>,
    danger_override: Option<u64>,
    providers_tracked: usize,
) -> DispatchGateDiagnostics {
    let enabled = live_setting(&settings::DISPATCH_GATE_ENABLED, enabled_override);
    let danger = live_setting(&settings::DISPATCH_GATE_DANGER_PCT, danger_override);
    DispatchGateDiagnostics {
        enabled: enabled.value,
        enabled_source: enabled.source,
        danger_pct: danger.value,
        danger_pct_source: danger.source,
        evaluations: 0,
        deferrals: 0,
        bypasses: 0,
        providers_tracked,
    }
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

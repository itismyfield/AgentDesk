use super::auth_profiles;
use super::policy::live_setting;
use super::pressure::{PressureReasonCode, ProviderPressureDecision};
use super::snapshots::{agent_provider_map, pressure_map};
use crate::services::settings::{self, SettingSource};
use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};

static GATE_EVALUATIONS: AtomicU64 = AtomicU64::new(0);
static GATE_DEFERRALS: AtomicU64 = AtomicU64::new(0);
pub(super) static GATE_BYPASSES: AtomicU64 = AtomicU64::new(0);
static LAST_DEFER_AT: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize)]
pub struct DispatchGateDiagnostics {
    pub enabled: bool,
    pub enabled_source: SettingSource,
    pub danger_pct: u64,
    pub danger_pct_source: SettingSource,
    pub evaluations: u64,
    pub deferrals: u64,
    pub bypasses: u64,
    pub providers_tracked: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_defer_at: Option<i64>,
}

pub fn resolve_agent_provider(agent_id: &str) -> Option<String> {
    let lock = agent_provider_map();
    lock.read()
        .unwrap_or_else(|p| p.into_inner())
        .get(agent_id)
        .cloned()
}

pub fn evaluate_agent_provider_pressure(agent_id: &str, now: i64) -> ProviderPressureDecision {
    evaluate_agent_provider_pressure_with_overrides(agent_id, now, None, None, None)
}

pub fn evaluate_agent_provider_pressure_with_overrides(
    agent_id: &str,
    now: i64,
    enabled_override: Option<bool>,
    danger_override: Option<u64>,
    stale_override: Option<i64>,
) -> ProviderPressureDecision {
    GATE_EVALUATIONS.fetch_add(1, Ordering::Relaxed);

    let danger = live_setting(&settings::DISPATCH_GATE_DANGER_PCT, danger_override).value;
    let enabled = live_setting(&settings::DISPATCH_GATE_ENABLED, enabled_override).value;
    auth_profiles::record_pressure_overrides(
        agent_id,
        (enabled_override, danger_override, stale_override),
    );

    if !enabled {
        return ProviderPressureDecision::allow(
            PressureReasonCode::GateDisabled,
            resolve_agent_provider(agent_id),
            danger,
        );
    }

    let Some(provider) = resolve_agent_provider(agent_id) else {
        return ProviderPressureDecision::allow(
            PressureReasonCode::ProviderUnresolved,
            None,
            danger,
        );
    };

    let decision = {
        let lock = pressure_map();
        let map = lock.read().unwrap_or_else(|p| p.into_inner());
        auth_profiles::evaluate_with_fallbacks(
            &provider,
            &auth_profiles::agent_account_key(agent_id, &provider),
            &auth_profiles::agent_fallback_keys(agent_id),
            &map,
            danger,
            live_setting(&settings::RATE_LIMIT_STALE_SEC, stale_override).value,
            now,
        )
    };

    if decision.verdict.is_defer() {
        GATE_DEFERRALS.fetch_add(1, Ordering::Relaxed);
        if now > 0 {
            LAST_DEFER_AT.store(now as u64, Ordering::Relaxed);
        }
    }

    decision
}

pub fn record_gate_bypass() {
    GATE_BYPASSES.fetch_add(1, Ordering::Relaxed);
}

pub fn diagnostics_with_overrides(
    enabled_override: Option<bool>,
    danger_override: Option<u64>,
) -> DispatchGateDiagnostics {
    let providers_tracked = pressure_map()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .len();
    let last_defer_at = match LAST_DEFER_AT.load(Ordering::Relaxed) {
        0 => None,
        value => Some(value as i64),
    };
    let live = crate::config_live_reload::current();
    let enabled = settings::resolve_with_kv(
        &settings::DISPATCH_GATE_ENABLED,
        enabled_override,
        live.as_deref(),
    );
    let danger = settings::resolve_with_kv(
        &settings::DISPATCH_GATE_DANGER_PCT,
        danger_override,
        live.as_deref(),
    );
    DispatchGateDiagnostics {
        enabled: enabled.value,
        enabled_source: enabled.source,
        danger_pct: danger.value,
        danger_pct_source: danger.source,
        evaluations: GATE_EVALUATIONS.load(Ordering::Relaxed),
        deferrals: GATE_DEFERRALS.load(Ordering::Relaxed),
        bypasses: GATE_BYPASSES.load(Ordering::Relaxed),
        providers_tracked,
        last_defer_at,
    }
}

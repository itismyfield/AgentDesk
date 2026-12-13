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
/// Unix-seconds timestamp of the last `defer` decision (0 == never).
static LAST_DEFER_AT: AtomicU64 = AtomicU64::new(0);

/// Aggregate, credential-free diagnostics for `/api/health/detail`. Counts are
/// process-lifetime, in-memory only (no DB, no token data).
#[derive(Debug, Clone, Serialize)]
pub struct DispatchGateDiagnostics {
    pub enabled: bool,
    /// Layer that supplied `enabled`: `kv_override`, `yaml` or `default`.
    pub enabled_source: SettingSource,
    pub danger_pct: u64,
    pub danger_pct_source: SettingSource,
    pub evaluations: u64,
    pub deferrals: u64,
    pub bypasses: u64,
    /// Number of providers currently held in the in-memory pressure snapshot.
    pub providers_tracked: usize,
    /// Unix-seconds of the most recent defer decision, when one has occurred.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_defer_at: Option<i64>,
}

/// Resolve the provider for `agent_id` from the in-memory snapshot. Returns
/// `None` when the snapshot has not been populated yet or the agent is unknown
/// (caller fails open). No DB query.
pub fn resolve_agent_provider(agent_id: &str) -> Option<String> {
    let lock = agent_provider_map();
    lock.read()
        .unwrap_or_else(|p| p.into_inner())
        .get(agent_id)
        .cloned()
}

/// Hot-path entry point used by auto-queue activation. Performs an O(1),
/// lock-cheap, DB-free evaluation for the given agent and records diagnostics.
///
/// Resolves the enable flag and gate danger threshold from the YAML live config
/// snapshot only. Prefer [`evaluate_agent_provider_pressure_with_overrides`] on
/// the activation path so a toggle persisted via `PUT
/// /api/settings/runtime-config` (which lands in `kv_meta`, not the YAML
/// snapshot) is honored at runtime.
///
/// Fails open on every ambiguity: gate disabled, unresolved provider, missing /
/// stale / malformed / unsupported / unknown telemetry all return `Allow`.
///
/// The activation path now calls
/// [`evaluate_agent_provider_pressure_with_overrides`] directly (to honor the
/// persisted runtime-config). This YAML-only convenience entry point is retained
/// as the stable public API used by the unit tests and any future caller that
/// has no persisted overrides to pass.
pub fn evaluate_agent_provider_pressure(agent_id: &str, now: i64) -> ProviderPressureDecision {
    evaluate_agent_provider_pressure_with_overrides(agent_id, now, None, None, None)
}

/// Hot-path entry point with explicit, caller-resolved overrides for the
/// gate-enabled flag and the gate danger threshold.
///
/// The activation path passes the values it read from the **persisted
/// runtime-config** (`kv_meta`) so the dashboard/API rollback switch (and a
/// persisted danger-threshold change) actually take effect at runtime — the
/// persisted value never reaches `config_live_reload::current()`, so reading the
/// YAML snapshot alone would silently ignore an API toggle. Each override falls
/// back to the YAML snapshot value (then the compiled default) when `None`.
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

/// Record that a manual/force dispatch path intentionally bypassed the gate
/// (REQ-005). In-memory counter only; never blocks the bypass.
///
/// In P0 the gate is wired ONLY into auto-queue activation, so manual and
/// direct dispatch paths bypass it implicitly by never calling the evaluator —
/// their behavior is unchanged (REQ-005). This function is the stable
/// accounting surface a later opt-in hard-block PR will call from those paths to
/// annotate an explicit bypass; it is exposed and tested now so the diagnostics
/// contract is stable. Intentionally unwired in P0 (mirrors the codebase's
/// existing intentional-but-unwired infra convention).
pub fn record_gate_bypass() {
    GATE_BYPASSES.fetch_add(1, Ordering::Relaxed);
}

/// Build the credential-free diagnostics block for `/api/health/detail`.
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

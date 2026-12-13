pub mod admission;
pub(crate) mod auth_profiles;
pub mod policy;
pub mod pressure;
pub mod snapshots;

#[cfg(test)]
mod tests {
    use super::{admission::*, auth_profiles, policy::*, pressure::*, snapshots::*};
    use crate::services::settings::{self, SettingSource};
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::{OnceLock, atomic::Ordering};

    fn snap(
        max_util: Option<u64>,
        reset: Option<i64>,
        fetched_at: i64,
        unsupported: bool,
        malformed: bool,
    ) -> ProviderPressureSnapshot {
        ProviderPressureSnapshot {
            max_utilization_pct: max_util,
            busy_reset_at: reset,
            pressure_buckets: max_util
                .map(|utilization_pct| {
                    vec![PressureBucketSnapshot {
                        utilization_pct,
                        reset_at: reset,
                    }]
                })
                .unwrap_or_default(),
            fetched_at,
            unsupported,
            malformed,
        }
    }

    // TEST-001: pure evaluator reason codes ---------------------------------

    #[test]
    fn missing_row_allows_no_telemetry() {
        let decision = evaluate_provider_pressure("claude", None, 95, 600, 1_000);
        assert_eq!(decision.verdict, PressureVerdict::Allow);
        assert_eq!(decision.reason_code, PressureReasonCode::NoTelemetry);
    }

    #[test]
    fn fresh_below_danger_allows() {
        let s = snap(Some(40), Some(2_000), 1_000, false, false);
        let decision = evaluate_provider_pressure("claude", Some(&s), 95, 600, 1_100);
        assert_eq!(decision.verdict, PressureVerdict::Allow);
        assert_eq!(decision.reason_code, PressureReasonCode::BelowDanger);
        assert_eq!(decision.utilization_pct, Some(40));
    }

    #[test]
    fn fresh_danger_defers_with_reset_hint() {
        let s = snap(Some(97), Some(5_555), 1_000, false, false);
        let decision = evaluate_provider_pressure("claude", Some(&s), 95, 600, 1_100);
        assert_eq!(decision.verdict, PressureVerdict::Defer);
        assert_eq!(decision.reason_code, PressureReasonCode::DangerThreshold);
        assert_eq!(decision.utilization_pct, Some(97));
        assert_eq!(decision.estimated_reset_at, Some(5_555));
    }

    #[test]
    fn at_threshold_defers() {
        let s = snap(Some(95), None, 1_000, false, false);
        let decision = evaluate_provider_pressure("codex", Some(&s), 95, 600, 1_050);
        assert_eq!(decision.verdict, PressureVerdict::Defer);
    }

    #[test]
    fn stale_row_allows_even_if_over_danger() {
        // fetched far in the past -> stale -> fail open.
        let s = snap(Some(99), Some(2_000), 1_000, false, false);
        let decision = evaluate_provider_pressure("claude", Some(&s), 95, 600, 5_000);
        assert_eq!(decision.verdict, PressureVerdict::Allow);
        assert_eq!(decision.reason_code, PressureReasonCode::StaleTelemetry);
        assert_eq!(decision.cache_age_sec, Some(4_000));
    }

    #[test]
    fn unsupported_provider_allows() {
        let s = snap(None, None, 1_000, true, false);
        let decision = evaluate_provider_pressure("opencode", Some(&s), 95, 600, 1_050);
        assert_eq!(decision.verdict, PressureVerdict::Allow);
        assert_eq!(
            decision.reason_code,
            PressureReasonCode::UnsupportedProvider
        );
    }

    #[test]
    fn malformed_row_allows() {
        let s = snap(None, None, 1_000, false, true);
        let decision = evaluate_provider_pressure("claude", Some(&s), 95, 600, 1_050);
        assert_eq!(decision.verdict, PressureVerdict::Allow);
        assert_eq!(decision.reason_code, PressureReasonCode::MalformedTelemetry);
    }

    #[test]
    fn unknown_utilization_allows() {
        // Row is fresh & well-formed but carries no utilization (Gemini-like).
        let s = snap(None, None, 1_000, false, false);
        let decision = evaluate_provider_pressure("gemini", Some(&s), 95, 600, 1_050);
        assert_eq!(decision.verdict, PressureVerdict::Allow);
        assert_eq!(decision.reason_code, PressureReasonCode::UnknownUtilization);
    }

    // TEST-001: payload -> snapshot derivation ------------------------------

    #[test]
    fn pressure_snapshot_ignores_antigravity_usage() {
        let now = 1_000;
        let payloads = ["claude", "antigravity"].map(|provider| {
            json!({
                "provider": provider,
                "profile_id": "default",
                "fetched_at": now,
                "buckets": [{"name": "5h Gemini", "limit": 100, "used": 100, "remaining": 0, "reset": 2_000}],
            })
        });
        let pressure = pressure_snapshot_from_payloads(&payloads);

        assert!(pressure.contains_key(&auth_profiles::account_key("claude", "default")));
        assert!(!pressure.contains_key(&auth_profiles::account_key("antigravity", "default")));
    }

    #[test]
    fn snapshot_from_claude_percent_buckets() {
        let payload = json!({
            "provider": "claude",
            "fetched_at": 1_000,
            "unsupported": false,
            "buckets": [
                {"name": "5h", "limit": 100, "used": 30, "remaining": 70, "reset": 2_000},
                {"name": "7d", "limit": 100, "used": 97, "remaining": 3, "reset": 9_000},
            ],
        });
        let (provider, snapshot) = snapshot_from_provider_payload(&payload).unwrap();
        assert_eq!(provider, "claude");
        assert_eq!(snapshot.max_utilization_pct, Some(97));
        assert_eq!(snapshot.busy_reset_at, Some(9_000));
        assert_eq!(snapshot.pressure_buckets.len(), 2);
        assert!(!snapshot.malformed);
    }

    #[test]
    fn snapshot_keeps_latest_reset_for_tied_max_buckets() {
        let payload = json!({
            "provider": "claude",
            "fetched_at": 1_000,
            "unsupported": false,
            "buckets": [
                {"name": "5h", "limit": 100, "used": 100, "remaining": 0, "reset": 2_000},
                {"name": "7d", "limit": 100, "used": 100, "remaining": 0, "reset": 9_000},
            ],
        });
        let (_, snapshot) = snapshot_from_provider_payload(&payload).unwrap();
        assert_eq!(snapshot.max_utilization_pct, Some(100));
        assert_eq!(snapshot.busy_reset_at, Some(9_000));
    }

    #[test]
    fn snapshot_floors_fractional_utilization_below_full() {
        let payload = json!({
            "provider": "claude",
            "fetched_at": 1_000,
            "unsupported": false,
            "buckets": [
                {"name": "5h", "limit": 100, "used": 100, "remaining": 0, "utilization": 99.5, "reset": 2_000},
            ],
        });
        let (_, snapshot) = snapshot_from_provider_payload(&payload).unwrap();
        assert_eq!(snapshot.max_utilization_pct, Some(99));
    }

    #[test]
    fn snapshot_from_gemini_quota_buckets_is_unknown() {
        // Gemini buckets are quota-only (used == 0, limit != 100) -> no usable
        // utilization signal -> malformed/unknown -> fail open.
        let payload = json!({
            "provider": "gemini",
            "fetched_at": 1_000,
            "unsupported": false,
            "buckets": [
                {"name": "rpm", "limit": 60, "used": 0, "remaining": 60, "reset": 0},
                {"name": "rpd", "limit": 1000, "used": 0, "remaining": 1000, "reset": 0},
            ],
        });
        let (provider, snapshot) = snapshot_from_provider_payload(&payload).unwrap();
        assert_eq!(provider, "gemini");
        assert_eq!(snapshot.max_utilization_pct, None);
        assert!(snapshot.malformed);
    }

    #[test]
    fn snapshot_from_unsupported_provider() {
        let payload = json!({
            "provider": "opencode",
            "fetched_at": 1_000,
            "unsupported": true,
            "buckets": [],
        });
        let (provider, snapshot) = snapshot_from_provider_payload(&payload).unwrap();
        assert_eq!(provider, "opencode");
        assert!(snapshot.unsupported);
    }

    #[test]
    fn snapshot_missing_buckets_is_malformed() {
        let payload = json!({"provider": "claude", "fetched_at": 1_000, "unsupported": false});
        let (_, snapshot) = snapshot_from_provider_payload(&payload).unwrap();
        assert!(snapshot.malformed);
    }

    #[test]
    fn decision_serializes_with_stable_field_names() {
        let s = snap(Some(97), Some(5_555), 1_000, false, false);
        let decision = evaluate_provider_pressure("claude", Some(&s), 95, 600, 1_100);
        let value = serde_json::to_value(&decision).unwrap();
        assert_eq!(value["verdict"], json!("defer"));
        assert_eq!(value["reason_code"], json!("danger_threshold"));
        assert_eq!(value["provider"], json!("claude"));
        assert_eq!(value["utilization_pct"], json!(97));
        assert_eq!(value["danger_pct"], json!(95));
        assert_eq!(value["estimated_reset_at"], json!(5_555));
    }

    // ── Hot-path + rollback/disable tests (REQ-002, REQ-003, REQ-005,
    //    REQ-006) using the process-global config + snapshots ──────────────

    /// Serializes tests that mutate the process-global `config_live_reload`
    /// snapshot and the dispatch-gate snapshots so they do not race the parallel
    /// test runner.
    pub(super) fn global_gate_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    /// Installs a live config snapshot for the gate tests. `danger` drives the
    /// GATE-specific threshold (`dispatch_rate_limit_gate_danger_pct`) — NOT the
    /// dashboard `rate_limit_danger_pct` — since that is what the gate reads.
    pub(super) fn install_runtime(enabled: Option<bool>, danger: Option<u64>, stale: Option<u64>) {
        let mut config = crate::config::Config::default();
        config.runtime.dispatch_rate_limit_gate_enabled = enabled;
        config.runtime.dispatch_rate_limit_gate_danger_pct =
            danger.map(|value| value.min(u8::MAX as u64) as u8);
        config.runtime.rate_limit_stale_sec = stale;
        crate::config_live_reload::install(config);
    }

    #[test]
    fn gate_defers_when_provider_in_danger() {
        let _guard = global_gate_test_guard();
        install_runtime(Some(true), Some(95), Some(600));
        let now = 10_000;
        set_agent_provider_snapshot(HashMap::from([(
            "agent-x".to_string(),
            "claude".to_string(),
        )]));
        set_provider_pressure_snapshot(HashMap::from([(
            "claude".to_string(),
            snap(Some(99), Some(20_000), now - 10, false, false),
        )]));

        let decision = evaluate_agent_provider_pressure("agent-x", now);
        assert_eq!(decision.verdict, PressureVerdict::Defer);
        assert_eq!(decision.reason_code, PressureReasonCode::DangerThreshold);
        assert_eq!(decision.provider.as_deref(), Some("claude"));
    }

    #[test]
    fn rollback_disabling_gate_resumes_dispatch_for_blocked_entry() {
        // REQ-003 / TSK-P0-007: a provider in danger that would defer with the
        // gate enabled must ALLOW the moment the gate is disabled — proving the
        // disable flag cleanly resumes dispatch without any partial-block state.
        let _guard = global_gate_test_guard();
        let now = 10_000;
        set_agent_provider_snapshot(HashMap::from([(
            "agent-y".to_string(),
            "codex".to_string(),
        )]));
        set_provider_pressure_snapshot(HashMap::from([(
            "codex".to_string(),
            snap(Some(99), Some(20_000), now - 10, false, false),
        )]));

        // Enabled -> defer.
        install_runtime(Some(true), Some(95), Some(600));
        assert_eq!(
            evaluate_agent_provider_pressure("agent-y", now).verdict,
            PressureVerdict::Defer
        );

        // Disabled (rollback) -> allow, with the gate_disabled reason code.
        install_runtime(Some(false), Some(95), Some(600));
        let resumed = evaluate_agent_provider_pressure("agent-y", now);
        assert_eq!(resumed.verdict, PressureVerdict::Allow);
        assert_eq!(resumed.reason_code, PressureReasonCode::GateDisabled);
    }

    #[test]
    fn lowering_danger_threshold_below_utilization_resumes_dispatch() {
        // REQ-003 / TSK-P0-007 alternate disable path: same blocked entry
        // resumes when the danger threshold is raised above the observed
        // utilization (here we lower utilization by raising the bar to 100 while
        // util is 99 -> below danger -> allow).
        let _guard = global_gate_test_guard();
        let now = 10_000;
        set_agent_provider_snapshot(HashMap::from([(
            "agent-z".to_string(),
            "claude".to_string(),
        )]));
        set_provider_pressure_snapshot(HashMap::from([(
            "claude".to_string(),
            snap(Some(99), None, now - 10, false, false),
        )]));

        install_runtime(Some(true), Some(95), Some(600));
        assert_eq!(
            evaluate_agent_provider_pressure("agent-z", now).verdict,
            PressureVerdict::Defer
        );

        install_runtime(Some(true), Some(100), Some(600));
        let resumed = evaluate_agent_provider_pressure("agent-z", now);
        assert_eq!(resumed.verdict, PressureVerdict::Allow);
        assert_eq!(resumed.reason_code, PressureReasonCode::BelowDanger);
    }

    #[test]
    fn default_when_gate_flag_unset_is_enabled() {
        // REQ-003 + JOB-1: None gate flag defaults to ON (gate enabled) and the
        // gate danger threshold defaults to 100 (defer only when a provider is
        // fully rate-limited), so a fully-utilized provider still defers by
        // default.
        let _guard = global_gate_test_guard();
        let now = 10_000;
        set_agent_provider_snapshot(HashMap::from([(
            "agent-d".to_string(),
            "claude".to_string(),
        )]));
        set_provider_pressure_snapshot(HashMap::from([(
            "claude".to_string(),
            snap(Some(100), None, now - 10, false, false),
        )]));
        install_runtime(None, None, None);
        assert!(live_setting(&settings::DISPATCH_GATE_ENABLED, None).value);
        assert_eq!(
            live_setting(&settings::DISPATCH_GATE_DANGER_PCT, None).value,
            DEFAULT_DANGER_PCT
        );
        assert_eq!(DEFAULT_DANGER_PCT, 100);
        assert_eq!(
            evaluate_agent_provider_pressure("agent-d", now).verdict,
            PressureVerdict::Defer
        );
    }

    #[test]
    fn default_gate_threshold_does_not_defer_below_full() {
        // JOB-1: at the default gate threshold (100), a provider at 99% (which
        // the dashboard would color "danger" at 95) must NOT defer — the gate
        // only holds entries when the provider is fully rate-limited.
        let _guard = global_gate_test_guard();
        let now = 10_000;
        set_agent_provider_snapshot(HashMap::from([(
            "agent-d99".to_string(),
            "claude".to_string(),
        )]));
        set_provider_pressure_snapshot(HashMap::from([(
            "claude".to_string(),
            snap(Some(99), None, now - 10, false, false),
        )]));
        install_runtime(Some(true), None, Some(600));
        let decision = evaluate_agent_provider_pressure("agent-d99", now);
        assert_eq!(decision.verdict, PressureVerdict::Allow);
        assert_eq!(decision.reason_code, PressureReasonCode::BelowDanger);
        assert_eq!(decision.danger_pct, 100);
    }

    #[test]
    fn unresolved_agent_provider_fails_open() {
        // REQ-006: an agent with no provider binding in the snapshot allows.
        let _guard = global_gate_test_guard();
        install_runtime(Some(true), Some(95), Some(600));
        set_agent_provider_snapshot(HashMap::new());
        let decision = evaluate_agent_provider_pressure("unknown-agent", 10_000);
        assert_eq!(decision.verdict, PressureVerdict::Allow);
        assert_eq!(decision.reason_code, PressureReasonCode::ProviderUnresolved);
    }

    #[test]
    fn bypass_counter_increments() {
        // REQ-005: explicit bypass accounting surface increments the counter
        // without affecting verdicts.
        let _guard = global_gate_test_guard();
        let before = GATE_BYPASSES.load(Ordering::Relaxed);
        record_gate_bypass();
        assert_eq!(GATE_BYPASSES.load(Ordering::Relaxed), before + 1);
    }

    // P2 review fix — expired reset window must not keep deferring on stale
    // utilization.
    #[test]
    fn over_danger_but_reset_in_past_allows_as_stale() {
        // Fresh row (within stale window), utilization above danger, but the
        // busiest bucket's reset timestamp is already in the past -> the pressure
        // window has expired -> allow (stale), do not hold the entry pending.
        let s = snap(Some(100), Some(900), 1_000, false, false);
        let decision = evaluate_provider_pressure("claude", Some(&s), 100, 600, 1_100);
        assert_eq!(decision.verdict, PressureVerdict::Allow);
        assert_eq!(decision.reason_code, PressureReasonCode::StaleTelemetry);
        assert_eq!(decision.utilization_pct, Some(100));
        assert_eq!(decision.estimated_reset_at, Some(900));
    }

    #[test]
    fn over_danger_with_reset_in_future_still_defers() {
        // Same as above but the reset is in the future -> the pressure window is
        // still open -> defer.
        let s = snap(Some(100), Some(5_000), 1_000, false, false);
        let decision = evaluate_provider_pressure("claude", Some(&s), 100, 600, 1_100);
        assert_eq!(decision.verdict, PressureVerdict::Defer);
        assert_eq!(decision.reason_code, PressureReasonCode::DangerThreshold);
    }

    #[test]
    fn over_danger_without_reset_still_defers() {
        // No reset timestamp at all -> cannot prove the window expired -> defer.
        let s = snap(Some(100), None, 1_000, false, false);
        let decision = evaluate_provider_pressure("claude", Some(&s), 100, 600, 1_100);
        assert_eq!(decision.verdict, PressureVerdict::Defer);
    }

    #[test]
    fn diagnostics_report_the_layer_of_each_setting() {
        let _guard = global_gate_test_guard();
        install_runtime(Some(false), None, None);
        let fallback = diagnostics_with_overrides(None, None);
        assert_eq!(
            (fallback.enabled, fallback.enabled_source),
            (false, SettingSource::Yaml)
        );
        assert_eq!(
            (fallback.danger_pct, fallback.danger_pct_source),
            (DEFAULT_DANGER_PCT, SettingSource::Default)
        );
        let persisted = diagnostics_with_overrides(Some(true), Some(80));
        assert_eq!(
            (persisted.enabled, persisted.enabled_source),
            (true, SettingSource::KvOverride)
        );
        assert_eq!(
            (persisted.danger_pct, persisted.danger_pct_source),
            (80, SettingSource::KvOverride)
        );
    }

    // P1 review fix — persisted runtime overrides honored.
    #[test]
    fn persisted_overrides_parse_enable_and_threshold() {
        let cfg = json!({
            "dispatchRateLimitGateEnabled": false,
            "dispatchRateLimitGateDangerPct": 80,
        });
        let (enabled, danger, stale) = persisted_runtime_overrides(Some(&cfg));
        assert_eq!(enabled, Some(false));
        assert_eq!(danger, Some(80));
        assert_eq!(stale, None);

        // Missing keys -> None (fall back to YAML/defaults).
        let (enabled, danger, stale) = persisted_runtime_overrides(Some(&json!({})));
        assert_eq!(enabled, None);
        assert_eq!(danger, None);
        assert_eq!(stale, None);

        let (enabled, danger, stale) = persisted_runtime_overrides(None);
        assert_eq!(enabled, None);
        assert_eq!(danger, None);
        assert_eq!(stale, None);
    }

    #[test]
    fn persisted_seed_defaults_fall_back_to_yaml_values() {
        let cfg = json!({
            "dispatchRateLimitGateEnabled": true,
            "dispatchRateLimitGateDangerPct": 100,
            "rateLimitStaleSec": 600,
        });
        let (enabled, danger, stale) = persisted_runtime_overrides(Some(&cfg));
        assert_eq!(enabled, None);
        assert_eq!(danger, None);
        assert_eq!(stale, None);
    }

    #[test]
    fn persisted_default_values_override_non_default_yaml_values() {
        let cfg = json!({
            "dispatchRateLimitGateEnabled": true,
            "dispatchRateLimitGateDangerPct": 100,
            "rateLimitStaleSec": 600,
            "__runtimeConfigExplicitKeys": [
                "dispatchRateLimitGateEnabled",
                "dispatchRateLimitGateDangerPct",
                "rateLimitStaleSec"
            ],
        });
        let (enabled, danger, stale) = persisted_runtime_overrides(Some(&cfg));
        assert_eq!(enabled, Some(true));
        assert_eq!(danger, Some(100));
        assert_eq!(stale, Some(600));
    }

    #[test]
    fn persisted_staleness_override_changes_defer_decision() {
        let _guard = global_gate_test_guard();
        let now = 10_000;
        set_agent_provider_snapshot(HashMap::from([(
            "agent-stale".to_string(),
            "claude".to_string(),
        )]));
        set_provider_pressure_snapshot(HashMap::from([(
            "claude".to_string(),
            snap(Some(100), Some(20_000), now - 700, false, false),
        )]));
        install_runtime(Some(true), Some(100), Some(600));

        assert_eq!(
            evaluate_agent_provider_pressure_with_overrides("agent-stale", now, None, None, None)
                .reason_code,
            PressureReasonCode::StaleTelemetry
        );

        let gated = evaluate_agent_provider_pressure_with_overrides(
            "agent-stale",
            now,
            None,
            None,
            Some(900),
        );
        assert_eq!(gated.verdict, PressureVerdict::Defer);
    }

    #[test]
    fn persisted_disable_override_resumes_dispatch_even_when_yaml_enables() {
        // The persisted runtime toggle (kv_meta) MUST win over the YAML live
        // snapshot: YAML says enabled, the persisted override says disabled ->
        // the gate must allow (rollback switch works at runtime).
        let _guard = global_gate_test_guard();
        let now = 10_000;
        set_agent_provider_snapshot(HashMap::from([(
            "agent-p".to_string(),
            "claude".to_string(),
        )]));
        set_provider_pressure_snapshot(HashMap::from([(
            "claude".to_string(),
            snap(Some(100), Some(20_000), now - 10, false, false),
        )]));
        install_runtime(Some(true), Some(100), Some(600));

        // No override -> YAML enables -> defer.
        assert_eq!(
            evaluate_agent_provider_pressure_with_overrides("agent-p", now, None, None, None)
                .verdict,
            PressureVerdict::Defer
        );
        // Persisted disable override -> allow (gate_disabled).
        let resumed = evaluate_agent_provider_pressure_with_overrides(
            "agent-p",
            now,
            Some(false),
            None,
            None,
        );
        assert_eq!(resumed.verdict, PressureVerdict::Allow);
        assert_eq!(resumed.reason_code, PressureReasonCode::GateDisabled);
    }

    #[test]
    fn persisted_threshold_override_changes_defer_decision() {
        // The persisted gate danger threshold (kv_meta) MUST win over the YAML
        // snapshot: util 99 with persisted threshold 95 -> defer; with the
        // default 100 (no override) -> allow.
        let _guard = global_gate_test_guard();
        let now = 10_000;
        set_agent_provider_snapshot(HashMap::from([(
            "agent-t".to_string(),
            "claude".to_string(),
        )]));
        set_provider_pressure_snapshot(HashMap::from([(
            "claude".to_string(),
            snap(Some(99), Some(20_000), now - 10, false, false),
        )]));
        install_runtime(Some(true), None, Some(600));

        // Default threshold (100) -> 99 below danger -> allow.
        assert_eq!(
            evaluate_agent_provider_pressure_with_overrides("agent-t", now, None, None, None)
                .verdict,
            PressureVerdict::Allow
        );
        // Persisted threshold 95 -> 99 at/above danger -> defer.
        let gated =
            evaluate_agent_provider_pressure_with_overrides("agent-t", now, None, Some(95), None);
        assert_eq!(gated.verdict, PressureVerdict::Defer);
        assert_eq!(gated.danger_pct, 95);
    }

    #[test]
    fn future_reset_on_any_dangerous_bucket_keeps_deferring() {
        let s = ProviderPressureSnapshot {
            max_utilization_pct: Some(100),
            busy_reset_at: Some(900),
            pressure_buckets: vec![
                PressureBucketSnapshot {
                    utilization_pct: 100,
                    reset_at: Some(900),
                },
                PressureBucketSnapshot {
                    utilization_pct: 96,
                    reset_at: Some(20_000),
                },
            ],
            fetched_at: 1_000,
            unsupported: false,
            malformed: false,
        };
        let decision = evaluate_provider_pressure("claude", Some(&s), 95, 600, 1_100);
        assert_eq!(decision.verdict, PressureVerdict::Defer);
        assert_eq!(decision.estimated_reset_at, Some(20_000));
    }

    // P2 review fix — fail open when the agent->provider snapshot is cleared.
    #[test]
    fn cleared_agent_provider_snapshot_fails_open() {
        let _guard = global_gate_test_guard();
        install_runtime(Some(true), Some(100), Some(600));
        let now = 10_000;
        set_agent_provider_snapshot(HashMap::from([(
            "agent-c".to_string(),
            "claude".to_string(),
        )]));
        set_provider_pressure_snapshot(HashMap::from([(
            "claude".to_string(),
            snap(Some(100), Some(20_000), now - 10, false, false),
        )]));
        // Populated mapping + full pressure -> defer.
        assert_eq!(
            evaluate_agent_provider_pressure("agent-c", now).verdict,
            PressureVerdict::Defer
        );
        // Simulate a failed agent->provider refresh clearing the stale mapping.
        clear_agent_provider_snapshot();
        let resumed = evaluate_agent_provider_pressure("agent-c", now);
        assert_eq!(resumed.verdict, PressureVerdict::Allow);
        assert_eq!(resumed.reason_code, PressureReasonCode::ProviderUnresolved);
    }
}

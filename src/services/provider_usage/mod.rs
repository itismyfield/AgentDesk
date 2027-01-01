pub mod auth_profiles;
pub mod policy;
pub mod pressure;
pub mod snapshots;

#[cfg(test)]
mod tests {
    use super::{
        auth_profiles::{profile_deferred, profile_reset},
        policy::*,
        pressure::*,
        snapshots::*,
    };
    use crate::config::test_env_lock::acquire_shared_test_env_lock;
    use crate::config_live_reload::{TestLiveGuard, test_live_guard};
    use crate::domain::provider::ProviderKind;
    use crate::services::settings::SettingSource;
    use serde_json::{Value, json};

    fn live_gate(enabled: bool, danger: Option<u8>, stale: u64) -> TestLiveGuard {
        let guard = test_live_guard(acquire_shared_test_env_lock());
        let mut config = crate::config::Config::default();
        config.runtime.dispatch_rate_limit_gate_enabled = Some(enabled);
        config.runtime.dispatch_rate_limit_gate_danger_pct = danger;
        config.runtime.rate_limit_stale_sec = Some(stale);
        crate::config_live_reload::install(config);
        guard
    }

    #[test]
    fn pressure_defers_only_on_fresh_unreset_danger() {
        let row = |provider: &str, buckets: Value| {
            let payload = json!({"provider": provider, "fetched_at": 1_000, "buckets": buckets});
            snapshot_from_provider_payload(&payload).unwrap().1
        };
        let used = |used: i64, reset: i64| json!({"limit": 100, "used": used, "reset": reset});
        for (buckets, danger, now, defers) in [
            (json!([used(40, 2_000)]), 95, 1_100, false),
            (json!([used(95, 0)]), 95, 1_050, true),
            (json!([used(97, 5_555)]), 95, 1_100, true),
            (json!([used(99, 9_000)]), 95, 5_000, false),
            (json!([used(100, 900)]), 100, 1_100, false),
            (json!([used(100, 900), used(96, 20_000)]), 95, 1_100, true),
            (json!([used(30, 2_000), used(97, 9_000)]), 97, 1_100, true),
            (
                json!([{"limit": 100, "used": 100, "remaining": 0, "utilization": 99.5}]),
                100,
                1_100,
                false,
            ),
            (
                json!([{"limit": 60, "used": 0, "remaining": 60}]),
                1,
                1_100,
                false,
            ),
            (
                json!([{"limit": 60, "used": 12, "remaining": 0}]),
                100,
                1_100,
                true,
            ),
            (Value::Null, 1, 1_100, false),
        ] {
            assert_eq!(
                row("claude", buckets.clone()).defers(danger, 600, now),
                defers,
                "{buckets} danger={danger} now={now}"
            );
        }
        let _lock = acquire_shared_test_env_lock();
        let WorkLine { pct, free_sec } = work_line();
        let week = |used: i64, left: Value| json!([{"name": "7d", "limit": 100, "used": used, "reset": left}]);
        for (buckets, stops) in [
            (week(94, json!(90_000)), false),
            (week(95, json!(90_000)), true),
            (week(95, Value::Null), true),
            (week(99, json!(1_100 + 10_800)), false),
            (week(99, json!(1_100 + 10_801)), true),
            (
                json!([{"name": "5h", "limit": 100, "used": 99, "reset": 90_000}]),
                false,
            ),
        ] {
            let stopped = row("codex", buckets.clone()).at_work_line(pct, free_sec, 600, 1_100);
            assert_eq!(stopped, stops, "{buckets}");
        }
        let unsupported = json!({"provider": "opencode", "fetched_at": 1_000, "unsupported": true,
            "buckets": [used(100, 5_000)]});
        let unsupported = snapshot_from_provider_payload(&unsupported).unwrap().1;
        assert!(!unsupported.defers(1, 600, 1_050));
        let antigravity = json!({"provider": "antigravity", "buckets": [used(100, 5_000)]});
        assert!(snapshot_from_provider_payload(&antigravity).is_none());
    }

    #[test]
    fn external_sample_yields_to_the_same_accounts_direct_sample() {
        let pressure = pressure_snapshot_from_payloads(&[
            json!({"provider":"codex","profile_id":"work","fetched_at":1_000,
                "source":"external","captured_at_millis":1_000_400,"stale_sec":1_800,
                "buckets":[{"limit":100,"used":100,"remaining":1,"utilization":99.8},
                           {"limit":100,"used":null,"remaining":null,"utilization":null}]}),
            json!({"provider":"codex","profile_id":"work","fetched_at":2_600,
                "source":"direct","buckets":[{"limit":100,"used":100,"remaining":0}]}),
            json!({"provider":"codex","fetched_at":2_600,
                "source":"direct","buckets":[{"limit":100,"used":100,"remaining":1}]}),
            json!({"provider":"claude","fetched_at":1_000,"source":"external",
                "captured_at_millis":1_000_000,"stale_sec":1_800,"available":false,
                "buckets":[{"limit":100,"used":100,"utilization":100}]}),
            json!({"provider":"claude","fetched_at":1_100,
                "source":"direct","buckets":[{"limit":100,"used":12}]}),
            json!({"provider":"codex","profile_id":"rounds","fetched_at":1_000,"source":"external",
                "captured_at_millis":1_000_000,"stale_sec":1_800,
                "buckets":[{"limit":100,"used":90,"remaining":11,"utilization":89.5,"reset":1_700},
                           {"limit":100,"used":null,"utilization":null}]}),
            json!({"provider":"codex","profile_id":"rounds","fetched_at":1_500,"source":"direct",
                "buckets":[{"limit":100,"used":12,"remaining":88}]}),
        ]);
        for (key, danger, now, defers) in [
            ("codex:work", 100, 969, true),
            ("codex:work", 100, 970, false),
            ("codex:work", 100, 2_800, false),
            ("codex:work", 100, 2_801, true),
            ("codex", 100, 2_801, false),
            ("claude", 95, 1_200, false),
            ("codex:rounds", 90, 1_699, true),
            ("codex:rounds", 90, 1_700, false),
        ] {
            assert_eq!(
                pressure[key].defers(danger, 600, now),
                defers,
                "{key}@{now}"
            );
        }
    }

    #[test]
    fn channel_switch_scope_preview_obeys_account_fallback_at_quota() {
        use crate::services::{
            org_schema::preview_resume_launch_overlay, runtime_store::org_schema_path,
        };
        let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let home = tempfile::tempdir().unwrap();
        let path = home.path().canonicalize().unwrap();
        let _home =
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &path);
        let backup = path.join(".adk/profiles/codex/test-company");
        std::fs::create_dir_all(&backup).unwrap();
        let org = org_schema_path().unwrap();
        std::fs::create_dir_all(org.parent().unwrap()).unwrap();
        let preview = |enabled: bool| {
            let schema = json!({
                "version": 1, "agents": {"test-owner": {"display_name":"Test","provider":"codex"}},
                "channels":{"by_id":{"113":{"agent":"test-owner"}}},
                "provider_auth_profiles":{"test-company":{"provider":"codex","home":backup}},
                "provider_auth_fallbacks":{"codex":{"enabled":enabled,"fallback_profile":"test-company"}}
            });
            std::fs::write(&org, serde_yaml::to_string(&schema).unwrap()).unwrap();
            preview_resume_launch_overlay(&ProviderKind::Codex, 113, Some("test-owner"), None)
                .unwrap()
                .profile_id
        };
        let now = chrono::Utc::now().timestamp();
        let prior = with_pressure(Clone::clone);
        set_provider_pressure_snapshot(pressure_snapshot_from_payloads(&[
            json!({"provider":"codex","profile_id":"default","fetched_at":now,
                "buckets":[{"limit":100,"used":100,"reset":now+3600}]}),
            json!({"provider":"codex","profile_id":"test-company","fetched_at":now,
                "buckets":[{"limit":100,"used":1,"reset":now+3600}]}),
        ]));
        let choices = [preview(true), preview(false)];
        set_provider_pressure_snapshot(prior);
        assert_eq!(choices, ["test-company", "default"]);
    }

    #[test]
    fn account_selection_follows_the_live_gate_and_never_blocks_a_launch() {
        use crate::services::provider_auth_profile::fallback::launch_account;
        let now = chrono::Utc::now().timestamp();
        let select = |channel, usage: [u64; 3], fetched_at: i64| {
            set_provider_pressure_snapshot(pressure_snapshot_from_payloads(&["a", "b", "c"].map(
                |id| {
                    let used = usage[usize::from(id.as_bytes()[0] - b'a')];
                    json!({"provider": "codex", "profile_id": id, "fetched_at": fetched_at,
                        "buckets": [{"limit": 100, "used": used, "reset": fetched_at + 10_000}]})
                },
            )));
            let accounts = ["a".into(), "b".into(), "c".into()];
            launch_account(
                &ProviderKind::Codex,
                channel,
                &accounts,
                None,
                |id| !profile_deferred(&ProviderKind::Codex, id),
                false,
            )
            .expect("a launch always gets an account")
        };
        {
            let _gate = live_gate(true, Some(90), 60);
            assert_eq!(select(9_203_101, [100, 95, 10], now), "c");
            assert_eq!(select(9_203_102, [100, 20, 10], now), "b");
            assert_eq!(select(9_203_102, [20, 95, 10], now), "a");
            assert_eq!(select(9_203_103, [95, 94, 10], now - 300), "a");
            assert_eq!(select(9_203_104, [100, 100, 100], now), "a");
        }
        let _gate = live_gate(false, Some(90), 600);
        assert_eq!(select(9_203_105, [95, 94, 10], now), "a");
    }

    #[test]
    fn unread_usage_has_no_lead_and_does_not_block_an_account() {
        use super::snapshots::profile_weekly_lead;
        let _gate = live_gate(true, Some(90), 60);
        let now = chrono::Utc::now().timestamp();
        let week = |used: u64, left: i64| {
            json!({"provider": "codex", "fetched_at": now,
                "buckets": [{"name": "7d", "limit": 100, "used": used, "reset": now + left}]})
        };
        let publish = |payload| {
            set_provider_pressure_snapshot(pressure_snapshot_from_payloads(&[payload]));
        };
        publish(week(20, 302_400));
        assert_eq!(profile_weekly_lead("codex", "default", now), Some(30.0));
        assert_eq!(profile_weekly_lead("codex", "other", now), None);
        assert_eq!(profile_weekly_lead("codex", "default", now + 61), None);
        assert_eq!(profile_reset("codex", "other", 90, now), None);
        publish(week(95, 302_400));
        assert!(profile_reset("codex", "default", 90, now).is_some());
    }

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
    fn diagnostics_report_the_layer_of_each_setting() {
        let _gate = live_gate(false, None, 600);
        let fallback = diagnostics_with_overrides(None, None, 0);
        assert_eq!(
            (fallback.enabled, fallback.enabled_source),
            (false, SettingSource::Yaml)
        );
        assert_eq!(
            (fallback.danger_pct, fallback.danger_pct_source),
            (DEFAULT_DANGER_PCT, SettingSource::Default)
        );
        let persisted = diagnostics_with_overrides(Some(true), Some(80), 0);
        assert_eq!(
            (persisted.enabled, persisted.enabled_source),
            (true, SettingSource::KvOverride)
        );
        assert_eq!(
            (persisted.danger_pct, persisted.danger_pct_source),
            (80, SettingSource::KvOverride)
        );
    }
}

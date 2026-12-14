//! Account selection for cached rate-limit pressure. Config reads happen at refresh.
use super::policy::{DEFAULT_DANGER_PCT, live_setting};
use super::pressure::{PressureCandidates, ProviderPressureDecision, evaluate_account_pressure};
use super::snapshots::pressure_map;
use crate::services::provider_auth_profile::fallback::FallbackPolicyRuntime;
use crate::services::settings;
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};
static AGENT_FALLBACKS: OnceLock<RwLock<HashMap<String, Vec<String>>>> = OnceLock::new();
static AGENT_PROFILE: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();
type PressureOverrides = (Option<bool>, Option<u64>, Option<i64>);
static AGENT_PRESSURE_OVERRIDES: OnceLock<RwLock<HashMap<String, PressureOverrides>>> =
    OnceLock::new();

fn pressure_overrides() -> &'static RwLock<HashMap<String, PressureOverrides>> {
    AGENT_PRESSURE_OVERRIDES.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Carry the activation's persisted settings into account selection on this
/// serving node. Keep YAML fallbacks live, and replace overrides on each admission.
pub(super) fn record_pressure_overrides(agent: &str, overrides: PressureOverrides) {
    pressure_overrides()
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .insert(agent.to_string(), overrides);
}

pub(super) fn selection_pressure_policy(agent: Option<&str>) -> (u64, i64) {
    let (enabled, danger, stale) = agent
        .and_then(|agent| {
            pressure_overrides()
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .get(agent)
                .copied()
        })
        .unwrap_or_default();
    let danger = if live_setting(&settings::DISPATCH_GATE_ENABLED, enabled).value {
        live_setting(&settings::DISPATCH_GATE_DANGER_PCT, danger).value
    } else {
        DEFAULT_DANGER_PCT
    };
    (
        danger,
        live_setting(&settings::RATE_LIMIT_STALE_SEC, stale).value,
    )
}
pub(super) fn account_key(provider: &str, profile_id: &str) -> String {
    if profile_id.is_empty() || profile_id == "default" {
        provider.to_string()
    } else {
        format!("{provider}:{profile_id}")
    }
}
pub(super) fn refresh_profiles(
    bindings: &std::collections::BTreeMap<String, crate::db::agents::AgentChannelBindings>,
) {
    let profiles = crate::services::provider_auth_profile::queries::list_profile_bindings();
    let primary = crate::services::provider_auth_profile::queries::provider_auth_primary_profiles();
    let catalog = crate::services::provider_auth_profile::queries::provider_auth_catalog();
    let policies =
        crate::services::provider_auth_profile::queries::provider_auth_fallback_policies();
    let mut alternatives = HashMap::new();
    let mut snapshot = HashMap::new();
    for (agent_id, binding) in bindings {
        let Some(provider) = binding.resolved_primary_provider_kind() else {
            continue;
        };
        let channel = binding.primary_channel();
        let profile = profiles
            .iter()
            .filter(|entry| entry.provider == provider.as_str())
            .find(|entry| channel.is_some() && entry.channel_id == channel)
            .or_else(|| {
                profiles.iter().find(|entry| {
                    entry.agent_id == *agent_id
                        && entry.channel_id.is_none()
                        && entry.provider == provider.as_str()
                })
            })
            .map(|entry| entry.profile_id.clone())
            .or_else(|| primary.get(provider.as_str()).cloned())
            .unwrap_or_else(|| "default".to_string());
        let candidates = policies
            .get(provider.as_str())
            .cloned()
            .unwrap_or_default()
            .candidates(&provider, &profile, &catalog)
            .into_iter()
            .skip(1)
            .filter(|id| {
                crate::services::provider_auth_profile::resolve(
                    provider.clone(),
                    Some(id),
                    None,
                    &catalog,
                )
                .is_ok()
            })
            .map(|id| account_key(provider.as_str(), &id))
            .collect();
        alternatives.insert(agent_id.clone(), candidates);
        snapshot.insert(agent_id.clone(), account_key(provider.as_str(), &profile));
    }
    pressure_overrides()
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .retain(|agent, _| snapshot.contains_key(agent));
    *AGENT_FALLBACKS
        .get_or_init(|| RwLock::new(HashMap::new()))
        .write()
        .unwrap_or_else(|p| p.into_inner()) = alternatives;
    *AGENT_PROFILE
        .get_or_init(|| RwLock::new(HashMap::new()))
        .write()
        .unwrap_or_else(|p| p.into_inner()) = snapshot;
}
pub(super) fn clear_profiles() {
    pressure_overrides()
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
    AGENT_FALLBACKS
        .get_or_init(|| RwLock::new(HashMap::new()))
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
    AGENT_PROFILE
        .get_or_init(|| RwLock::new(HashMap::new()))
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
}
pub(super) fn agent_account_key(agent_id: &str, provider: &str) -> String {
    AGENT_PROFILE
        .get_or_init(|| RwLock::new(HashMap::new()))
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .get(agent_id)
        .filter(|key| *key == provider || key.starts_with(&format!("{provider}:")))
        .cloned()
        .unwrap_or_else(|| provider.to_string())
}
/// Use the same pressure threshold as spawn, including persisted overrides.
/// Unknown usage remains eligible in both admission and account selection.
pub(super) fn evaluate_with_fallbacks(
    provider: &str,
    primary_key: &str,
    alternatives: &[String],
    map: &HashMap<String, PressureCandidates>,
    danger: u64,
    stale: i64,
    now: i64,
) -> ProviderPressureDecision {
    let primary = evaluate_account_pressure(provider, map.get(primary_key), danger, stale, now);
    if primary.verdict.is_defer() {
        for key in alternatives {
            let alternate = evaluate_account_pressure(provider, map.get(key), danger, stale, now);
            if !alternate.verdict.is_defer() {
                return alternate;
            }
        }
    }
    primary
}

pub(super) fn agent_fallback_keys(agent_id: &str) -> Vec<String> {
    AGENT_FALLBACKS
        .get_or_init(|| RwLock::new(HashMap::new()))
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .get(agent_id)
        .cloned()
        .unwrap_or_default()
}

pub(crate) fn profile_deferred(
    provider: &crate::services::provider::ProviderKind,
    profile: &str,
    agent: Option<&str>,
) -> bool {
    let (danger, stale) = selection_pressure_policy(agent);
    let map = pressure_map().read().unwrap_or_else(|p| p.into_inner());
    evaluate_account_pressure(
        provider.as_str(),
        map.get(&account_key(provider.as_str(), profile)),
        danger,
        stale,
        chrono::Utc::now().timestamp(),
    )
    .verdict
    .is_defer()
}

#[cfg(test)]
mod selection_tests;

#[cfg(test)]
mod tests {
    use super::super::pressure::pressure_snapshot_from_payloads;
    use super::*;

    #[cfg(unix)]
    #[test]
    fn refresh_uses_configured_primary_instead_of_the_available_catalog() {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let gate_guard = super::super::tests::global_gate_test_guard();
        let home = tempfile::tempdir().unwrap();
        let home_path = std::fs::canonicalize(home.path()).unwrap();
        let home_guard =
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home_path);
        let profile_home = home_path.join(".adk/profiles/codex/work");
        std::fs::create_dir_all(&profile_home).unwrap();
        let org = crate::runtime_layout::org_schema_path(&crate::config::runtime_root().unwrap());
        std::fs::create_dir_all(org.parent().unwrap()).unwrap();
        let schema = serde_json::json!({
            "version": 1,
            "agents": {},
            "provider_auth_profiles": {"work": {"provider": "codex", "home": profile_home}},
            "provider_auth_primary_profiles": {"codex": "default"},
        });
        std::fs::write(org, serde_yaml::to_string(&schema).unwrap()).unwrap();
        let bindings = std::collections::BTreeMap::from([(
            "primary-projection-agent".into(),
            crate::db::agents::AgentChannelBindings {
                provider: Some("codex".into()),
                discord_channel_cdx: Some("61018516".into()),
                ..Default::default()
            },
        )]);
        refresh_profiles(&bindings);
        assert_eq!(
            agent_account_key("primary-projection-agent", "codex"),
            "codex"
        );
        assert_eq!(
            agent_fallback_keys("primary-projection-agent"),
            ["codex:work"]
        );
        clear_profiles();
        drop(home_guard);
        drop(gate_guard);
        drop(runtime);
    }

    #[test]
    fn exhausted_primary_can_dispatch_to_backup_but_missing_or_exhausted_candidates_do_not_bypass_gate()
     {
        let pressure = pressure_snapshot_from_payloads(&[
            serde_json::json!({"provider":"codex", "profile_id":"default", "fetched_at":100, "buckets":[{"limit":100,"used":100,"reset":200}]}),
            serde_json::json!({"provider":"codex", "profile_id":"full", "fetched_at":100, "buckets":[{"limit":100,"used":100,"reset":200}]}),
            serde_json::json!({"provider":"codex", "profile_id":"ready", "fetched_at":100, "buckets":[{"limit":100,"used":10,"reset":200}]}),
        ]);
        let pressure = pressure
            .into_iter()
            .map(|(key, snapshot)| (key, PressureCandidates::direct(snapshot)))
            .collect();
        let evaluate = |keys: &[String]| {
            evaluate_with_fallbacks("codex", "codex", keys, &pressure, 90, 600, 101).verdict
        };
        assert!(evaluate(&[]).is_defer());
        assert!(evaluate(&["codex:full".into()]).is_defer());
        assert!(!evaluate(&["codex:full".into(), "codex:ready".into()]).is_defer());
        assert!(!evaluate(&["codex:unknown-usage".into()]).is_defer());
    }

    #[test]
    fn named_account_pressure_does_not_replace_default_pressure() {
        let payloads = vec![
            serde_json::json!({"provider":"codex", "profile_id":"default", "fetched_at":100, "buckets":[{"limit":100,"used":20,"reset":200}]}),
            serde_json::json!({"provider":"codex", "profile_id":"work", "fetched_at":100, "buckets":[{"limit":100,"used":100,"reset":200}]}),
        ];
        let pressure: HashMap<_, _> = pressure_snapshot_from_payloads(&payloads)
            .into_iter()
            .map(|(key, snapshot)| (key, PressureCandidates::direct(snapshot)))
            .collect();
        assert_eq!(pressure.len(), 2);
        assert!(
            !evaluate_account_pressure("codex", pressure.get("codex"), 100, 600, 101)
                .verdict
                .is_defer()
        );
        assert!(
            evaluate_account_pressure("codex", pressure.get("codex:work"), 100, 600, 101)
                .verdict
                .is_defer()
        );
    }
}

use std::num::NonZeroU64;

use super::{AgentChannel, Config};
use crate::services::provider_hosting::RuntimeMode;

/// Inspect every raw runtime, including shadowed providers and channels without usable IDs.
pub(super) fn validate(config: &Config) -> anyhow::Result<()> {
    let providers = config.providers.values().filter_map(|p| p.runtime.clone());
    let channels = config
        .agents
        .iter()
        .flat_map(|agent| agent.channels.iter())
        .filter_map(|(_, channel)| channel.runtime_mode_raw());
    if let Some(raw) = providers
        .chain(channels)
        .find(|raw| RuntimeMode::parse(raw) == Some(RuntimeMode::Retired))
    {
        anyhow::bail!(
            "runtime '{}' was removed — delete it from agentdesk.yaml",
            raw.trim()
        );
    }
    for agent in &config.agents {
        for (provider, channel) in agent.channels.iter() {
            if let AgentChannel::Detailed(binding) = channel
                && binding.e2e_cell.is_some()
                && !binding
                    .channel_id()
                    .is_some_and(|id| id.parse::<NonZeroU64>().is_ok())
            {
                tracing::warn!(
                    agent = %agent.id,
                    provider,
                    "Ignoring e2e_cell without a positive Discord channel ID"
                );
            }
        }
    }
    Ok(())
}

/// Fixtures KE·ROOT tests reuse once KRX is its own crate (KRX-TS): the removed-runtime message, the hosting
/// reset guard and the config builders. The unit tests below keep their own cases.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use crate::config::{AgentChannel, AgentChannelConfig, AgentDef, Config, ProviderConfig};
    use crate::services::provider_hosting;

    pub const REMOVED: &str = "was removed — delete it from agentdesk.yaml";

    pub struct ResetHosting;

    impl Drop for ResetHosting {
        fn drop(&mut self) {
            provider_hosting::install_provider_hosting_config(&Config::default());
        }
    }

    pub fn fixture(runtime: Option<&str>, channel: bool, provider: &str) -> Config {
        let mut config = Config::default();
        if channel {
            let mut agent: AgentDef = serde_yaml::from_str("id: fixture\nname: Fixture\n").unwrap();
            agent.channels.insert(
                provider,
                AgentChannel::Detailed(Box::new(AgentChannelConfig {
                    runtime: runtime.map(str::to_owned),
                    ..Default::default()
                })),
            );
            config.agents.push(agent);
        } else {
            config.providers.insert(
                provider.to_owned(),
                ProviderConfig {
                    runtime: runtime.map(str::to_owned),
                    ..Default::default()
                },
            );
        }
        config
    }

    pub fn write_config(path: &std::path::Path, config: &Config) {
        let mut yaml = serde_yaml::to_value(config).unwrap();
        // The config serializer omits targetless channel maps; validate their raw input too.
        for (index, agent) in config.agents.iter().enumerate() {
            let channels: std::collections::BTreeMap<_, _> = agent.channels.iter().collect();
            yaml["agents"][index]["channels"] = serde_yaml::to_value(channels).unwrap();
        }
        std::fs::write(path, serde_yaml::to_string(&yaml).unwrap()).unwrap();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::test_support::{ResetHosting, fixture, write_config};
    use crate::config::{AgentChannel, AgentChannelConfig, Config};
    use crate::services::provider::ProviderKind;
    use crate::services::provider_hosting::{self, ProviderSessionDriver};

    #[test]
    fn load_preserves_explicit_e2e_cell_channel_markers() {
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("candidate.yaml");
        let mut yaml = serde_yaml::to_value(Config::default()).unwrap();
        for (channel, marker) in [
            ("{id: '42', e2e_cell: true}", Some(true)),
            ("{id: '42', e2e_cell: false}", Some(false)),
            ("{id: '42', name: adk-fixture-e2e}", None),
            ("{name: adk-fixture-e2e, e2e_cell: true}", Some(true)),
        ] {
            yaml["agents"] = serde_yaml::from_str(&format!(
                "[{{id: fixture, name: Fixture, channels: {{claude: {channel}}}}}]"
            ))
            .unwrap();
            std::fs::write(&path, serde_yaml::to_string(&yaml).unwrap()).unwrap();
            let config = crate::config::load_from_path(&path).unwrap();
            let Some(AgentChannel::Detailed(binding)) = config.agents[0].channels.get("claude")
            else {
                panic!("expected a detailed binding for {channel}");
            };
            assert_eq!(binding.e2e_cell, marker, "{channel}");
            let serialized = serde_yaml::to_value(binding).unwrap();
            assert_eq!(
                serialized
                    .get("e2e_cell")
                    .and_then(serde_yaml::Value::as_bool),
                marker
            );
        }
    }

    #[test]
    fn strict_load_preserves_supported_unknown_and_legacy_selection() {
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _lock = provider_hosting::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _reset = ResetHosting;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("candidate.yaml");
        for channel in [false, true] {
            for legacy in [false, true] {
                for runtime in [None, Some(" TuI "), Some("unknown-runtime")] {
                    let mut config = fixture(runtime, channel, "claude");
                    config
                        .providers
                        .entry("claude".to_owned())
                        .or_default()
                        .tui_hosting = Some(legacy);
                    if channel {
                        config.agents[0].channels.insert(
                            "claude",
                            AgentChannel::Detailed(Box::new(AgentChannelConfig {
                                id: Some("42".to_owned()),
                                runtime: runtime.map(str::to_owned),
                                ..Default::default()
                            })),
                        );
                    }
                    write_config(&path, &config);
                    let loaded = crate::config::load_from_path(&path).unwrap();
                    provider_hosting::install_provider_hosting_config(&loaded);
                    let selection =
                        provider_hosting::resolve_provider_session_selection_with_channel(
                            &ProviderKind::Claude,
                            true,
                            Some(42),
                        );
                    let tui = runtime == Some(" TuI ") || legacy;
                    assert_eq!(selection.requested_tui_hosting, tui, "{runtime:?}");
                    assert_eq!(
                        selection.driver,
                        if tui {
                            ProviderSessionDriver::TuiHosting
                        } else {
                            ProviderSessionDriver::LegacyPrompt
                        }
                    );
                }
            }
        }
    }

    #[test]
    fn strict_load_rejects_pipe_aliases_and_defaults_managed_providers_to_tui() {
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _lock = provider_hosting::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _reset = ResetHosting;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("candidate.yaml");
        for channel in [false, true] {
            for raw in ["pipe", " Legacy ", "legacy_prompt", "legacy-prompt"] {
                write_config(&path, &fixture(Some(raw), channel, "codex"));
                let error = crate::config::load_from_path(&path).unwrap_err();
                let expected = format!("runtime '{}' was removed", raw.trim());
                assert!(format!("{error:#}").contains(&expected), "{error:#}");
            }
            for provider in [ProviderKind::Claude, ProviderKind::Codex] {
                let mut config = fixture(None, channel, provider.as_str());
                if let Some(agent) = config.agents.first_mut() {
                    agent.channels.insert(
                        provider.as_str(),
                        AgentChannel::Detailed(Box::new(AgentChannelConfig {
                            id: Some("42".to_owned()),
                            ..Default::default()
                        })),
                    );
                }
                write_config(&path, &config);
                let loaded = crate::config::load_from_path(&path).unwrap();
                provider_hosting::install_provider_hosting_config(&loaded);
                let selection = provider_hosting::resolve_provider_session_selection_with_channel(
                    &provider,
                    true,
                    Some(42),
                );
                assert_eq!(selection.driver, ProviderSessionDriver::TuiHosting);
            }
        }
    }
}

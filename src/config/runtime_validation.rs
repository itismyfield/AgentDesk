use super::Config;
use crate::services::provider_hosting::RuntimeMode;

/// Inspect every raw runtime, including shadowed providers and channels without usable IDs.
pub(super) fn validate(config: &Config) -> anyhow::Result<()> {
    let providers = config
        .providers
        .values()
        .filter_map(|provider| provider.runtime.as_deref().and_then(RuntimeMode::parse));
    let channels = config
        .agents
        .iter()
        .flat_map(|agent| agent.channels.iter())
        .filter_map(|(_, channel)| {
            channel
                .runtime_mode_raw()
                .and_then(|raw| RuntimeMode::parse(&raw))
        });
    if providers
        .chain(channels)
        .any(|mode| mode == RuntimeMode::Retired)
    {
        anyhow::bail!("runtime 'claude-e' was removed — delete it from agentdesk.yaml");
    }
    Ok(())
}

/// Fixtures KE·ROOT tests reuse once KRX is its own crate (KRX-TS): the removed-runtime message, the hosting
/// reset guard and the config builders. The unit tests below keep their own cases.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use crate::config::{AgentChannel, AgentChannelConfig, AgentDef, Config, ProviderConfig};
    use crate::services::provider_hosting;

    pub const REMOVED: &str = "runtime 'claude-e' was removed — delete it from agentdesk.yaml";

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
    use crate::config::{AgentChannel, AgentChannelConfig};
    use crate::services::provider::ProviderKind;
    use crate::services::provider_hosting::{self, ProviderSessionDriver};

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
                for runtime in [None, Some("pipe"), Some(" TuI "), Some("unknown-runtime")] {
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
                    let tui = match runtime {
                        Some("pipe") => false,
                        Some(" TuI ") => true,
                        _ => legacy,
                    };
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
}

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use anyhow::{Result, ensure};

use crate::domain::runtime_handoff::RuntimeHandoffKind;

use super::runtime_settings::Site;
use super::{AgentChannelConfig, Config, RuntimeMode, TuiOConfig};

pub(super) fn validate(config: &Config) -> anyhow::Result<()> {
    if let Some(pct) = config.runtime.work_line_pct {
        anyhow::ensure!(
            (1..=100).contains(&pct),
            "runtime.work_line_pct must be 1..=100"
        );
    }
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
            if channel.e2e_cell.is_some()
                && !channel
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
    config.decision_gate.validate()?;
    validate_writer(config)?.validate_remote_agents(config)
}

pub fn tui_o_of(config: &Config) -> &TuiOConfig {
    TuiOConfig::or_default(config.tui_o.as_ref())
}

impl Config {
    pub(crate) fn configured_channels(&self) -> BTreeSet<u64> {
        let writer = &tui_o_of(self).writer;
        if !writer.all_tui() {
            return writer.channels.clone();
        }
        selected_kinds(self, false)
            .map(|kinds| kinds.into_keys().collect())
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedChannelKind {
    Tui(RuntimeHandoffKind),
    Agy,
}

fn selected_kinds(config: &Config, warn: bool) -> Result<BTreeMap<u64, SelectedChannelKind>> {
    let writer = &tui_o_of(config).writer;
    if writer.all_tui.is_none() && writer.all_tui() {
        let kinds = all_tui_kinds(config).and_then(|kinds| {
            sites(config, &kinds.keys().copied().collect())?;
            Ok(kinds)
        });
        return Ok(kinds.unwrap_or_else(|error| {
            if warn {
                tracing::warn!(target: "adk_runtime::services::tui_o::channel_policy", %error, "[tui_o] default writer selection is off on this node");
            }
            BTreeMap::new()
        }));
    }
    if writer.all_tui() {
        ensure!(
            writer.channels.is_empty(),
            "tui_o.writer.all_tui cannot be combined with a non-empty tui_o.writer.channels"
        );
        return all_tui_kinds(config);
    }
    ensure!(
        !writer.channels.contains(&0),
        "tui_o.writer.channels rejects channel 0"
    );
    listed_kinds(config, "tui_o.writer.channels", &writer.channels)
}

fn tui_kind(
    config: &Config,
    key: &str,
    id: u64,
    channel_provider: &str,
    channel: &AgentChannelConfig,
) -> Result<std::result::Result<SelectedChannelKind, String>> {
    let provider = channel
        .provider()
        .unwrap_or_else(|| channel_provider.to_owned());
    let provider = provider.trim().to_ascii_lowercase();
    let kind = match provider.as_str() {
        "claude" => RuntimeHandoffKind::ClaudeTui,
        "codex" => RuntimeHandoffKind::CodexTui,
        "antigravity" | "agy" => return Ok(Ok(SelectedChannelKind::Agy)),
        _ => {
            return Ok(Err(format!(
                "{key}: channel {id} has non-TUI provider {provider}"
            )));
        }
    };
    let mut provider_configs = config
        .providers
        .iter()
        .filter(|(key, _)| key.trim().eq_ignore_ascii_case(&provider));
    let provider_config = provider_configs.next().map(|(_, value)| value);
    ensure!(
        provider_configs.next().is_none(),
        "{key}: channel {id} has ambiguous provider settings"
    );
    let channel_runtime = channel.runtime_mode_raw();
    let raw_runtime = channel_runtime
        .as_deref()
        .or_else(|| provider_config.and_then(|config| config.runtime.as_deref()));
    let tui = match raw_runtime {
        Some(raw) => {
            let mode = RuntimeMode::parse(raw)
                .ok_or_else(|| anyhow::anyhow!("{key}: channel {id} has invalid runtime {raw}"))?;
            mode == RuntimeMode::Tui
        }
        None => channel
            .tui_hosting()
            .or_else(|| provider_config.and_then(|config| config.tui_hosting))
            .unwrap_or_else(|| crate::config::default_provider_tui_hosting(&provider)),
    };
    Ok(if tui {
        Ok(SelectedChannelKind::Tui(kind))
    } else {
        Err(format!("{key}: channel {id} is not TUI"))
    })
}

pub(crate) fn agent_bindings(
    config: &Config,
) -> impl Iterator<Item = (u64, &str, &AgentChannelConfig, Option<&str>)> {
    config.agents.iter().flat_map(|agent| {
        agent
            .channels
            .iter()
            .filter_map(move |(provider, channel)| {
                let id = channel.channel_id()?.parse::<u64>().ok()?;
                let home = normalized_id(channel.o_home.as_deref())
                    .or_else(|| normalized_id(agent.o_home.as_deref()));
                Some((id, provider, channel, home))
            })
    })
}

pub(crate) fn normalized_id(id: Option<&str>) -> Option<&str> {
    id.map(str::trim).filter(|id| !id.is_empty())
}

fn listed_kinds(
    config: &Config,
    key: &str,
    channels: &BTreeSet<u64>,
) -> Result<BTreeMap<u64, SelectedChannelKind>> {
    let kinds = registered_kinds(config, key, channels)?;
    for id in channels {
        ensure!(
            kinds.contains_key(id),
            "{key}: channel {id} is not registered"
        );
    }
    Ok(kinds)
}

pub(crate) fn registered_kinds(
    config: &Config,
    key: &str,
    channels: &BTreeSet<u64>,
) -> Result<BTreeMap<u64, SelectedChannelKind>> {
    let mut kinds = BTreeMap::new();
    for (id, channel_provider, channel, _) in agent_bindings(config) {
        if !channels.contains(&id) {
            continue;
        }
        let kind =
            tui_kind(config, key, id, channel_provider, channel)?.map_err(anyhow::Error::msg)?;
        if let Some(previous) = kinds.insert(id, kind) {
            ensure!(
                previous == kind,
                "{key}: channel {id} has conflicting providers"
            );
        }
    }
    Ok(kinds)
}

fn all_tui_kinds(config: &Config) -> Result<BTreeMap<u64, SelectedChannelKind>> {
    const KEY: &str = "tui_o.writer.all_tui";
    let (mut kinds, mut skipped) = (BTreeMap::new(), BTreeSet::new());
    for (id, channel_provider, channel, _) in agent_bindings(config) {
        let Ok(kind) = tui_kind(config, KEY, id, channel_provider, channel)? else {
            skipped.insert(id);
            continue;
        };
        if let Some(previous) = kinds.insert(id, kind) {
            ensure!(
                previous == kind,
                "{KEY}: channel {id} has conflicting providers"
            );
        }
    }
    if let Some(id) = skipped.iter().find(|id| kinds.contains_key(id)) {
        anyhow::bail!("{KEY}: channel {id} has conflicting providers");
    }
    ensure!(!kinds.contains_key(&0), "{KEY} rejects channel 0");
    Ok(kinds)
}

fn sites(
    config: &Config,
    selected: &BTreeSet<u64>,
) -> Result<(Site, Option<String>, BTreeMap<u64, Site>)> {
    let cluster = &config.cluster;
    if !cluster.enabled {
        return Ok(Default::default());
    }
    let preferred = normalized_id(cluster.gateway_preferred_instance_id.as_deref());
    let local = normalized_id(cluster.instance_id.as_deref());
    let judge = |home: &str| {
        if Some(home) == local {
            Site::Home
        } else {
            Site::Foreign {
                home: home.to_owned(),
            }
        }
    };
    let mut sites = BTreeMap::new();
    for (id, provider, channel, home) in agent_bindings(config) {
        if home.is_some() && home != preferred {
            let provider = channel.provider().unwrap_or_else(|| provider.to_owned());
            ensure!(
                !matches!(
                    provider.trim().to_ascii_lowercase().as_str(),
                    "antigravity" | "agy"
                ),
                "agy channel {id} does not support non-preferred o_home"
            );
        }
        if !selected.contains(&id) {
            continue;
        }
        let Some(home) = home.or(preferred) else {
            anyhow::bail!(
                "tui_o.writer.channels needs cluster.gateway_preferred_instance_id or o_home for channel {id}"
            );
        };
        let site = judge(home);
        if let Some(previous) = sites.insert(id, site.clone()) {
            ensure!(previous == site, "channel {id} has conflicting O homes");
        }
    }
    ensure!(
        selected.is_empty() || local.is_some(),
        "tui_o.writer.channels needs cluster.instance_id"
    );
    Ok((
        preferred.map(judge).unwrap_or(Site::Unassigned),
        local.map(str::to_owned),
        sites,
    ))
}

pub(crate) struct ValidatedWriter {
    pub(crate) kinds: BTreeMap<u64, SelectedChannelKind>,
    pub(crate) dormant_channels: BTreeSet<u64>,
    pub(crate) site: Site,
    pub(crate) configured_id: Option<String>,
    pub(crate) sites: BTreeMap<u64, Site>,
}

pub(crate) fn validate_writer(config: &Config) -> Result<ValidatedWriter> {
    let kinds = selected_kinds(config, true)?;
    let all_selected: BTreeSet<u64> = kinds.keys().copied().collect();
    let dormant_channels = tui_o_of(config).writer.dormant_channels.clone();
    ensure!(
        !dormant_channels.contains(&0),
        "tui_o.writer.dormant_channels rejects channel 0"
    );
    ensure!(
        dormant_channels.is_subset(&all_selected),
        "tui_o.writer.dormant_channels must be a subset of the selected O writer channels"
    );
    let (site, configured_id, sites) = sites(config, &all_selected)?;
    Ok(ValidatedWriter {
        kinds,
        dormant_channels,
        site,
        configured_id,
        sites,
    })
}

impl ValidatedWriter {
    pub(crate) fn validate_remote_agents(&self, config: &Config) -> Result<()> {
        let remote = &config.remote_agents;
        remote.validate(config.cluster.enabled)?;
        for caller in remote.callers.values().flatten() {
            ensure!(
                config.agents.iter().any(|agent| agent.id == *caller),
                "remote_agents caller {caller} is not a configured agent"
            );
        }
        for binding in &remote.bindings {
            let channel = binding.channel_id;
            let id = channel.to_string();
            ensure!(
                !config.session_hosts.tmux_channels.contains(&id)
                    && !matches!(self.kinds.get(&channel), Some(SelectedChannelKind::Tui(_)))
                    && !config
                        .agents
                        .iter()
                        .flat_map(|agent| agent.channels.iter())
                        .any(|(_, role)| role.channel_id().as_deref() == Some(id.as_str())),
                "remote_agents channel {id} overlaps a local role, host or O writer"
            );
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use crate::config::{AgentChannelConfig, AgentDef, Config, ProviderConfig};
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
                AgentChannelConfig {
                    runtime: runtime.map(str::to_owned),
                    ..Default::default()
                },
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
    use crate::config::{AgentChannelConfig, Config};
    use crate::domain::provider::ProviderKind;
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
            let binding = config.agents[0].channels.get("claude").unwrap();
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
                            AgentChannelConfig {
                                id: Some("42".to_owned()),
                                runtime: runtime.map(str::to_owned),
                                ..Default::default()
                            },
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
                        AgentChannelConfig {
                            id: Some("42".to_owned()),
                            ..Default::default()
                        },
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

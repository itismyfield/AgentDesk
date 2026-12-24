//! Config entries that still name a removed provider. They load unchanged but never run.

use super::{AgentChannelConfig, Config};
use crate::domain::provider::retired_provider_id;

fn names_retired(raw: Option<&str>) -> bool {
    raw.and_then(retired_provider_id).is_some()
}

fn named_provider(key: &str, channel: &AgentChannelConfig) -> String {
    let provider = channel.provider().unwrap_or_else(|| key.to_owned());
    provider.trim().to_ascii_lowercase()
}

/// A binding runs as its own `provider`, else as its slot key, when that names a catalog provider.
pub fn binding_runs(key: &str, channel: &AgentChannelConfig) -> bool {
    let provider = named_provider(key, channel);
    let catalog = crate::domain::provider::provider_catalog();
    catalog
        .iter()
        .any(|entry| entry.matches_id_or_alias(&provider))
}

/// Whether config binds `channel` only through bindings that do not run.
pub fn channel_binding_stopped(config: &Config, channel: u64) -> bool {
    let bound = config.agents.iter().flat_map(|agent| agent.channels.iter());
    let mut bound = bound
        .filter(|(_, binding)| binding.channel_id().and_then(|id| id.parse().ok()) == Some(channel))
        .peekable();
    bound.peek().is_some() && bound.all(|(key, binding)| !binding_runs(key, binding))
}

/// Config paths naming a retired provider, sorted so the warning text is stable.
pub fn retired_provider_refs(config: &Config) -> Vec<String> {
    let mut refs: Vec<String> = config
        .providers
        .keys()
        .filter(|key| names_retired(Some(key.as_str())))
        .map(|key| format!("providers.{key}"))
        .collect();
    for agent in &config.agents {
        if names_retired(Some(agent.provider.as_str())) {
            refs.push(format!("agents.{}.provider", agent.id));
        }
        for (key, channel) in agent.channels.iter() {
            if names_retired(Some(&named_provider(key, channel))) {
                refs.push(format!("agents.{}.channels.{key}", agent.id));
            }
        }
    }
    for (name, bot) in &config.discord.bots {
        if names_retired(bot.provider.as_deref()) {
            refs.push(format!("discord.bots.{name}.provider"));
        }
    }
    if names_retired(config.onboarding.default_provider.as_deref()) {
        refs.push("onboarding.default_provider".to_string());
    }
    for (suffix, provider) in &config.onboarding.provider_suffix_map {
        if names_retired(provider.as_deref()) {
            refs.push(format!("onboarding.provider_suffix_map.{suffix}"));
        }
    }
    let capabilities = &config.cluster.capabilities;
    let worker = capabilities.get("intake_worker");
    for (path, listed) in [
        ("providers", capabilities.get("providers")),
        (
            "intake_worker.providers",
            worker.and_then(|w| w.get("providers")),
        ),
    ] {
        let listed = listed
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten();
        for id in listed.filter_map(|value| value.as_str().and_then(retired_provider_id)) {
            refs.push(format!("cluster.capabilities.{path}.{id}"));
        }
    }
    refs.sort();
    refs
}

/// Boot calls this once: a single warning lists every retired reference instead of failing boot.
pub fn warn_retired_provider_refs(config: &Config) {
    let refs = retired_provider_refs(config);
    if !refs.is_empty() {
        tracing::warn!(
            references = %refs.join(", "),
            "config names a retired provider; these entries are ignored and their bindings do not run"
        );
    }
}

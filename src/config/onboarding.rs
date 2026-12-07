use super::DiscordConfig;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Onboarding wizard / agent-factory rules. Externalizes the values that used
/// to be hardcoded inside the `project-agentfactory` Discord prompt: the
/// active Discord guild ID, the named category IDs new channels can be
/// dropped into, and the channel-name suffix → CLI provider map used by
/// dashboard / Discord wizard auto-detection. (#1110, Epic #912 Phase P6)
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct OnboardingConfig {
    /// Override for `discord.guild_id` when onboarding tooling needs to
    /// target a different guild than the runtime bots. Most setups leave
    /// this empty and reuse `discord.guild_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guild_id: Option<String>,
    /// Named Discord category IDs that the onboarding wizard / factory
    /// agent picks from when creating new channels. Keys are operator-
    /// defined labels (e.g. `dev`, `cookingheart`, `notify`). The value
    /// is the raw Discord category (channel) ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub default_categories: std::collections::BTreeMap<String, String>,
    /// Channel-name suffix → CLI provider id. Suffixes match the trailing
    /// portion of a channel name (exact match, leading `-` optional in keys).
    /// Entries overlay the registry defaults and reserved retired suffixes.
    /// Set a value to null to remove that suffix from routing.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub provider_suffix_map: std::collections::BTreeMap<String, Option<String>>,
    /// Reserved compatibility field; currently has no runtime effect.
    /// Dashboard provider-picker settings are maintained separately.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_options: Vec<String>,
    /// Default provider id when nothing else (channel suffix, agent_id)
    /// gives a hint. When unset, falls back to the registry's
    /// `default_channel_provider` (currently `claude`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<String>,
}

impl OnboardingConfig {
    pub fn is_empty(&self) -> bool {
        self.guild_id.is_none()
            && self.default_categories.is_empty()
            && self.provider_suffix_map.is_empty()
            && self.provider_options.is_empty()
            && self.default_provider.is_none()
    }

    /// Derive the built-in suffix table from the provider registry itself.
    pub fn provider_suffix_default_map() -> BTreeMap<String, String> {
        crate::services::provider::provider_registry()
            .iter()
            .filter_map(|entry| {
                entry
                    .channel_suffix
                    .map(|suffix| (suffix.to_string(), entry.id.to_string()))
            })
            .collect()
    }

    /// Merge additions, replacements and explicit removals over defaults.
    /// Retired values remain unavailable routes. Unknown values are ignored.
    pub fn merged_provider_suffix_map(&self) -> BTreeMap<String, String> {
        let mut entries = Self::provider_suffix_default_map();
        // Reserve legacy names so they cannot silently route to the default.
        entries.extend(
            [("-qw", "qwen"), ("-gx", "grok"), ("-oc", "opencode")]
                .map(|(suffix, provider)| (suffix.to_string(), provider.to_string())),
        );
        for (raw_suffix, value) in &self.provider_suffix_map {
            let suffix = normalize_suffix_key(raw_suffix);
            if suffix.is_empty() {
                continue;
            }
            match value {
                None => {
                    entries.remove(&suffix);
                }
                Some(raw) => {
                    if let Some(provider) =
                        crate::services::provider::ProviderKind::from_str_or_retired(raw)
                    {
                        entries.insert(suffix, provider.as_str().to_string());
                    }
                }
            }
        }
        entries
    }

    /// Resolve the longest matching suffix from the merged map.
    /// Channel names retain the registry's exact, case-sensitive matching.
    pub fn provider_from_channel_suffix(&self, channel_name: &str) -> Option<String> {
        self.merged_provider_suffix_map()
            .into_iter()
            .filter(|(suffix, _)| channel_name.ends_with(suffix))
            .max_by_key(|(suffix, _)| suffix.len())
            .map(|(_, provider)| provider)
    }

    pub fn effective_default_provider(&self) -> Option<crate::services::provider::ProviderKind> {
        use crate::services::provider::{ProviderKind, provider_registry};
        self.default_provider
            .as_deref()
            .and_then(ProviderKind::from_str_or_retired)
            .or_else(|| {
                provider_registry()
                    .iter()
                    .find(|entry| entry.default_channel_provider)
                    .and_then(|entry| ProviderKind::from_str(entry.id))
            })
    }

    pub fn warn_invalid_rules(&self) {
        for warning in crate::services::provider::channel_rules::warnings(self) {
            tracing::warn!(target: "adk_runtime::config", "onboarding: {warning}");
        }
    }

    /// Resolve a category label or raw Discord category ID.
    pub fn resolve_category(&self, label_or_id: &str) -> Option<String> {
        let trimmed = label_or_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(id) = self.default_categories.get(trimmed) {
            return Some(id.trim().to_string());
        }
        if trimmed.chars().all(|c| c.is_ascii_digit()) {
            return Some(trimmed.to_string());
        }
        None
    }

    /// Effective guild ID: prefer the onboarding override, fall back to
    /// `DiscordConfig::guild_id`.
    pub fn effective_guild_id<'a>(&'a self, discord: &'a DiscordConfig) -> Option<&'a str> {
        self.guild_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| discord.guild_id.as_deref().filter(|s| !s.trim().is_empty()))
    }
}

/// Normalize suffix keys; empty strings stay empty for validation.
fn normalize_suffix_key(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('-').to_ascii_lowercase();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("-{trimmed}")
    }
}

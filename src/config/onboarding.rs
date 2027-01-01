use super::{Config, DiscordConfig, agent_bot_names};
use crate::domain::provider::{ProviderKind, provider_catalog};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct OnboardingConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guild_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub default_categories: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub provider_suffix_map: std::collections::BTreeMap<String, Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<String>,
}

fn catalog_default_provider() -> Option<ProviderKind> {
    provider_catalog()
        .iter()
        .find(|entry| entry.default_channel_provider)
        .and_then(|entry| ProviderKind::from_str(entry.id))
}

impl Config {
    pub fn registered_providers(&self) -> HashSet<ProviderKind> {
        agent_bot_names(self)
            .iter()
            .filter_map(|name| {
                self.discord.bots[name]
                    .provider
                    .as_deref()
                    .and_then(ProviderKind::from_str)
                    .or_else(catalog_default_provider)
            })
            .collect()
    }

    pub fn effective_default_provider(&self) -> Option<ProviderKind> {
        self.onboarding
            .default_provider
            .as_deref()
            .and_then(ProviderKind::from_str_or_retired)
            .or_else(|| {
                let mut registered = self.registered_providers().into_iter();
                match (registered.next(), registered.next()) {
                    (Some(only), None) => Some(only),
                    _ => catalog_default_provider(),
                }
            })
    }
}

impl OnboardingConfig {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn provider_suffix_default_map() -> BTreeMap<String, String> {
        provider_catalog()
            .iter()
            .filter_map(|entry| {
                entry
                    .channel_suffix
                    .map(|suffix| (suffix.to_string(), entry.id.to_string()))
            })
            .collect()
    }

    pub fn merged_provider_suffix_map(&self) -> BTreeMap<String, String> {
        let mut entries = Self::provider_suffix_default_map();
        entries.extend(
            [("-qw", "qwen"), ("-gx", "grok"), ("-oc", "opencode")]
                .map(|(suffix, provider)| (suffix.to_string(), provider.to_string())),
        );
        for (raw_suffix, value) in &self.provider_suffix_map {
            let suffix = raw_suffix
                .trim()
                .trim_start_matches('-')
                .to_ascii_lowercase();
            if suffix.is_empty() {
                continue;
            }
            let suffix = format!("-{suffix}");
            match value {
                None => {
                    entries.remove(&suffix);
                }
                Some(raw) => {
                    if let Some(provider) = ProviderKind::from_str_or_retired(raw) {
                        entries.insert(suffix, provider.as_str().to_string());
                    }
                }
            }
        }
        entries
    }

    pub fn provider_from_channel_suffix(&self, channel_name: &str) -> Option<String> {
        self.merged_provider_suffix_map()
            .into_iter()
            .filter(|(suffix, _)| channel_name.ends_with(suffix))
            .max_by_key(|(suffix, _)| suffix.len())
            .map(|(_, provider)| provider)
    }

    pub(crate) fn rule_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        let mut normalized = std::collections::BTreeMap::new();
        for (suffix, provider) in &self.provider_suffix_map {
            let key = suffix.trim().trim_start_matches('-').to_ascii_lowercase();
            if key.is_empty() {
                warnings.push(format!(
                    "provider_suffix_map has an empty suffix {suffix:?}; ignored"
                ));
            }
            if let Some(previous) = normalized.insert(key, suffix) {
                warnings.push(format!(
                    "provider_suffix_map keys {previous:?} and {suffix:?} normalize to the same suffix"
                ));
            }
            if let Some(provider) = provider {
                if ProviderKind::from_str_or_retired(provider).is_none() {
                    warnings.push(format!(
                        "provider_suffix_map[{suffix:?}] has unknown provider {provider:?}; ignored"
                    ));
                }
            }
        }
        if let Some(provider) = self.default_provider.as_deref().filter(|provider| {
            !provider.trim().is_empty() && ProviderKind::from_str_or_retired(provider).is_none()
        }) {
            warnings.push(format!(
                "default_provider has unknown provider {provider:?}; using registry default"
            ));
        }
        let merged = self.merged_provider_suffix_map();
        let suffixes: Vec<_> = merged.keys().collect();
        for (index, left) in suffixes.iter().enumerate() {
            for right in &suffixes[index + 1..] {
                if left.ends_with(right.as_str()) || right.ends_with(left.as_str()) {
                    warnings.push(format!("provider_suffix_map suffixes {left:?} and {right:?} overlap; longest exact suffix wins"));
                }
            }
        }
        warnings
    }

    pub fn warn_invalid_rules(&self) {
        for warning in self.rule_warnings() {
            tracing::warn!(target: "adk_runtime::config", "onboarding: {warning}");
        }
    }

    pub fn resolve_category(&self, label_or_id: &str) -> Option<String> {
        let trimmed = label_or_id.trim();
        let raw_id = trimmed.chars().all(|c| c.is_ascii_digit());
        let named = self.default_categories.get(trimmed).map(|id| id.trim());
        named
            .or(raw_id.then_some(trimmed))
            .filter(|_| !trimmed.is_empty())
            .map(str::to_string)
    }

    pub fn effective_guild_id<'a>(&'a self, discord: &'a DiscordConfig) -> Option<&'a str> {
        self.guild_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| discord.guild_id.as_deref().filter(|s| !s.trim().is_empty()))
    }
}

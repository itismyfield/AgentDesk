use super::DiscordConfig;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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

impl OnboardingConfig {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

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

    pub fn merged_provider_suffix_map(&self) -> BTreeMap<String, String> {
        let mut entries = Self::provider_suffix_default_map();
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

fn normalize_suffix_key(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('-').to_ascii_lowercase();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("-{trimmed}")
    }
}

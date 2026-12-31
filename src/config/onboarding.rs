use super::DiscordConfig;
use crate::domain::provider::{ProviderKind, provider_catalog};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct OnboardingConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guild_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub default_categories: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<String>,
}

impl OnboardingConfig {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn effective_default_provider(&self) -> Option<ProviderKind> {
        self.default_provider
            .as_deref()
            .and_then(ProviderKind::from_str_or_retired)
            .or_else(|| {
                provider_catalog()
                    .iter()
                    .find(|entry| entry.default_channel_provider)
                    .and_then(|entry| ProviderKind::from_str(entry.id))
            })
    }

    pub(crate) fn rule_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if let Some(provider) = self.default_provider.as_deref().filter(|provider| {
            !provider.trim().is_empty() && ProviderKind::from_str_or_retired(provider).is_none()
        }) {
            warnings.push(format!(
                "default_provider has unknown provider {provider:?}; using registry default"
            ));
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

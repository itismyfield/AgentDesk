//! Live configuration, authentication, registry and cache access for provider values.

use super::codex_model_context_window;
use super::{ProviderCapabilities, ProviderKind, ProviderRegistryEntry, provider_registry};
use crate::db::agents::AgentChannelBindings;
use crate::services::platform::BinaryResolution;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderRuntimeProbe {
    pub provider: ProviderKind,
    pub capabilities: ProviderCapabilities,
    pub resolution: BinaryResolution,
    pub version: Option<String>,
    pub probe_failure_kind: Option<String>,
    pub skipped_candidate_failures: Vec<String>,
    pub credential_present: bool,
    pub credential_source: Option<String>,
}

/// Runtime access is supplied by the provider adapter, independently of value ownership.
pub trait ProviderRuntimeExt: Sized {
    fn registry_entry(&self) -> Option<&'static ProviderRegistryEntry>;
    fn default_channel_provider() -> Option<Self>;
    fn from_channel_suffix(channel_name: &str) -> Option<Self>;
    fn resolve_runtime_path(&self) -> Option<String>;
    fn probe_runtime(&self) -> Option<ProviderRuntimeProbe>;
    fn resolve_channel_provider(
        channel_name: Option<&str>,
        explicit_provider: Option<&ProviderKind>,
    ) -> Option<Self>;
    fn is_channel_supported(
        &self,
        channel_name: Option<&str>,
        is_dm: bool,
        explicit_provider: Option<&ProviderKind>,
    ) -> bool;
    fn resolve_context_window(&self, model: Option<&str>) -> u64;
}

impl ProviderRuntimeExt for ProviderKind {
    fn registry_entry(&self) -> Option<&'static ProviderRegistryEntry> {
        provider_registry()
            .iter()
            .find(|entry| entry.id == self.as_str() && !matches!(self, Self::Unsupported(_)))
    }

    fn default_channel_provider() -> Option<Self> {
        crate::config_live_reload::current()
            .map(|config| config.onboarding.effective_default_provider())
            .unwrap_or_else(|| {
                crate::config::OnboardingConfig::default().effective_default_provider()
            })
    }

    fn from_channel_suffix(channel_name: &str) -> Option<Self> {
        crate::config_live_reload::current()
            .map(|config| config.onboarding.provider_from_channel_suffix(channel_name))
            .unwrap_or_else(|| {
                crate::config::OnboardingConfig::default()
                    .provider_from_channel_suffix(channel_name)
            })
            .as_deref()
            .and_then(Self::from_str_or_retired)
    }

    fn resolve_runtime_path(&self) -> Option<String> {
        super::registry::resolve_kind_runtime_path(self)
    }

    fn probe_runtime(&self) -> Option<ProviderRuntimeProbe> {
        let entry = self.registry_entry()?;
        let capabilities = entry.capabilities;
        let binary_probe =
            crate::services::platform::probe_provider_binary_version(capabilities.binary_name);
        let credentials =
            crate::services::provider_auth::detect_provider_credentials(entry.id, &entry.auth);
        Some(ProviderRuntimeProbe {
            provider: self.clone(),
            capabilities,
            resolution: binary_probe.resolution,
            version: binary_probe.version_output,
            probe_failure_kind: binary_probe.probe_failure_kind,
            skipped_candidate_failures: binary_probe.skipped_candidate_failures,
            credential_present: credentials.credential_present,
            credential_source: credentials.source,
        })
    }

    fn resolve_channel_provider(
        channel_name: Option<&str>,
        explicit_provider: Option<&ProviderKind>,
    ) -> Option<Self> {
        explicit_provider
            .cloned()
            .filter(|provider| Self::from_str_or_retired(provider.as_str()).is_some())
            .or_else(|| channel_name.and_then(Self::from_channel_suffix))
            .or_else(Self::default_channel_provider)
    }

    fn is_channel_supported(
        &self,
        channel_name: Option<&str>,
        is_dm: bool,
        explicit_provider: Option<&ProviderKind>,
    ) -> bool {
        self.is_supported()
            && (is_dm
                || Self::resolve_channel_provider(channel_name, explicit_provider)
                    .is_some_and(|provider| provider == *self))
    }

    /// Resolve the context window for a specific model.
    ///
    /// #3263: Codex is cache-first REGARDLESS of whether `model` is `Some`/`None`
    /// — `codex_model_context_window` reads `~/.codex/models_cache.json` (exact
    /// slug when supplied, else max-of-cache). A provider-default Codex turn
    /// (`None`) therefore still prefers the cache's max-of-cache window over the
    /// stale constant. Only when that cache is absent/empty/unparseable do we
    /// fall back to the provider default (`CODEX_FALLBACK_CONTEXT_WINDOW`). Other
    /// providers have no local source and always use their registry default.
    fn resolve_context_window(&self, model: Option<&str>) -> u64 {
        // `None` (provider-default turn) maps to an empty slug, which never
        // matches an entry, so `codex_context_window_from_cache` skips the
        // exact-match branch and yields the cache's max-of-cache window.
        let cached = if let Self::Codex = self {
            codex_model_context_window(model.unwrap_or(""))
        } else {
            None
        };
        resolve_context_window_with(self, cached)
    }
}

pub(super) fn resolve_context_window_with(provider: &ProviderKind, cached: Option<u64>) -> u64 {
    cached.unwrap_or_else(|| provider.default_context_window())
}

pub trait AgentChannelBindingsRuntimeExt {
    fn resolved_primary_provider_kind(&self) -> Option<ProviderKind>;
    fn primary_channel(&self) -> Option<String>;
    fn counter_model_channel(&self) -> Option<String>;
    fn provider_for_channel(&self, matches: impl Fn(&str) -> bool) -> Option<ProviderKind>;
}

impl AgentChannelBindingsRuntimeExt for AgentChannelBindings {
    fn resolved_primary_provider_kind(&self) -> Option<ProviderKind> {
        self.resolved_primary_provider_kind_with_provider(primary_provider_kind(self))
    }

    fn primary_channel(&self) -> Option<String> {
        self.primary_channel_with_provider(primary_provider_kind(self))
    }

    fn counter_model_channel(&self) -> Option<String> {
        self.counter_model_channel_with_provider(primary_provider_kind(self))
    }

    fn provider_for_channel(&self, matches: impl Fn(&str) -> bool) -> Option<ProviderKind> {
        let claude = self
            .discord_channel_cc
            .as_deref()
            .is_some_and(|c| matches(c.trim()));
        let codex = [
            self.discord_channel_cdx.as_deref(),
            self.discord_channel_alt.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|c| matches(c.trim()));
        match (claude, codex) {
            (true, false) => Some(ProviderKind::Claude),
            (false, true) => Some(ProviderKind::Codex),
            (true, true) => None,
            (false, false) => self
                .discord_channel_id
                .as_deref()
                .filter(|c| matches(c.trim()))
                .and_then(|_| primary_provider_kind(self)),
        }
    }
}

fn primary_provider_kind(bindings: &AgentChannelBindings) -> Option<ProviderKind> {
    if bindings.retired_provider().is_some() {
        return None;
    }
    bindings
        .configured_provider_kind()
        .or_else(ProviderKind::default_channel_provider)
}

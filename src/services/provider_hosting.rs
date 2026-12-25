use std::sync::{LazyLock, RwLock};

use crate::config::{AgentChannelConfig, Config, default_provider_tui_hosting};
use crate::services::provider::ProviderKind;

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ProviderSessionDriver {
        LegacyPrompt => "legacy-prompt",
        TuiHosting => "tui-hosting",
    }
    pub fn as_str(self) -> &'static str
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeMode {
    Tui,
    Retired,
}

impl RuntimeMode {
    fn tui_request(self) -> Option<bool> {
        (self == Self::Tui).then_some(true)
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "tui" | "tui_hosting" | "tui-hosting" => Some(Self::Tui),
            "pipe" | "legacy" | "legacy_prompt" | "legacy-prompt" | "claude-e" | "claude_e" => {
                Some(Self::Retired)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderSessionSelection {
    pub provider_id: String,
    pub requested_tui_hosting: bool,
    pub driver: ProviderSessionDriver,
    pub fallback_reason: Option<&'static str>,
}

impl ProviderSessionSelection {
    pub fn log_start(&self, entrypoint: &'static str) {
        if let Some(fallback_reason) = self.fallback_reason {
            tracing::info!(
                provider = self.provider_id,
                requested_tui_hosting = self.requested_tui_hosting,
                selected_driver = self.driver.as_str(),
                fallback_reason,
                entrypoint,
                "provider tui_hosting requested but unavailable; using legacy prompt driver"
            );
        } else {
            tracing::info!(
                provider = self.provider_id,
                requested_tui_hosting = self.requested_tui_hosting,
                selected_driver = self.driver.as_str(),
                entrypoint,
                "provider session driver resolved"
            );
        }
    }
}

static INSTALLED_CONFIG: LazyLock<RwLock<Config>> = LazyLock::new(Default::default);

/// Serializes tests that install the process-wide hosting config.
#[cfg(any(test, feature = "test-support"))]
pub static TEST_CONFIG_LOCK: LazyLock<std::sync::Mutex<()>> = LazyLock::new(Default::default);

#[cfg(any(test, feature = "test-support"))]
pub struct ForcedHosting {
    previous: Config,
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(any(test, feature = "test-support"))]
impl ForcedHosting {
    pub fn install(config: &Config) -> Self {
        let lock = TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = crate::config_live_reload::current()
            .map(|config| (*config).clone())
            .unwrap_or_default();
        install_provider_hosting_config(config);
        Self {
            previous,
            _lock: lock,
        }
    }

    pub fn non_terminal(provider: &str) -> Self {
        let mut config = Config::default();
        let hosting = config.providers.entry(provider.into()).or_default();
        hosting.tui_hosting = Some(false);
        Self::install(&config)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for ForcedHosting {
    fn drop(&mut self) {
        install_provider_hosting_config(&self.previous);
    }
}

pub fn install_provider_hosting_config(config: &Config) {
    for (provider_id, provider_config) in &config.providers {
        if let Some(runtime) = provider_config.runtime.as_deref().and_then(unknown_runtime) {
            tracing::warn!(
                provider = %provider_id,
                runtime,
                "providers.<provider>.runtime not recognised; \
                 falling back to tui_hosting derivation"
            );
        }
    }
    for (provider_id, channel_id, channel) in channel_bindings(config) {
        if let Some(runtime) = channel
            .runtime_mode_raw()
            .as_deref()
            .and_then(unknown_runtime)
        {
            tracing::warn!(
                provider = %provider_id,
                channel_id,
                runtime,
                "channel runtime override not recognised; \
                 falling back to tui_hosting derivation"
            );
        }
    }
    *INSTALLED_CONFIG
        .write()
        .unwrap_or_else(|error| error.into_inner()) = config.clone();
}

fn unknown_runtime(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && RuntimeMode::parse(trimmed).is_none()).then_some(trimmed)
}

fn channel_bindings(config: &Config) -> impl Iterator<Item = (String, u64, &AgentChannelConfig)> {
    let bindings = config.agents.iter().flat_map(|agent| agent.channels.iter());
    bindings.filter_map(|(channel_kind, channel)| {
        let channel_id = channel.channel_id()?.parse::<u64>().ok()?;
        let provider_id = channel
            .provider()
            .unwrap_or_else(|| channel_kind.to_string());
        Some((provider_id.trim().to_ascii_lowercase(), channel_id, channel))
    })
}

pub fn resolve_provider_session_selection_with_capability(
    provider: &ProviderKind,
    entrypoint_supports_tui_hosting: bool,
) -> ProviderSessionSelection {
    resolve_provider_session_selection_with_channel(provider, entrypoint_supports_tui_hosting, None)
}

pub fn resolve_provider_session_selection_with_channel(
    provider: &ProviderKind,
    entrypoint_supports_tui_hosting: bool,
    channel_id: Option<u64>,
) -> ProviderSessionSelection {
    let channel_id = channel_id.map(crate::services::session_host::surface_policy::policy_channel);
    let provider_id = provider.as_str().to_ascii_lowercase();
    let requested_tui_hosting = {
        let config = INSTALLED_CONFIG
            .read()
            .unwrap_or_else(|error| error.into_inner());
        installed_tui_request(&config, &provider_id, channel_id)
    };
    let (driver, fallback_reason) = if !requested_tui_hosting {
        (ProviderSessionDriver::LegacyPrompt, None)
    } else if !provider_tui_hosting_driver_available(provider) {
        (
            ProviderSessionDriver::LegacyPrompt,
            Some("tui_hosting_driver_unavailable"),
        )
    } else if entrypoint_supports_tui_hosting {
        (ProviderSessionDriver::TuiHosting, None)
    } else {
        (
            ProviderSessionDriver::LegacyPrompt,
            Some("entrypoint_not_tui_hosted"),
        )
    };
    ProviderSessionSelection {
        provider_id,
        requested_tui_hosting,
        driver,
        fallback_reason,
    }
}

/// Explicit supported runtime requests also determine whether boot publishes TUI hooks.
fn provider_runtime_mode_explicit(config: &Config, provider_id: &str) -> Option<bool> {
    provider_setting(config, provider_id, |provider| {
        provider
            .runtime
            .as_deref()
            .and_then(RuntimeMode::parse)
            .and_then(RuntimeMode::tui_request)
    })
}

/// A provider's `tui_hosting`, else the provider default.
fn provider_tui_hosting(config: &Config, provider_id: &str) -> bool {
    provider_setting(config, provider_id, |provider| provider.tui_hosting)
        .unwrap_or_else(|| default_provider_tui_hosting(&provider_id.trim().to_ascii_lowercase()))
}

/// Keys match trimmed and case-folded, and the last matching entry in key order that sets the
/// field wins.
fn provider_setting<T>(
    config: &Config,
    provider_id: &str,
    field: impl Fn(&crate::config::ProviderConfig) -> Option<T>,
) -> Option<T> {
    let provider_id = provider_id.trim().to_ascii_lowercase();
    let matching = config.providers.iter();
    let matching = matching.filter(|(key, _)| key.trim().to_ascii_lowercase() == provider_id);
    matching.filter_map(|(_, provider)| field(provider)).last()
}

fn channel_runtime_mode_explicit(channel: &AgentChannelConfig) -> Option<bool> {
    channel
        .runtime_mode_raw()
        .as_deref()
        .and_then(|raw| RuntimeMode::parse(raw.trim()))
        .and_then(RuntimeMode::tui_request)
}

pub fn channel_effective_tui_request(
    config: &Config,
    channel: &AgentChannelConfig,
    provider_id: &str,
) -> bool {
    effective_tui_request(
        config,
        provider_id,
        channel_runtime_mode_explicit(channel),
        channel.tui_hosting(),
    )
}

/// Explicit channel runtime wins over provider runtime, then legacy hosting applies.
fn effective_tui_request(
    config: &Config,
    provider_id: &str,
    channel_runtime: Option<bool>,
    channel_hosting: Option<bool>,
) -> bool {
    channel_runtime
        .or_else(|| provider_runtime_mode_explicit(config, provider_id))
        .or(channel_hosting)
        .unwrap_or_else(|| provider_tui_hosting(config, provider_id))
}

/// Each agent binding whose Claude or Codex runtime resolves to a TUI, with its channel id when
/// that id parses. Writer boot membership and the census selection record both read this.
pub(crate) fn tui_binding_ids(config: &Config) -> impl Iterator<Item = Option<u64>> + '_ {
    let bindings = config.agents.iter().flat_map(|agent| agent.channels.iter());
    bindings
        .filter(|(provider, channel)| {
            let provider = channel.provider().unwrap_or_else(|| (*provider).to_owned());
            matches!(
                provider.trim().to_ascii_lowercase().as_str(),
                "claude" | "codex"
            ) && channel_effective_tui_request(config, channel, &provider)
        })
        .map(|(_, channel)| {
            let id = channel.channel_id()?.parse::<std::num::NonZeroU64>().ok()?;
            Some(id.get())
        })
}

fn provider_default_effective_tui_request(config: &Config, provider_id: &str) -> bool {
    effective_tui_request(config, provider_id, None, None)
}

fn installed_tui_request(config: &Config, provider_id: &str, channel_id: Option<u64>) -> bool {
    let (mut runtime, mut hosting) = (None, None);
    for (provider, channel, binding) in channel_bindings(config) {
        if provider == provider_id && Some(channel) == channel_id {
            runtime = channel_runtime_mode_explicit(binding).or(runtime);
            hosting = binding.tui_hosting().or(hosting);
        }
    }
    effective_tui_request(config, provider_id, runtime, hosting)
}

pub fn any_requested_tui_hosting_driver_available(config: &Config) -> bool {
    let provider_level_request = crate::services::provider::supported_provider_ids()
        .iter()
        .any(|provider_id| {
            provider_default_effective_tui_request(config, provider_id)
                && ProviderKind::from_str(provider_id)
                    .as_ref()
                    .is_some_and(provider_tui_hosting_driver_available)
        });

    if provider_level_request {
        return true;
    }

    config.agents.iter().any(|agent| {
        agent.channels.iter().any(|(channel_kind, channel)| {
            let provider_id = channel
                .provider()
                .unwrap_or_else(|| channel_kind.to_string())
                .trim()
                .to_ascii_lowercase();
            if !channel_effective_tui_request(config, channel, &provider_id) {
                return false;
            }
            ProviderKind::from_str(&provider_id)
                .as_ref()
                .is_some_and(provider_tui_hosting_driver_available)
        })
    })
}

pub fn provider_tui_hosting_driver_available(provider: &ProviderKind) -> bool {
    matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AgentChannels, AgentDef, ProviderConfig};

    #[test]
    fn defaults_request_tui_for_claude_and_codex() {
        let config = Config::default();

        assert!(config.provider_tui_hosting_enabled("claude"));
        assert!(config.provider_tui_hosting_enabled("codex"));
        assert!(!config.provider_tui_hosting_enabled("antigravity"));
        assert!(!config.provider_tui_hosting_enabled("gemini"));
        assert!(!config.provider_tui_hosting_enabled("opencode"));
    }

    #[test]
    fn explicit_provider_config_overrides_default() {
        let mut config = Config::default();
        config.providers.insert(
            "claude".to_string(),
            ProviderConfig {
                tui_hosting: Some(false),
                ..ProviderConfig::default()
            },
        );
        config.providers.insert(
            "antigravity".to_string(),
            ProviderConfig {
                tui_hosting: Some(true),
                ..ProviderConfig::default()
            },
        );

        assert!(!config.provider_tui_hosting_enabled("claude"));
        assert!(config.provider_tui_hosting_enabled("antigravity"));
    }

    #[test]
    fn requested_tui_selects_claude_driver_when_available() {
        let _guard = TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        install_provider_hosting_config(&Config::default());

        let selection =
            resolve_provider_session_selection_with_capability(&ProviderKind::Claude, true);

        assert!(selection.requested_tui_hosting);
        assert_eq!(selection.driver, ProviderSessionDriver::TuiHosting);
        assert_eq!(selection.fallback_reason, None);
    }

    #[test]
    fn requested_tui_selects_codex_driver_when_available() {
        let _guard = TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut config = Config::default();
        config.providers.insert(
            "codex".to_string(),
            ProviderConfig {
                tui_hosting: Some(true),
                ..ProviderConfig::default()
            },
        );
        install_provider_hosting_config(&config);

        let selection =
            resolve_provider_session_selection_with_capability(&ProviderKind::Codex, true);

        assert!(selection.requested_tui_hosting);
        assert_eq!(selection.driver, ProviderSessionDriver::TuiHosting);
        assert_eq!(selection.fallback_reason, None);
    }

    #[test]
    fn channel_override_can_enable_tui_when_provider_default_is_disabled() {
        let _guard = TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut config = Config::default();
        config.providers.insert(
            "claude".to_string(),
            ProviderConfig {
                tui_hosting: Some(false),
                ..ProviderConfig::default()
            },
        );
        config.agents.push(test_agent_with_claude_channel(
            "1510420965518000000",
            Some(true),
        ));
        install_provider_hosting_config(&config);

        let selected_channel = resolve_provider_session_selection_with_channel(
            &ProviderKind::Claude,
            true,
            Some(1510420965518000000),
        );
        assert!(selected_channel.requested_tui_hosting);
        assert_eq!(selected_channel.driver, ProviderSessionDriver::TuiHosting);

        let other_channel =
            resolve_provider_session_selection_with_channel(&ProviderKind::Claude, true, Some(42));
        assert!(!other_channel.requested_tui_hosting);
        assert_eq!(other_channel.driver, ProviderSessionDriver::LegacyPrompt);

        let no_channel =
            resolve_provider_session_selection_with_capability(&ProviderKind::Claude, true);
        assert!(!no_channel.requested_tui_hosting);
        assert_eq!(no_channel.driver, ProviderSessionDriver::LegacyPrompt);
        assert!(any_requested_tui_hosting_driver_available(&config));
    }

    #[test]
    fn channel_override_can_disable_tui_when_provider_default_is_enabled() {
        let _guard = TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut config = Config::default();
        config.agents.push(test_agent_with_claude_channel(
            "1510420965518000000",
            Some(false),
        ));
        install_provider_hosting_config(&config);

        let selected_channel = resolve_provider_session_selection_with_channel(
            &ProviderKind::Claude,
            true,
            Some(1510420965518000000),
        );
        assert!(!selected_channel.requested_tui_hosting);
        assert_eq!(selected_channel.driver, ProviderSessionDriver::LegacyPrompt);

        let other_channel =
            resolve_provider_session_selection_with_channel(&ProviderKind::Claude, true, Some(42));
        assert!(other_channel.requested_tui_hosting);
        assert_eq!(other_channel.driver, ProviderSessionDriver::TuiHosting);
    }

    #[test]
    fn a_channel_bound_twice_takes_the_last_value_of_each_setting() {
        let _guard = TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let hosting = |value| test_agent_with_claude_channel("42", value);
        let runtime = |value| test_agent_with_claude_channel_runtime("42", value);
        for (bindings, expected) in [
            ([hosting(Some(true)), hosting(Some(false))], false),
            ([hosting(Some(false)), hosting(Some(true))], true),
            ([hosting(Some(false)), hosting(None)], false),
            ([runtime(Some("tui")), hosting(Some(false))], true),
        ] {
            let mut config = Config::default();
            config.agents.extend(bindings);
            install_provider_hosting_config(&config);
            let selection = resolve_provider_session_selection_with_channel(
                &ProviderKind::Claude,
                true,
                Some(42),
            );
            assert_eq!(selection.requested_tui_hosting, expected);
        }
        install_provider_hosting_config(&Config::default());
    }

    #[test]
    fn unsupported_entrypoint_falls_back_even_when_claude_driver_exists() {
        let _guard = TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        install_provider_hosting_config(&Config::default());

        let selection =
            resolve_provider_session_selection_with_capability(&ProviderKind::Claude, false);

        assert!(selection.requested_tui_hosting);
        assert_eq!(selection.driver, ProviderSessionDriver::LegacyPrompt);
        assert_eq!(selection.fallback_reason, Some("entrypoint_not_tui_hosted"));
    }

    #[test]
    fn requested_provider_has_available_claude_driver() {
        let config = Config::default();

        assert!(any_requested_tui_hosting_driver_available(&config));
    }

    #[test]
    fn requested_non_claude_tui_still_falls_back_until_driver_exists() {
        let _guard = TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut config = Config::default();
        config.providers.insert(
            "claude".to_string(),
            ProviderConfig {
                tui_hosting: Some(false),
                ..ProviderConfig::default()
            },
        );
        config.providers.insert(
            "antigravity".to_string(),
            ProviderConfig {
                tui_hosting: Some(true),
                ..ProviderConfig::default()
            },
        );
        install_provider_hosting_config(&config);

        let selection =
            resolve_provider_session_selection_with_capability(&ProviderKind::Antigravity, true);

        assert!(selection.requested_tui_hosting);
        assert_eq!(selection.driver, ProviderSessionDriver::LegacyPrompt);
        assert_eq!(
            selection.fallback_reason,
            Some("tui_hosting_driver_unavailable")
        );
    }

    #[test]
    fn runtime_mode_parse_accepts_canonical_and_aliases() {
        assert_eq!(RuntimeMode::parse("pipe"), Some(RuntimeMode::Retired));
        assert_eq!(RuntimeMode::parse("Pipe"), Some(RuntimeMode::Retired));
        assert_eq!(RuntimeMode::parse("legacy"), Some(RuntimeMode::Retired));
        assert_eq!(RuntimeMode::parse("tui"), Some(RuntimeMode::Tui));
        assert_eq!(RuntimeMode::parse("tui_hosting"), Some(RuntimeMode::Tui));
        assert_eq!(RuntimeMode::parse("claude-e"), Some(RuntimeMode::Retired));
        assert_eq!(RuntimeMode::parse("Claude-E"), Some(RuntimeMode::Retired));
        assert_eq!(RuntimeMode::parse("claude_e"), Some(RuntimeMode::Retired));
        assert_eq!(RuntimeMode::parse(""), None);
        assert_eq!(RuntimeMode::parse("bogus"), None);
        // Phase 0 counter-review MINOR 4: typo variants must trigger the
        // warn-and-fallback path, not silent acceptance.
        assert_eq!(RuntimeMode::parse("claudee"), None);
        assert_eq!(RuntimeMode::parse("ClaudeE"), None);
    }

    #[test]
    fn provider_runtime_tui_overrides_tui_hosting_false() {
        let _guard = TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut config = Config::default();
        config.providers.insert(
            "claude".to_string(),
            ProviderConfig {
                tui_hosting: Some(false),
                runtime: Some("tui".to_string()),
                ..Default::default()
            },
        );
        install_provider_hosting_config(&config);

        let selection =
            resolve_provider_session_selection_with_capability(&ProviderKind::Claude, true);

        assert!(selection.requested_tui_hosting);
        assert_eq!(selection.driver, ProviderSessionDriver::TuiHosting);
        assert_eq!(selection.fallback_reason, None);

        install_provider_hosting_config(&Config::default());
    }

    #[test]
    fn any_requested_tui_hosting_picks_up_explicit_runtime_tui() {
        let _guard = TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut config = Config::default();
        config.providers.insert(
            "codex".to_string(),
            ProviderConfig {
                tui_hosting: Some(false),
                ..Default::default()
            },
        );
        // Wipe the Claude default so we are not relying on the per-provider
        // default returning `true` for Claude.
        config.providers.insert(
            "claude".to_string(),
            ProviderConfig {
                tui_hosting: Some(false),
                runtime: Some("tui".to_string()),
                ..Default::default()
            },
        );

        // `tui_hosting: false` alone would short-circuit to `false`; the new
        // resolver must observe `runtime: tui` and return `true` regardless.
        assert!(any_requested_tui_hosting_driver_available(&config));

        install_provider_hosting_config(&Config::default());
    }

    #[test]
    fn any_requested_tui_hosting_channel_runtime_tui_alone_is_enough() {
        // Phase 0 counter-review round 2 (non-blocking suggestion):
        // a single channel with explicit `runtime: tui` must light up the
        // predicate even when the provider has neither `runtime` nor
        // `tui_hosting` requesting TUI.
        let _guard = TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut config = Config::default();
        config.providers.insert(
            "codex".to_string(),
            ProviderConfig {
                tui_hosting: Some(false),
                ..Default::default()
            },
        );
        config.providers.insert(
            "claude".to_string(),
            ProviderConfig {
                tui_hosting: Some(false),
                ..ProviderConfig::default()
            },
        );
        config.agents.push(test_agent_with_claude_channel_runtime(
            "1510420965518000000",
            Some("tui"),
        ));

        assert!(any_requested_tui_hosting_driver_available(&config));

        install_provider_hosting_config(&Config::default());
    }

    #[test]
    fn unknown_runtime_string_falls_back_to_tui_hosting_derivation() {
        let _guard = TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut config = Config::default();
        config.providers.insert(
            "claude".to_string(),
            ProviderConfig {
                tui_hosting: Some(true),
                runtime: Some("bogus".to_string()),
                ..Default::default()
            },
        );
        install_provider_hosting_config(&config);

        let selection =
            resolve_provider_session_selection_with_capability(&ProviderKind::Claude, true);

        // Unknown string is ignored; legacy `tui_hosting: true` is honoured.
        assert!(selection.requested_tui_hosting);
        assert_eq!(selection.driver, ProviderSessionDriver::TuiHosting);

        install_provider_hosting_config(&Config::default());
    }

    #[test]
    fn graceful_retired_runtime_uses_supported_mirrors_and_matching_hook_predicates() {
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _guard = TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for (provider_runtime, channel_runtime, legacy, expected) in [
            (Some("claude-e"), None, true, true),
            (Some(" CLAUDE_E "), None, false, false),
            (Some("pipe"), Some("claude-e"), true, true),
            (Some("claude_e"), Some("tui"), false, true),
            (Some("tui"), Some("claude_e"), false, true),
            (None, Some("claude-e"), false, false),
            (None, Some(" CLAUDE_E "), true, true),
        ] {
            let mut config = Config::default();
            config.providers.insert(
                "claude".to_owned(),
                ProviderConfig {
                    runtime: provider_runtime.map(str::to_owned),
                    tui_hosting: Some(legacy),
                    ..Default::default()
                },
            );
            config.agents.push(test_agent_with_claude_channel_runtime(
                "42",
                channel_runtime,
            ));
            let channel = config.agents[0].channels.get("claude").unwrap();
            assert_eq!(
                channel_effective_tui_request(&config, channel, "claude"),
                expected
            );
            install_provider_hosting_config(&config);
            let selection = resolve_provider_session_selection_with_channel(
                &ProviderKind::Claude,
                true,
                Some(42),
            );
            assert_eq!(selection.requested_tui_hosting, expected);
            assert_eq!(
                selection.driver,
                if expected {
                    ProviderSessionDriver::TuiHosting
                } else {
                    ProviderSessionDriver::LegacyPrompt
                }
            );
        }
        install_provider_hosting_config(&Config::default());
    }
    fn test_agent_with_claude_channel_runtime(channel_id: &str, runtime: Option<&str>) -> AgentDef {
        AgentDef {
            id: "adk-dashboard-e2e".to_string(),
            kind: None,
            name: "ADK Dashboard E2E".to_string(),
            name_ko: None,
            provider: "codex".to_string(),
            channels: AgentChannels::new().with(
                "claude",
                AgentChannelConfig {
                    id: Some(channel_id.to_string()),
                    provider: Some("claude".to_string()),
                    runtime: runtime.map(str::to_string),
                    ..AgentChannelConfig::default()
                },
            ),
            peer_keywords: Vec::new(),
            peer_directory: true,
            link_previews: false,
            avatar_emoji: None,
            preferred_intake_node_labels: None,
            o_home: None,
            memory_group: None,
            claude: Default::default(),
        }
    }
    fn test_agent_with_claude_channel(channel_id: &str, tui_hosting: Option<bool>) -> AgentDef {
        AgentDef {
            id: "adk-dashboard-e2e".to_string(),
            kind: None,
            name: "ADK Dashboard E2E".to_string(),
            name_ko: None,
            provider: "codex".to_string(),
            channels: AgentChannels::new().with(
                "claude",
                AgentChannelConfig {
                    id: Some(channel_id.to_string()),
                    provider: Some("claude".to_string()),
                    tui_hosting,
                    ..AgentChannelConfig::default()
                },
            ),
            peer_keywords: Vec::new(),
            peer_directory: true,
            link_previews: false,
            avatar_emoji: None,
            preferred_intake_node_labels: None,
            o_home: None,
            memory_group: None,
            claude: Default::default(),
        }
    }
}

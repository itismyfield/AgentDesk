use crate::config::runtime_settings::{channel_bindings, hosting_requests};
use crate::config::session_hosts::boot::{HOSTING, hosting_request};
#[cfg(any(test, feature = "test-support"))]
use std::sync::LazyLock;

use crate::config::{Config, RuntimeMode, effective_tui_request, tui_binding_ids};
use crate::domain::provider::ProviderKind;

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ProviderSessionDriver {
        LegacyPrompt => "legacy-prompt",
        TuiHosting => "tui-hosting",
    }
    pub fn as_str(self) -> &'static str
);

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
    HOSTING
        .write()
        .unwrap_or_else(|error| error.into_inner())
        .requests = hosting_requests(config);
}

fn unknown_runtime(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && RuntimeMode::parse(trimmed).is_none()).then_some(trimmed)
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
    let requested_tui_hosting = hosting_request(Some(&provider_id), channel_id)
        .map(|request| request.enabled)
        .unwrap_or_else(|| {
            crate::config::runtime_settings::default_provider_tui_hosting(&provider_id)
        });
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

const HOSTED_PROVIDERS: [ProviderKind; 2] = [ProviderKind::Claude, ProviderKind::Codex];

pub fn any_requested_tui_hosting_driver_available(config: &Config) -> bool {
    HOSTED_PROVIDERS
        .iter()
        .any(|provider| effective_tui_request(config, provider.as_str(), None, None).enabled)
        || tui_binding_ids(config, false).next().is_some()
}

pub fn provider_tui_hosting_driver_available(provider: &ProviderKind) -> bool {
    HOSTED_PROVIDERS.contains(provider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        AgentChannelConfig, AgentChannels, AgentDef, ProviderConfig, channel_effective_tui_request,
    };

    #[test]
    fn hosted_channels_and_new_threads_default_to_official_until_runtime_selects_screen() {
        use crate::services::session_host::surface_policy::{
            Relation, force_relation_for_test, mode, relayed, uses_relay,
        };
        use crate::services::session_host::terminal_choice::Mode;
        let config = Config::default();

        assert!(config.provider_tui_hosting_enabled("claude"));
        assert!(config.provider_tui_hosting_enabled("codex"));
        assert!(!config.provider_tui_hosting_enabled("antigravity"));
        assert!(!config.provider_tui_hosting_enabled("gemini"));
        assert!(!config.provider_tui_hosting_enabled("opencode"));
        let _hosting = ForcedHosting::install(&config);
        let (parent, thread) = (13_069_001, 13_069_002);
        let other = 13_069_003;
        let _hosts = crate::config::session_hosts::force_for_test(
            Some("local"),
            &[(parent, "local"), (other, "local")],
        );
        let _child = force_relation_for_test(thread, Relation::Child { parent });
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            let name = provider.as_str();
            let mut cfg: Config = serde_json::from_value(serde_json::json!({
                "server": {}, "providers": {(name): {"tui_hosting": true}},
                "agents": [{"id": "one", "name": "One", "channels": {(name): {"id": parent.to_string()}}}]
            })).unwrap();
            for (runtime, expected) in [
                (None, Mode::Stream),
                (Some("tui"), Mode::Tui),
                (None, Mode::Stream),
            ] {
                cfg.providers.get_mut(name).unwrap().runtime = runtime.map(str::to_owned);
                install_provider_hosting_config(&cfg);
                for channel in [parent, thread, other] {
                    assert_eq!(mode(&provider, channel), Ok(expected));
                    assert_eq!(uses_relay(&provider, channel), expected == Mode::Stream);
                }
                assert_eq!(relayed(thread), expected == Mode::Stream);
                assert_eq!(mode(&ProviderKind::Antigravity, parent), Ok(Mode::Stream));
            }
            cfg.providers.get_mut(name).unwrap().tui_hosting = Some(false);
            install_provider_hosting_config(&cfg);
            assert!(!uses_relay(&provider, parent));
            assert!(!relayed(thread));
            assert_eq!(
                resolve_provider_session_selection_with_channel(&provider, true, Some(parent))
                    .driver,
                ProviderSessionDriver::LegacyPrompt
            );
            cfg.providers.get_mut(name).unwrap().tui_hosting = Some(true);
            cfg.agents[0].channels = serde_json::from_value(serde_json::json!({
                (name): {"id": parent.to_string(), "runtime": "tui"}
            }))
            .unwrap();
            install_provider_hosting_config(&cfg);
            assert_eq!(mode(&provider, parent), Ok(Mode::Tui));
            assert_eq!(mode(&provider, thread), Ok(Mode::Tui));
            assert!(!relayed(thread));
            assert_eq!(mode(&provider, other), Ok(Mode::Stream));
        }
    }

    #[test]
    fn another_ai_in_a_terminal_channel_runs_officially_while_its_own_ai_keeps_the_screen() {
        use crate::services::session_host::surface_policy::{
            Relation, force_relation_for_test, mode,
        };
        use crate::services::session_host::terminal_choice::Mode;
        let (parent, thread) = (133_030_001, 133_030_002);
        let _hosts =
            crate::config::session_hosts::force_for_test(Some("local"), &[(parent, "local")]);
        let _child = force_relation_for_test(thread, Relation::Child { parent });
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "server": {}, "providers": {"claude": {"runtime": "tui"}, "codex": {"runtime": "tui"}},
            "agents": [{"id": "one", "name": "One", "provider": "codex",
                "channels": {"codex": {"id": parent.to_string(), "runtime": "tui"}}}]
        }))
        .unwrap();
        let _hosting = ForcedHosting::install(&cfg);
        for channel in [parent, thread] {
            assert_eq!(mode(&ProviderKind::Codex, channel), Ok(Mode::Tui));
            assert_eq!(mode(&ProviderKind::Claude, channel), Ok(Mode::Stream));
        }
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
        config.providers.insert(
            "claude".to_string(),
            ProviderConfig {
                tui_hosting: Some(false),
                runtime: Some("tui".to_string()),
                ..Default::default()
            },
        );

        assert!(any_requested_tui_hosting_driver_available(&config));

        install_provider_hosting_config(&Config::default());
    }

    #[test]
    fn any_requested_tui_hosting_channel_runtime_tui_alone_is_enough() {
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

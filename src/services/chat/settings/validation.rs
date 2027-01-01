use super::*;
pub use crate::services::channel_roles::list_registered_channel_bindings;
use crate::services::provider::runtime::ProviderRuntimeExt;

pub fn single_channel(id: ChannelId) -> bool {
    let key = id.to_string();
    crate::config_live_reload::current().is_some_and(|cfg| {
        crate::db::agents::channel_switchable(&[], Some(&cfg)) != Some(false)
            && cfg.agents.iter().any(|agent| {
                let mut targets = agent.channels.iter().filter_map(|(_, c)| c.channel_id());
                targets.next().as_ref() == Some(&key) && targets.all(|other| other == key)
            })
    })
}

pub fn receives(channel: ChannelId, name: Option<&str>, provider: &ProviderKind) -> bool {
    direct_role_binding(channel, name)
        .and_then(|r| r.provider)
        .is_none_or(|p| p == *provider)
}

pub fn channel_supports_provider(
    provider: &ProviderKind,
    channel_name: Option<&str>,
    role_binding: Option<&RoleBinding>,
) -> bool {
    if let Some(bound_provider) = role_binding.and_then(|binding| binding.provider.as_ref()) {
        return bound_provider == provider;
    }

    if let Some(ch) = channel_name {
        if let Some(mapped) = lookup_suffix_provider(ch) {
            return mapped == *provider;
        }
    }

    if org_schema::org_schema_exists() {
        return false;
    }

    provider.is_channel_supported(channel_name, false, None)
}

pub fn bot_settings_allow_channel(settings: &DiscordBotSettings, channel_id: ChannelId) -> bool {
    settings.allowed_channel_ids.is_empty()
        || settings.allowed_channel_ids.contains(&channel_id.get())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BotChannelRoutingGuardFailure {
    ChannelNotAllowed,
    AgentMismatch,
    ProviderMismatch,
}

impl std::fmt::Display for BotChannelRoutingGuardFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ChannelNotAllowed => f.write_str("not allowed for bot settings"),
            Self::AgentMismatch => f.write_str("agent mismatch"),
            Self::ProviderMismatch => f.write_str("provider mismatch"),
        }
    }
}

impl BotChannelRoutingGuardFailure {
    pub fn is_expected_cross_bot_skip(self) -> bool {
        matches!(self, Self::ChannelNotAllowed | Self::AgentMismatch)
    }
}

pub fn validate_bot_channel_routing(
    settings: &DiscordBotSettings,
    provider: &ProviderKind,
    channel_id: ChannelId,
    channel_name: Option<&str>,
    is_dm: bool,
) -> Result<(), BotChannelRoutingGuardFailure> {
    validate_bot_channel_routing_with_provider_channel(
        settings,
        provider,
        channel_id,
        channel_name,
        channel_name,
        is_dm,
    )
}

pub fn validate_bot_channel_routing_with_provider_channel(
    settings: &DiscordBotSettings,
    provider: &ProviderKind,
    allowlist_channel_id: ChannelId,
    binding_channel_name: Option<&str>,
    provider_channel_name: Option<&str>,
    is_dm: bool,
) -> Result<(), BotChannelRoutingGuardFailure> {
    validate_channel_owner(
        settings,
        provider,
        allowlist_channel_id,
        binding_channel_name,
        provider_channel_name,
        is_dm,
        &[],
    )
}

pub fn validate_shared_channel_routing(
    settings: &DiscordBotSettings,
    provider: &ProviderKind,
    channel_id: ChannelId,
    channel_name: Option<&str>,
    shared_providers: &[ProviderKind],
) -> Result<(), BotChannelRoutingGuardFailure> {
    validate_channel_owner(
        settings,
        provider,
        channel_id,
        channel_name,
        channel_name,
        false,
        shared_providers,
    )
}

fn validate_channel_owner(
    settings: &DiscordBotSettings,
    provider: &ProviderKind,
    allowlist_channel_id: ChannelId,
    binding_channel_name: Option<&str>,
    provider_channel_name: Option<&str>,
    is_dm: bool,
    shared_providers: &[ProviderKind],
) -> Result<(), BotChannelRoutingGuardFailure> {
    if is_dm || !bot_settings_allow_channel(settings, allowlist_channel_id) {
        return Err(BotChannelRoutingGuardFailure::ChannelNotAllowed);
    }
    let role_binding = direct_role_binding(allowlist_channel_id, provider_channel_name);

    if let Some(agent) = settings
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|agent| !agent.is_empty())
        && !role_binding
            .as_ref()
            .is_some_and(|binding| binding.role_id.eq_ignore_ascii_case(agent))
    {
        return Err(BotChannelRoutingGuardFailure::AgentMismatch);
    }
    let switchable = single_channel(allowlist_channel_id)
        && role_binding
            .as_ref()
            .and_then(|r| r.provider.as_ref())
            .is_some_and(ProviderKind::is_supported)
        && provider.is_supported();
    let owned = if shared_providers.is_empty() {
        channel_supports_provider(
            provider,
            provider_channel_name.or(binding_channel_name),
            role_binding.as_ref(),
        )
    } else {
        shared_providers.contains(provider)
    };
    if !switchable && !owned {
        return Err(BotChannelRoutingGuardFailure::ProviderMismatch);
    }

    Ok(())
}

fn lookup_suffix_provider(channel_name: &str) -> Option<ProviderKind> {
    if org_schema::org_schema_exists() {
        if let Some(provider) = org_schema::lookup_suffix_provider(channel_name) {
            return Some(provider);
        }
    }
    let path = bot_settings_path()?;
    let content = fs::read_to_string(&path).ok()?;
    let json: serde_json::Value = serde_json::from_str(&content).ok()?;
    let map = json.get("suffix_map")?.as_object()?;
    for (suffix, provider_val) in map {
        if channel_name.ends_with(suffix.as_str()) {
            let provider_str = provider_val.as_str()?;
            return Some(ProviderKind::from_str_or_unsupported(provider_str));
        }
    }
    None
}

pub fn resolve_role_binding(settings: &SettingsChannel) -> Option<RoleBinding> {
    crate::services::channel_roles::resolve_role_binding(settings).map(Into::into)
}

pub fn direct_role_binding(
    channel_id: ChannelId,
    channel_name: Option<&str>,
) -> Option<RoleBinding> {
    crate::services::channel_roles::direct_role_binding(channel_id, channel_name).map(Into::into)
}

pub fn resolve_dispatch_profile(
    settings: &SettingsChannel,
) -> Option<super::super::DispatchProfile> {
    agentdesk_config::resolve_dispatch_profile(settings)
}

use crate::services::channel_roles::{SettingsChannel, resolve_workspace};

pub fn has_configured_channel_binding(channel_id: ChannelId, _channel_name: Option<&str>) -> bool {
    direct_role_binding(channel_id, None).is_some() || resolve_workspace(channel_id, None).is_some()
}

#[cfg(test)]
mod voice_channel_guard_tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    const TEXT_CHANNEL_ID: u64 = 9_000_000_000_000_008_476;
    const UNRELATED_CHANNEL_ID: u64 = 1111111111111111111;

    fn with_temp_root<F>(f: F)
    where
        F: FnOnce(&std::path::Path),
    {
        let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let temp = TempDir::new().expect("temp home");
        let root = temp.path().join(".adk");
        let settings_dir = root.join("config");
        fs::create_dir_all(&settings_dir).unwrap();
        fs::write(
            settings_dir.join("agentdesk.yaml"),
            format!(
                r#"
server:
  port: 8791
agents:
  - id: project-agentdesk
    name: "AgentDesk"
    provider: codex
    channels:
      codex:
        id: "{TEXT_CHANNEL_ID}"
        name: "adk-cdx"
"#,
            ),
        )
        .unwrap();
        let _root_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            &root,
        );
        let _config =
            crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG");
        f(&root);
    }

    fn bot_settings(provider: ProviderKind, allowed_channel_ids: Vec<u64>) -> DiscordBotSettings {
        DiscordBotSettings {
            provider,
            allowed_channel_ids,
            agent: Some("project-agentdesk".to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn invalid_channel_ids_are_reported_and_never_expand_access() {
        let logs = crate::logging::tests::capture_logs_with_default_filter(|| {
            for (list, allowed, other) in [
                (serde_json::json!(["bad-id"]), false, false),
                (serde_json::json!(["bad-id", "42"]), true, false),
                (serde_json::json!([-1, 0]), false, false),
                (serde_json::json!("wrong-type"), false, false),
                (serde_json::json!([]), true, true),
            ] {
                let auth: crate::config::DiscordBotAuthConfig =
                    serde_json::from_value(serde_json::json!({"allowed_channel_ids":list}))
                        .unwrap();
                let settings =
                    bot_settings(ProviderKind::Claude, auth.allowed_channel_ids.unwrap());
                assert_eq!(
                    bot_settings_allow_channel(&settings, ChannelId::new(42)),
                    allowed
                );
                assert_eq!(
                    bot_settings_allow_channel(&settings, ChannelId::new(43)),
                    other
                );
            }
        });
        assert!(
            logs.lines()
                .any(|line| line.contains("allowed_channel_ids") && line.contains("bad-id"))
        );
    }

    #[test]
    fn retired_yaml_channel_binding_blocks_claude_suffix_fallback() {
        use crate::config::snapshot_reader_support::{Fixture, isolated};

        isolated(|| {
            let fixture = Fixture::new();
            let settings = DiscordBotSettings {
                provider: ProviderKind::Claude,
                ..Default::default()
            };
            let route = |name| {
                validate_bot_channel_routing_with_provider_channel(
                    &settings,
                    &ProviderKind::Claude,
                    ChannelId::new(TEXT_CHANNEL_ID),
                    Some(name),
                    Some(name),
                    false,
                )
            };
            for key in ["codex", "qwen"] {
                fixture.install(
                    &format!(
                        "agents:\n  - id: retired-agent\n    name: Retired\n    provider: claude\n    channels:\n      {key}: {{provider: qwen, name: dev-cc}}\n"
                    ),
                    "agents: []",
                );
                assert_eq!(
                    route("dev-cc"),
                    Err(BotChannelRoutingGuardFailure::ProviderMismatch)
                );
                assert_eq!(route("unbound-cc"), Ok(()));
            }
        });
    }

    #[test]
    fn restart_routing_change_orphans_provider_rebind_but_preserves_reroutable_and_valid() {
        with_temp_root(|_root| {
            let codex = bot_settings(ProviderKind::Codex, vec![TEXT_CHANNEL_ID]);
            assert!(
                validate_bot_channel_routing(
                    &codex,
                    &ProviderKind::Codex,
                    ChannelId::new(TEXT_CHANNEL_ID),
                    Some("adk-cdx"),
                    false,
                )
                .is_ok(),
                "a row whose routing is still valid must recover normally (no cleanup)",
            );

            let claude = bot_settings(ProviderKind::Claude, Vec::new());
            let rebind_reason = validate_bot_channel_routing(
                &claude,
                &ProviderKind::Claude,
                ChannelId::new(TEXT_CHANNEL_ID),
                None,
                false,
            )
            .expect_err("claude must be rejected from a codex-owned channel");
            assert_eq!(
                rebind_reason,
                BotChannelRoutingGuardFailure::ProviderMismatch
            );

            let cross_bot_reason = validate_bot_channel_routing(
                &codex,
                &ProviderKind::Codex,
                ChannelId::new(UNRELATED_CHANNEL_ID),
                None,
                false,
            )
            .expect_err("an unrelated channel must be rejected");
            assert_eq!(
                cross_bot_reason,
                BotChannelRoutingGuardFailure::ChannelNotAllowed
            );
        });
    }
}

#[cfg(test)]
mod retirement_tests {
    use super::*;

    #[test]
    fn yaml_and_org_bindings_win_and_legacy_role_map_is_ignored() {
        let root = tempfile::tempdir().unwrap();
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _live = crate::config_live_reload::test_live_guard(lock);
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        crate::config_live_reload::install(crate::config::Config::default());
        assert!(crate::config::AgentChannelConfig::default().thread_inherit);
        let channel = ChannelId::new(73_490_101);
        let legacy = root.path().join("config/role_map.json");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        let shared = root.path().join("legacy-shared.md");
        std::fs::write(&shared, "legacy guidance").unwrap();
        std::fs::write(
            &legacy,
            serde_json::json!({
                "byChannelId": { channel.to_string(): {
                    "roleId": "legacy-agent", "promptFile": "/legacy.md", "provider": "codex",
                    "workspace": "/legacy-workspace"
                }},
                "sharedPromptFile": shared,
                "meeting": {"channel_name": "legacy-meeting", "summary_agent": "legacy-agent"}
            })
            .to_string(),
        )
        .unwrap();
        assert!(direct_role_binding(channel, None).is_none());
        assert!(resolve_workspace(channel, None).is_none());
        assert!(list_registered_channel_bindings().is_empty());
        assert!(!crate::services::message_outbox::source_registry::is_known_agent("legacy-agent"));
        assert!(super::super::content::load_shared_prompt_for_profile("claude").is_none());

        let org = crate::runtime_layout::org_schema_path(root.path());
        std::fs::write(
            &org,
            serde_yaml::to_string(&serde_json::json!({
                "version": 1,
                "agents": {"org-agent": {"display_name": "Org", "provider": "claude",
                    "prompt_file": "/org.md", "workspace": "/org-workspace"}},
                "channels": {"by_id": {channel.to_string(): {"agent": "org-agent"}}},
                "meeting": {"channel_name": "org-meeting", "summary_agent": "org-agent"}
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            direct_role_binding(channel, None).unwrap().role_id,
            "org-agent"
        );
        assert_eq!(
            resolve_workspace(channel, None).as_deref(),
            Some("/org-workspace")
        );

        let mut config = crate::config::Config::default();
        config.agents = serde_json::from_value(serde_json::json!([{
            "id": "yaml-agent", "name": "YAML", "provider": "codex", "channels": {
                "codex": {"id": channel.to_string(), "workspace": "/yaml-workspace"}
            }
        }]))
        .unwrap();
        crate::config_live_reload::install(config);
        assert_eq!(
            direct_role_binding(channel, None).unwrap().role_id,
            "yaml-agent"
        );
        assert_eq!(
            resolve_workspace(channel, None).as_deref(),
            Some("/yaml-workspace")
        );
        assert_eq!(list_registered_channel_bindings().len(), 1);
        assert_eq!(
            list_registered_channel_bindings()[0].owner_provider,
            ProviderKind::Codex
        );
    }
}

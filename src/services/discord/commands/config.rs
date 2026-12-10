use std::sync::Arc;

use poise::serenity_prelude as serenity;

use super::super::settings::{load_last_session_path, resolve_role_binding, save_bot_settings};
use super::super::{Context, Error, SharedData, check_auth, check_owner};
use crate::services::provider::ProviderKind;

fn runtime_model(
    provider: &ProviderKind,
    override_model: Option<&str>,
    dispatch_role_model: Option<&str>,
    role_model: Option<&str>,
) -> Option<String> {
    match override_model.or(dispatch_role_model).or(role_model) {
        Some(model) => Some(model.to_string()),
        None => provider
            .default_model_behavior()
            .runtime_model
            .map(ToString::to_string),
    }
}

fn resolve_dispatch_role_model(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) -> Option<String> {
    let override_channel = shared
        .dispatch
        .role_overrides
        .get(&channel_id)
        .map(|value| *value)?;
    resolve_role_binding(override_channel, None).and_then(|binding| binding.model)
}

pub(in crate::services::discord) async fn effective_provider_for_channel(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
    channel_name_hint: Option<&str>,
) -> ProviderKind {
    let session_channel_name = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .and_then(|session| session.channel_name.clone())
    };
    let channel_name = session_channel_name.as_deref().or(channel_name_hint);
    shared
        .dispatch
        .role_overrides
        .get(&channel_id)
        .map(|value| *value)
        .and_then(|override_channel| resolve_role_binding(override_channel, None))
        .or_else(|| resolve_role_binding(channel_id, channel_name))
        .and_then(|binding| binding.provider)
        .unwrap_or_else(|| provider.clone())
}

pub(in crate::services::discord) fn native_fast_mode_supported(provider: &ProviderKind) -> bool {
    matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
}

pub(in crate::services::discord) fn codex_goals_supported(provider: &ProviderKind) -> bool {
    matches!(provider, ProviderKind::Codex)
}

pub(in crate::services::discord) fn session_toggle_reset_line(reset_pending: bool) -> &'static str {
    if reset_pending {
        "다음 사용자 턴 시작 전 세션 리셋이 필요합니다(맥락 소실). 리셋 후 새 세션에 반영됩니다."
    } else {
        "현재 세션을 유지하며 다음 사용자 턴부터 반영됩니다."
    }
}

pub(in crate::services::discord) async fn fallback_channel_name_for_feature_toggle(
    ctx: Context<'_>,
    channel_id: serenity::ChannelId,
) -> Option<String> {
    let http = ctx.serenity_context().http.clone();
    if let Some((parent_id, parent_name)) =
        super::super::resolve_thread_parent(&http, channel_id).await
    {
        let parent_name = parent_name.unwrap_or_else(|| parent_id.get().to_string());
        return Some(super::super::synthetic_thread_channel_name(
            &parent_name,
            channel_id,
        ));
    }

    channel_id
        .to_channel(&http)
        .await
        .ok()
        .and_then(|channel| match channel {
            serenity::Channel::Guild(guild_channel) => Some(guild_channel.name),
            _ => None,
        })
}

pub(in crate::services::discord) async fn channel_fast_mode_setting(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) -> Option<bool> {
    let settings = shared.settings.read().await;
    settings
        .channel_fast_modes
        .get(&channel_id.get().to_string())
        .or_else(|| {
            provider_settings::feature_settings_parent(channel_id)
                .and_then(|parent| settings.channel_fast_modes.get(&parent.get().to_string()))
        })
        .copied()
}

pub(in crate::services::discord) async fn channel_codex_goals_setting(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) -> Option<bool> {
    let settings = shared.settings.read().await;
    settings
        .channel_codex_goals
        .get(&channel_id.get().to_string())
        .or_else(|| {
            provider_settings::feature_settings_parent(channel_id)
                .and_then(|parent| settings.channel_codex_goals.get(&parent.get().to_string()))
        })
        .copied()
}

// #3038 S2: the session-override bookkeeping helpers (the fast-mode
// reset-entry codec, the reset-pending probes/clears, the fast-mode /
// Codex-goals enablement probes, and `sync_session_reset_pending`) moved
// verbatim to the `shared_state` sibling module alongside
// `SessionOverrideState` — they are the free-function surface that
// exclusively owns that cluster. Re-exported here so every existing
// `super::config::*` importer (control.rs / fast_mode.rs / goals.rs) and
// every unqualified call site in this module stays frozen.
pub(in crate::services::discord) use super::super::shared_state::{
    channel_codex_goals_enabled, channel_fast_mode_enabled,
    clear_codex_goals_reset_pending_for_channel, clear_fast_mode_reset_pending_for_channel,
    clear_fast_mode_reset_pending_for_provider, fast_mode_reset_entry_matches_provider,
    fast_mode_reset_pending_for_provider, fast_mode_reset_pending_key, sync_session_reset_pending,
};
pub(in crate::services::discord) async fn current_working_dir(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) -> Option<String> {
    if let Some(path) = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .and_then(|session| session.current_path.clone())
    } {
        return Some(path);
    }

    load_last_session_path(
        shared.pg_pool.as_ref(),
        &shared.token_hash,
        channel_id.get(),
    )
}

mod effort;
pub(super) mod provider_settings;
pub(in crate::services::discord) use effort::{
    channel_effort_level, effort_entry_choices, herdr_codex, herdr_codex_thread_refusal, herdr_now,
    update_channel_effort, validate_effort_entry,
};
pub(in crate::services::discord) use provider_settings::{
    claude_local_tui_relaunch_applies, pending_relaunch, update_channel_codex_goals,
    update_channel_fast_mode,
};

pub(in crate::services::discord) async fn resolve_model_for_turn(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
) -> Option<String> {
    let override_model = shared
        .overrides
        .model_overrides
        .get(&channel_id)
        .map(|value| value.clone());
    let dispatch_role_model = resolve_dispatch_role_model(shared, channel_id);
    let channel_name = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .and_then(|session| session.channel_name.clone())
    };
    let role_model =
        resolve_role_binding(channel_id, channel_name.as_deref()).and_then(|binding| binding.model);
    runtime_model(
        provider,
        override_model.as_deref(),
        dispatch_role_model.as_deref(),
        role_model.as_deref(),
    )
}

/// `/allowall` action; `status` reports the setting without changing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
enum AllowAllAction {
    #[name = "on"]
    On,
    #[name = "off"]
    Off,
    #[name = "status"]
    Status,
}

/// /allowall <on|off|status> — Allow every Discord user to use this bot (owner only)
#[poise::command(slash_command, rename = "allowall")]
pub(in crate::services::discord) async fn cmd_allowall(
    ctx: Context<'_>,
    #[description = "on, off, or status (show the current setting)"] action: AllowAllAction,
) -> Result<(), Error> {
    let author_id = ctx.author().id;
    let author_name = &ctx.author().name;
    if !check_auth(
        author_id,
        author_name,
        &ctx.data().shared,
        &ctx.data().token,
    )
    .await
    {
        return Ok(());
    }
    if !check_owner(author_id, &ctx.data().shared).await {
        ctx.say("Only the owner can change public access.").await?;
        return Ok(());
    }

    log_command_received!(
        ctx.channel_id().get(),
        author_name,
        "/allowall",
        action = ?action
    );

    let response = {
        let mut settings = ctx.data().shared.settings.write().await;
        match action {
            AllowAllAction::Status if settings.allow_all_users => {
                "Public access is enabled. Any Discord user can talk to this bot in allowed channels."
            }
            AllowAllAction::Status => {
                "Public access is disabled. Only the owner and authorized users can talk to this bot."
            }
            AllowAllAction::On | AllowAllAction::Off => {
                let enabled = action == AllowAllAction::On;
                settings.allow_all_users = enabled;
                save_bot_settings(&ctx.data().token, &settings);
                if enabled {
                    "Public access enabled. Any Discord user can talk to this bot in allowed channels."
                } else {
                    "Public access disabled. Only the owner and authorized users can talk to this bot."
                }
            }
        }
    };

    ctx.say(format!("{response}\n\n{}", build_allowall_policy_note()))
        .await?;
    if action != AllowAllAction::Status {
        log_info_event!(
            "discord_public_access_changed",
            channel_id = ctx.channel_id().get(),
            status = if action == AllowAllAction::On {
                "enabled"
            } else {
                "disabled"
            },
        );
    }
    Ok(())
}

/// Note appended to `/allowall` replies: what public access really grants, and
/// that it covers only this bot on this node.
fn build_allowall_policy_note() -> &'static str {
    "**Note:** this setting applies only to this bot on this node. Agents run with \
     permission prompts bypassed, so anyone who can chat here can make the agent run \
     commands on this host. `/allowall` itself stays owner-only."
}

#[cfg(all(test, unix))]
mod allowall_tests;

#[cfg(test)]
mod session_override_cluster_characterization_tests {
    use super::*;

    use crate::services::discord::make_shared_data_for_tests;

    const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";
    const AGENTDESK_CONFIG_ENV: &str = "AGENTDESK_CONFIG";

    pub(super) struct EnvGuard;

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe {
                std::env::remove_var(AGENTDESK_ROOT_DIR_ENV);
                std::env::remove_var(AGENTDESK_CONFIG_ENV);
            }
        }
    }

    /// Pin BOTH the runtime root AND the explicit config path to the temp dir
    /// so `save_bot_settings` (called by the `update_channel_*` helpers under
    /// test) can never fall back to the developer's real cwd/home config.
    pub(super) fn isolate_persistence(tmp: &std::path::Path) -> EnvGuard {
        unsafe {
            std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.to_str().unwrap());
            std::env::set_var(
                AGENTDESK_CONFIG_ENV,
                tmp.join("config").join("agentdesk.yaml"),
            );
        }
        EnvGuard
    }

    // Current-thread runtime so the async update helpers can be driven from a
    // synchronous `#[test]`: the `test_support` env-lock guard is then never
    // held across an `.await`, keeping the await_holding_lock ratchet flat
    // (same pattern as the S1/S0 queued-placeholder characterization tests).
    pub(in crate::services::discord::commands) fn test_rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn truthful_foreign_owner_cannot_publish_a_setting() {
        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env = isolate_persistence(tmp.path());
        let _hosts =
            crate::config::session_hosts::force_for_test(Some("local"), &[(6487, "remote")]);
        let shared = make_shared_data_for_tests();
        let channel = serenity::ChannelId::new(6487);
        let result = test_rt().block_on(update_channel_codex_goals(
            &shared,
            "test-token",
            channel,
            true,
        ));
        assert!(result.is_err());
        assert!(!shared.overrides.codex_goals_channels.contains(&channel));
        assert!(!shared.overrides.session_reset_pending.contains(&channel));
    }
}

#[cfg(test)]
pub(in crate::services::discord::commands) use session_override_cluster_characterization_tests::test_rt;

#[cfg(test)]
mod effort_settings_tests;

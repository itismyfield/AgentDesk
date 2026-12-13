use std::sync::Arc;
use std::time::{Duration, Instant};

use poise::serenity_prelude as serenity;

use super::super::e2e_control::is_e2e_channel;
use super::super::model_catalog::{
    SOURCE_DISPATCH_ROLE, SOURCE_PROVIDER_DEFAULT, SOURCE_ROLE_MAP, SOURCE_RUNTIME_OVERRIDE,
    is_default_picker_value,
};
use super::super::settings::{
    RoleBinding, load_last_session_path_async, resolve_role_binding, save_bot_settings,
};
use super::super::{Context, Error, SharedData, check_auth, check_owner};
use super::model_ui::{
    build_model_picker_options, build_model_picker_summary_lines, has_pending_model_change,
    provider_card_color,
};
use crate::services::provider::ProviderKind;

const MODEL_PICKER_PENDING_TTL: Duration = Duration::from_secs(30 * 60);
pub(in crate::services::discord) const MODEL_PICKER_CUSTOM_ID: &str = "agentdesk:model-picker";
pub(in crate::services::discord) const MODEL_SUBMIT_CUSTOM_ID: &str = "agentdesk:model-submit";
pub(in crate::services::discord) const MODEL_RESET_CUSTOM_ID: &str = "agentdesk:model-reset";
pub(in crate::services::discord) const MODEL_CANCEL_CUSTOM_ID: &str = "agentdesk:model-cancel";
const MODEL_PICKER_SUBMIT_LABEL: &str = "저장";
const MODEL_PICKER_RESET_LABEL: &str = "기본값";
const MODEL_PICKER_CANCEL_LABEL: &str = "취소";
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::services::discord) enum ModelPickerAction {
    Select,
    Submit,
    Reset,
    Cancel,
}

pub(in crate::services::discord) fn same_model_override(
    current: Option<&str>,
    next: Option<&str>,
) -> bool {
    match (current, next) {
        (None, None) => true,
        (Some(lhs), Some(rhs)) => lhs.eq_ignore_ascii_case(rhs),
        _ => false,
    }
}

fn session_reset_required_for_model_change(
    provider: &ProviderKind,
    current_override: Option<&str>,
    next_override: Option<&str>,
) -> bool {
    if same_model_override(current_override, next_override) {
        return false;
    }

    if next_override.is_none() {
        return !provider.default_model_behavior().resume_without_reset;
    }

    true
}

// Source-label constants live in model_catalog; re-export locally for test readability.
use SOURCE_DISPATCH_ROLE as DISPATCH_ROLE_OVERRIDE_SOURCE;
use SOURCE_PROVIDER_DEFAULT as PROVIDER_DEFAULT_SOURCE;
use SOURCE_ROLE_MAP as ROLE_MAP_SOURCE;
use SOURCE_RUNTIME_OVERRIDE as RUNTIME_OVERRIDE_SOURCE;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::services::discord) struct EffectiveModelSnapshot {
    pub(in crate::services::discord) override_model: Option<String>,
    pub(in crate::services::discord) dispatch_role_model: Option<String>,
    pub(in crate::services::discord) role_model: Option<String>,
    pub(in crate::services::discord) effective: String,
    pub(in crate::services::discord) source: &'static str,
    pub(in crate::services::discord) default_model: String,
    pub(in crate::services::discord) default_source: &'static str,
}

fn resolve_effective_model(
    override_model: Option<&str>,
    dispatch_role_model: Option<&str>,
    role_model: Option<&str>,
) -> (String, &'static str) {
    if let Some(model) = override_model {
        (model.to_string(), RUNTIME_OVERRIDE_SOURCE)
    } else if let Some(model) = dispatch_role_model {
        (model.to_string(), DISPATCH_ROLE_OVERRIDE_SOURCE)
    } else if let Some(model) = role_model {
        (model.to_string(), ROLE_MAP_SOURCE)
    } else {
        ("default".to_string(), PROVIDER_DEFAULT_SOURCE)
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
pub(in crate::services::discord) async fn effective_model_snapshot(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) -> EffectiveModelSnapshot {
    channel_launch_settings(shared, channel_id).await.model
}

pub(in crate::services::discord) struct ChannelLaunchSettings {
    channel: serenity::ChannelId,
    model: EffectiveModelSnapshot,
    saved_effort: Option<String>,
    yaml_effort: Option<String>,
}

impl ChannelLaunchSettings {
    pub(in crate::services::discord) fn model_for_turn(
        &self,
        provider: &ProviderKind,
    ) -> Option<String> {
        runtime_model_for_turn(provider, &self.model.effective, self.model.source)
    }

    pub(in crate::services::discord) async fn model_and_effort(
        self,
        provider: &ProviderKind,
    ) -> (Option<String>, Option<String>) {
        let model = self.model_for_turn(provider);
        let effort = channel_effort_level(self, provider, model.as_deref()).await;
        (model, effort)
    }
}

async fn channel_launch_settings(
    shared: &Arc<SharedData>,
    channel: serenity::ChannelId,
) -> ChannelLaunchSettings {
    let (name, _) = effort::session_facts(shared, channel).await;
    let binding = resolve_role_binding(channel, name.as_deref());
    let dispatch = resolve_dispatch_role_model(shared, channel);
    launch_settings(shared, channel, channel, binding.as_ref(), dispatch).await
}

pub(in crate::services::discord) async fn turn_launch_settings(
    shared: &Arc<SharedData>,
    channel: serenity::ChannelId,
    model_channel: serenity::ChannelId,
    binding: Option<&RoleBinding>,
) -> ChannelLaunchSettings {
    launch_settings(shared, channel, model_channel, binding, None).await
}

async fn launch_settings(
    shared: &Arc<SharedData>,
    channel: serenity::ChannelId,
    model_channel: serenity::ChannelId,
    binding: Option<&RoleBinding>,
    dispatch_role_model: Option<String>,
) -> ChannelLaunchSettings {
    let role_model = binding.and_then(|role| role.model.clone());
    let yaml_effort = binding.and_then(|role| role.reasoning_effort.clone());
    let (override_model, saved_effort) = if is_e2e_channel(channel) || is_e2e_channel(model_channel)
    {
        (None, None)
    } else {
        let settings = shared.settings.read().await;
        let models = &shared.overrides.model_overrides;
        let saved = models.get(&model_channel).map(|v| v.clone());
        let levels = &settings.channel_effort_levels;
        (saved, levels.get(&channel.to_string()).cloned())
    };
    let (effective, source) = resolve_effective_model(
        override_model.as_deref(),
        dispatch_role_model.as_deref(),
        role_model.as_deref(),
    );
    let (default_model, default_source) =
        resolve_effective_model(None, dispatch_role_model.as_deref(), role_model.as_deref());

    let model = EffectiveModelSnapshot {
        override_model,
        dispatch_role_model,
        role_model,
        effective,
        source,
        default_model,
        default_source,
    };
    ChannelLaunchSettings {
        model,
        saved_effort,
        yaml_effort,
        channel,
    }
}

pub(in crate::services::discord) async fn current_working_dir(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) -> Option<String> {
    let deadline = crate::utils::bridge_deadline::current();
    if let Some(path) = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .and_then(|session| session.current_path.clone())
    } {
        return Some(path);
    }

    load_last_session_path_async(
        shared.pg_pool.as_ref(),
        &shared.token_hash,
        channel_id.get(),
        deadline,
    )
    .await
}

fn runtime_model_for_turn(
    provider: &ProviderKind,
    effective_model: &str,
    source: &'static str,
) -> Option<String> {
    if source == PROVIDER_DEFAULT_SOURCE && effective_model.eq_ignore_ascii_case("default") {
        provider
            .default_model_behavior()
            .runtime_model
            .map(ToString::to_string)
    } else {
        Some(effective_model.to_string())
    }
}

mod effort;
pub(super) mod provider_settings;
pub(in crate::services::discord) use effort::{
    channel_effort_level, channel_model_and_effort, effort_entry_choices, herdr_codex,
    herdr_codex_thread_refusal, herdr_now, update_channel_effort, validate_effort_entry,
};
pub(in crate::services::discord) use provider_settings::{
    claude_local_tui_relaunch_applies, pending_relaunch, update_channel_codex_goals,
    update_channel_fast_mode, update_channel_model_override,
};

pub(in crate::services::discord) fn would_channel_model_override_change(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    next_override: Option<&str>,
) -> bool {
    let current_override = shared
        .overrides
        .model_overrides
        .get(&channel_id)
        .map(|value| value.clone());
    !same_model_override(current_override.as_deref(), next_override)
}

pub(in crate::services::discord) async fn resolve_model_for_turn(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
) -> Option<String> {
    channel_launch_settings(shared, channel_id)
        .await
        .model_for_turn(provider)
}

fn prune_model_picker_pending(shared: &Arc<SharedData>) {
    let now = Instant::now();
    let expired: Vec<_> = shared
        .overrides
        .model_picker_pending
        .iter()
        .filter_map(|entry| {
            if now.duration_since(entry.updated_at) > MODEL_PICKER_PENDING_TTL {
                Some(*entry.key())
            } else {
                None
            }
        })
        .collect();

    for message_id in expired {
        shared.overrides.model_picker_pending.remove(&message_id);
    }
}

pub(in crate::services::discord) fn remember_model_picker_pending(
    shared: &Arc<SharedData>,
    message_id: serenity::MessageId,
    owner_user_id: serenity::UserId,
    target_channel_id: serenity::ChannelId,
    pending_model: Option<String>,
) {
    prune_model_picker_pending(shared);
    shared.overrides.model_picker_pending.insert(
        message_id,
        super::super::ModelPickerPendingState {
            owner_user_id,
            target_channel_id,
            pending_model,
            updated_at: Instant::now(),
        },
    );
}

pub(in crate::services::discord) fn clear_model_picker_pending(
    shared: &Arc<SharedData>,
    message_id: serenity::MessageId,
) {
    shared.overrides.model_picker_pending.remove(&message_id);
}

pub(in crate::services::discord) fn model_picker_pending_to_override(
    pending_model: Option<&str>,
) -> Option<Option<String>> {
    match pending_model {
        None => None,
        Some(value) if is_default_picker_value(value) => Some(None),
        Some(value) => Some(Some(value.to_string())),
    }
}

pub(in crate::services::discord) fn build_model_picker_custom_id(
    target_channel_id: serenity::ChannelId,
) -> String {
    format!("{}:{}", MODEL_PICKER_CUSTOM_ID, target_channel_id.get())
}

pub(in crate::services::discord) fn build_model_submit_custom_id(
    target_channel_id: serenity::ChannelId,
) -> String {
    format!("{}:{}", MODEL_SUBMIT_CUSTOM_ID, target_channel_id.get())
}

pub(in crate::services::discord) fn build_model_reset_custom_id(
    target_channel_id: serenity::ChannelId,
) -> String {
    format!("{}:{}", MODEL_RESET_CUSTOM_ID, target_channel_id.get())
}

pub(in crate::services::discord) fn build_model_cancel_custom_id(
    target_channel_id: serenity::ChannelId,
) -> String {
    format!("{}:{}", MODEL_CANCEL_CUSTOM_ID, target_channel_id.get())
}

pub(in crate::services::discord) fn parse_model_picker_custom_id(
    custom_id: &str,
    fallback_channel_id: serenity::ChannelId,
) -> Option<(ModelPickerAction, serenity::ChannelId)> {
    fn parse_target(
        custom_id: &str,
        prefix: &str,
        fallback_channel_id: serenity::ChannelId,
    ) -> Option<serenity::ChannelId> {
        if custom_id == prefix {
            return Some(fallback_channel_id);
        }

        let raw_id = custom_id.strip_prefix(prefix)?.strip_prefix(':')?;
        let parsed = raw_id.parse::<u64>().ok()?;
        Some(serenity::ChannelId::new(parsed))
    }

    parse_target(custom_id, MODEL_PICKER_CUSTOM_ID, fallback_channel_id)
        .map(|channel_id| (ModelPickerAction::Select, channel_id))
        .or_else(|| {
            parse_target(custom_id, MODEL_SUBMIT_CUSTOM_ID, fallback_channel_id)
                .map(|channel_id| (ModelPickerAction::Submit, channel_id))
        })
        .or_else(|| {
            parse_target(custom_id, MODEL_RESET_CUSTOM_ID, fallback_channel_id)
                .map(|channel_id| (ModelPickerAction::Reset, channel_id))
        })
        .or_else(|| {
            parse_target(custom_id, MODEL_CANCEL_CUSTOM_ID, fallback_channel_id)
                .map(|channel_id| (ModelPickerAction::Cancel, channel_id))
        })
}

pub(in crate::services::discord) fn build_model_picker_embed_from_snapshot(
    snapshot: &EffectiveModelSnapshot,
    provider: &ProviderKind,
    pending_model: Option<&str>,
    notice: Option<&str>,
    working_dir: Option<&str>,
) -> serenity::CreateEmbed {
    let lines = build_model_picker_summary_lines(
        provider,
        &snapshot.effective,
        snapshot.source,
        pending_model,
        snapshot.override_model.as_deref(),
        notice,
        working_dir,
    );
    serenity::CreateEmbed::new()
        .title("Model Picker")
        .description(lines.join("\n"))
        .color(provider_card_color(provider))
}

pub(in crate::services::discord) fn build_model_picker_action_rows(
    target_channel_id: serenity::ChannelId,
    provider: &ProviderKind,
    pending_model: Option<&str>,
    override_model: Option<&str>,
    default_model: &str,
    default_source: &'static str,
    working_dir: Option<&str>,
) -> Vec<serenity::CreateActionRow> {
    let menu = serenity::CreateSelectMenu::new(
        build_model_picker_custom_id(target_channel_id),
        serenity::CreateSelectMenuKind::String {
            options: build_model_picker_options(
                provider,
                pending_model,
                override_model,
                default_model,
                default_source,
                working_dir,
            ),
        },
    )
    .placeholder("모델 선택")
    .min_values(1)
    .max_values(1);

    let can_submit = has_pending_model_change(pending_model, override_model);

    let submit_button =
        serenity::CreateButton::new(build_model_submit_custom_id(target_channel_id))
            .label(MODEL_PICKER_SUBMIT_LABEL)
            .style(serenity::ButtonStyle::Primary)
            .disabled(!can_submit);

    let can_reset = override_model.is_some()
        || pending_model.is_some_and(|pending| !is_default_picker_value(pending));
    let reset_button = serenity::CreateButton::new(build_model_reset_custom_id(target_channel_id))
        .label(MODEL_PICKER_RESET_LABEL)
        .style(serenity::ButtonStyle::Secondary)
        .disabled(!can_reset);

    let cancel_button =
        serenity::CreateButton::new(build_model_cancel_custom_id(target_channel_id))
            .label(MODEL_PICKER_CANCEL_LABEL)
            .style(serenity::ButtonStyle::Danger);

    vec![
        serenity::CreateActionRow::SelectMenu(menu),
        serenity::CreateActionRow::Buttons(vec![submit_button, reset_button, cancel_button]),
    ]
}

pub(in crate::services::discord) fn build_model_picker_components_from_snapshot(
    snapshot: &EffectiveModelSnapshot,
    target_channel_id: serenity::ChannelId,
    provider: &ProviderKind,
    pending_model: Option<&str>,
    working_dir: Option<&str>,
) -> Vec<serenity::CreateActionRow> {
    build_model_picker_action_rows(
        target_channel_id,
        provider,
        pending_model,
        snapshot.override_model.as_deref(),
        &snapshot.default_model,
        snapshot.default_source,
        working_dir,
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

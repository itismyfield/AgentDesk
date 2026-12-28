use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::services::discord::id_bridge;
use crate::services::discord::text_reply;
use std::sync::Arc;
use std::time::{Duration, Instant};

use poise::serenity_prelude as serenity;

use super::super::model_catalog::is_default_picker_value;
pub(in crate::services::discord) use super::super::model_catalog::launch::{
    EffectiveModelSnapshot, effective_model_snapshot, model_grade_replaces_configured_effort,
    model_picker_pending_to_override, resolve_model_for_turn,
};
#[cfg(test)]
use super::super::model_catalog::launch::{channel_effort_level, turn_launch_settings};
use super::super::settings::save_bot_settings;
use super::super::{Context, Error, SharedData, check_auth, check_owner};
use super::model_ui::{
    build_model_picker_options, build_model_picker_summary_lines, provider_card_color,
};
use crate::domain::provider::ProviderKind;

const MODEL_PICKER_PENDING_TTL: Duration = Duration::from_secs(30 * 60);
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

pub(super) async fn feature_target(ctx: Context<'_>) -> (ProviderKind, Option<String>) {
    let mut name = super::autocomplete::routed_name(ctx).await;
    let (data, channel) = (ctx.data(), id_bridge::channel_id(ctx.channel_id()));
    if name.is_none() {
        let http = data.shared.provider_http(ctx.serenity_context());
        name = super::super::session_runtime::fallback_channel_name(&(&http).into(), channel).await;
    }
    channel_target(&data.shared, channel, &data.provider, name).await
}

use adk_discord::services::discord::commands::config::channel;
use adk_discord::services::discord::commands::config::effort;
#[path = "config"]
pub(super) mod provider_settings {
    #[cfg(test)]
    use super::*;
    pub(crate) use adk_discord::services::discord::commands::config::provider_settings::*;
    #[cfg(test)]
    mod truthful_tests {
        use super::super::session_override_cluster_characterization_tests::{
            isolate_persistence, test_rt,
        };
        use super::*;
        use crate::services::discord::make_shared_data_for_tests;

        #[test]
        fn truthful_failed_fast_save_never_publishes_or_resets() {
            let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
            let root = tempfile::tempdir().unwrap();
            let _env = isolate_persistence(root.path());
            std::fs::create_dir_all(root.path().join("config/bot_settings.json")).unwrap();
            let shared = make_shared_data_for_tests();
            let rt = test_rt();
            let [fast, channel] = [648611, 6486].map(crate::domain::ids::ChannelId::new);
            let provider = ProviderKind::Codex;
            let save = update_channel_fast_mode(&shared, "test-token", fast, &provider, true, fast);
            assert!(rt.block_on(save).is_err());
            let current = shared.channel_fast_mode_setting(fast);
            assert!(rt.block_on(current).is_none());

            let result = rt.block_on(update_channel_model_override(
                &shared,
                "test-token",
                channel,
                &ProviderKind::Codex,
                Some("model-a".into()),
            ));
            assert!(result.is_err());
            assert!(!shared.overrides.model_overrides.contains_key(&channel));
            #[cfg(unix)]
            rt.block_on(async {
                let discord =
                    crate::services::discord::admin_host_guard::tests::Recorder::start().await;
                let _rest = crate::services::discord::shared_state::test_rest::install(
                    discord.http.clone(),
                );
                let reset = crate::services::discord::commands::reset_provider_session_if_pending;
                for id in [fast, channel] {
                    assert!(
                        reset((&discord.http).into(), &shared, &provider, id, id, None)
                            .await
                            .is_none()
                    );
                }
                assert!(discord.take().is_empty());
            });
        }

        #[cfg(unix)]
        #[tokio::test]
        async fn truthful_foreign_database_owner_is_named_and_blocks_before_save_pg() {
            let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
            let _hosts = crate::config::session_hosts::force_for_test(Some("gateway"), &[]);
            let config_root = tempfile::tempdir().unwrap();
            let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_CONFIG",
                &config_root.path().join("missing.yaml"),
            );
            let (db, pool) = crate::services::discord::host_defer_gate::tests::postgres().await;
            super::revision_tests::seed_worker(&pool, "remote-owner", "online").await;
            sqlx::query("INSERT INTO sessions (session_key, provider, channel_id, instance_id, status, last_heartbeat) VALUES ('settings-owner', 'codex', '648640', 'remote-owner', 'idle', NOW())")
            .execute(&pool).await.unwrap();
            let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
            let channel = crate::domain::ids::ChannelId::new(648640);
            let error = update_channel_model_override(
                &shared,
                "test-token",
                channel,
                &ProviderKind::Codex,
                Some("model-a".into()),
            )
            .await
            .unwrap_err();
            assert!(
                error.to_string().contains("노드 `remote-owner` 소유"),
                "{error}"
            );
            assert!(!shared.overrides.model_overrides.contains_key(&channel));
            let saved = crate::services::discord::settings::load_bot_settings("test-token");
            assert!(saved.channel_model_overrides.is_empty());
            pool.close().await;
            db.drop().await;
        }
    }

    #[cfg(test)]
    #[path = "provider_settings/revision_tests.rs"]
    mod revision_tests;

    #[cfg(test)]
    #[path = "provider_settings_snapshot_tests.rs"]
    mod snapshot_tests;

    #[cfg(test)]
    #[path = "provider_settings_thread_owner_tests.rs"]
    mod thread_owner_tests;
}
#[cfg(test)]
use channel::current_working_dir;
pub(in crate::services::discord) use channel::{channel_target, session_toggle_reset_line};
#[cfg(test)]
pub(in crate::services::discord) use effort::channel_model_and_effort;
pub(in crate::services::discord) use effort::{
    effort_entry_choices, update_channel_effort, validate_effort_entry,
};
pub(in crate::services::discord) use provider_settings::{
    session_endpoint, update_channel_fast_mode, update_channel_model_override,
};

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
    message_id: MessageId,
    owner_user_id: UserId,
    target_channel_id: ChannelId,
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
    message_id: MessageId,
) {
    shared.overrides.model_picker_pending.remove(&message_id);
}

impl ModelPickerAction {
    fn prefix(self) -> &'static str {
        match self {
            Self::Select => "agentdesk:model-picker",
            Self::Submit => "agentdesk:model-submit",
            Self::Reset => "agentdesk:model-reset",
            Self::Cancel => "agentdesk:model-cancel",
        }
    }

    fn custom_id(self, target: ChannelId) -> String {
        format!("{}:{}", self.prefix(), target.get())
    }
}

pub(in crate::services::discord) fn parse_model_picker_custom_id(
    custom_id: &str,
    fallback_channel_id: ChannelId,
) -> Option<(ModelPickerAction, ChannelId)> {
    use ModelPickerAction::*;
    [Select, Submit, Reset, Cancel]
        .into_iter()
        .find_map(|action| {
            let suffix = custom_id.strip_prefix(action.prefix())?;
            let target = if suffix.is_empty() {
                fallback_channel_id
            } else {
                ChannelId::new(
                    suffix
                        .strip_prefix(':')?
                        .parse::<std::num::NonZeroU64>()
                        .ok()?
                        .get(),
                )
            };
            Some((action, target))
        })
}

pub(in crate::services::discord) fn build_model_picker_embed_from_snapshot(
    snapshot: &EffectiveModelSnapshot,
    provider: &ProviderKind,
    pending_model: Option<&str>,
    notice: Option<&str>,
) -> serenity::CreateEmbed {
    let lines = build_model_picker_summary_lines(
        provider,
        &snapshot.effective,
        snapshot.source,
        pending_model,
        snapshot.override_model.as_deref(),
        snapshot.replaces_own_effort(provider, pending_model),
        notice,
    );
    serenity::CreateEmbed::new()
        .title("Model Picker")
        .description(lines.join("\n"))
        .color(provider_card_color(provider))
}

fn build_model_picker_action_rows(
    target_channel_id: ChannelId,
    provider: &ProviderKind,
    pending_model: Option<&str>,
    snapshot: &EffectiveModelSnapshot,
) -> Vec<serenity::CreateActionRow> {
    let menu = serenity::CreateSelectMenu::new(
        ModelPickerAction::Select.custom_id(target_channel_id),
        serenity::CreateSelectMenuKind::String {
            options: build_model_picker_options(
                provider,
                pending_model,
                snapshot.override_model.as_deref(),
                &snapshot.default_model,
                snapshot.default_source,
            ),
        },
    )
    .placeholder("모델 선택")
    .min_values(1)
    .max_values(1);

    let can_submit = snapshot.can_save(provider, pending_model);

    let submit_button =
        serenity::CreateButton::new(ModelPickerAction::Submit.custom_id(target_channel_id))
            .label(MODEL_PICKER_SUBMIT_LABEL)
            .style(serenity::ButtonStyle::Primary)
            .disabled(!can_submit);

    let can_reset = snapshot.override_model.is_some()
        || pending_model.is_some_and(|pending| !is_default_picker_value(pending));
    let reset_button =
        serenity::CreateButton::new(ModelPickerAction::Reset.custom_id(target_channel_id))
            .label(MODEL_PICKER_RESET_LABEL)
            .style(serenity::ButtonStyle::Secondary)
            .disabled(!can_reset);

    let cancel_button =
        serenity::CreateButton::new(ModelPickerAction::Cancel.custom_id(target_channel_id))
            .label(MODEL_PICKER_CANCEL_LABEL)
            .style(serenity::ButtonStyle::Danger);

    vec![
        serenity::CreateActionRow::SelectMenu(menu),
        serenity::CreateActionRow::Buttons(vec![submit_button, reset_button, cancel_button]),
    ]
}

pub(in crate::services::discord) async fn build_model_picker_components_from_snapshot(
    snapshot: EffectiveModelSnapshot,
    target_channel_id: ChannelId,
    provider: ProviderKind,
    pending_model: Option<String>,
) -> Result<Vec<serenity::CreateActionRow>, tokio::task::JoinError> {
    tokio::task::spawn_blocking(move || {
        build_model_picker_action_rows(
            target_channel_id,
            &provider,
            pending_model.as_deref(),
            &snapshot,
        )
    })
    .await
}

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
    let author_id = id_bridge::user_id(ctx.author().id);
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
        text_reply::say(ctx, "Only the owner can change public access.").await?;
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

    text_reply::say(
        ctx,
        format!("{response}\n\n{}", build_allowall_policy_note()),
    )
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
        let channel = ChannelId::new(6487);
        let rt = test_rt();
        let result = rt.block_on(update_channel_fast_mode(
            &shared,
            "test-token",
            channel,
            &ProviderKind::Codex,
            true,
            channel,
        ));
        assert!(result.is_err());
        let current = shared.channel_fast_mode_setting(channel);
        assert!(rt.block_on(current).is_none());
        let saved = crate::services::discord::settings::load_bot_settings("test-token");
        assert!(saved.channel_fast_modes.is_empty());
        assert!(saved.channel_fast_mode_reset_pending.is_empty());
    }
}

#[cfg(test)]
pub(in crate::services::discord::commands) use session_override_cluster_characterization_tests::test_rt;

#[cfg(test)]
mod effort_settings_tests;

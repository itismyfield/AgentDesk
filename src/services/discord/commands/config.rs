use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use crate::services::chat::outbound::bot_http::provider_http;
use crate::services::chat::outbound::channel::turn_io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use poise::serenity_prelude as serenity;

pub(in crate::services::chat) use super::super::models::launch::{
    EffectiveModelSnapshot, effective_model_snapshot, model_grade_replaces_configured_effort,
    model_picker_pending_to_override, resolve_model_for_turn,
};
use super::super::models::{
    SOURCE_PROVIDER_DEFAULT, is_auto_picker_value, is_default_picker_value,
};
use super::super::{Error, SharedData, check_auth, check_owner, formatting::Context};
use super::model_ui::{
    add_auto_picker_option, build_model_picker_option_specs, build_model_picker_options,
    build_model_picker_summary_lines, provider_card_color,
};
use crate::domain::provider::ProviderKind;

const MODEL_PICKER_PENDING_TTL: Duration = Duration::from_secs(30 * 60);
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::services::chat) enum ModelPickerAction {
    Select(Option<ProviderKind>),
    Submit,
    Reset,
    Cancel,
}

pub(super) async fn feature_target(ctx: Context<'_>) -> (ProviderKind, Option<String>) {
    let mut name = super::autocomplete::routed_name(ctx).await;
    let (data, channel) = (ctx.data(), ids::channel_id(ctx.channel_id()));
    if name.is_none() {
        let http = provider_http(&data.shared.http, ctx.serenity_context());
        name = super::super::session_runtime::fallback_channel_name(&turn_io(&http), channel)
            .await
            .ok()
            .flatten();
    }
    channel_target(&data.shared, channel, &data.provider, name).await
}

#[path = "../../chat/actions/config/channel.rs"]
pub mod channel;
#[path = "../../chat/actions/effort.rs"]
pub mod effort;
#[path = "../../chat/actions/provider_settings.rs"]
pub mod provider_settings;
#[cfg(test)]
#[path = "config"]
mod provider_settings_host {
    pub(crate) use super::provider_settings::*;
    #[cfg(test)]
    use super::*;
    #[cfg(test)]
    mod truthful_tests {
        use super::super::session_override_cluster_characterization_tests::{
            isolate_persistence, test_rt,
        };
        use super::*;
        use crate::services::chat::make_shared_data_for_tests;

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
                    crate::services::chat::admin_host_guard::tests::Recorder::start().await;
                let _rest =
                    crate::services::chat::outbound::test_rest::install(discord.http.clone());
                let reset =
                    crate::services::chat::actions::control::reset_provider_session_if_pending;
                for id in [fast, channel] {
                    assert!(
                        reset(turn_io(&discord.http), &shared, &provider, id, id, None)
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
            let (db, pool) = crate::services::chat::host_defer_gate::tests::postgres().await;
            super::revision_tests::seed_worker(&pool, "remote-owner", "online").await;
            sqlx::query("INSERT INTO sessions (session_key, provider, channel_id, instance_id, status, last_heartbeat) VALUES ('settings-owner', 'codex', '648640', 'remote-owner', 'idle', NOW())")
            .execute(&pool).await.unwrap();
            let shared =
                crate::services::chat::make_shared_data_for_tests_with_storage(Some(pool.clone()));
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
                error.to_string().contains("컴퓨터 `remote-owner`가 맡은"),
                "{error}"
            );
            assert!(!shared.overrides.model_overrides.contains_key(&channel));
            let saved = crate::services::chat::settings::load_bot_settings("test-token");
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
pub(in crate::services::chat) use channel::{channel_target, session_toggle_reset_line};
pub(in crate::services::chat) use effort::effort_entry_choices;
#[cfg(any(test, feature = "test-support"))]
use effort::validate_effort_entry;
#[cfg(any(test, feature = "test-support"))]
pub use effort::{channel_model_and_effort, update_channel_effort};
pub(in crate::services::chat) use provider_settings::{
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

pub(in crate::services::chat) fn remember_model_picker_pending(
    shared: &Arc<SharedData>,
    message_id: MessageId,
    owner_user_id: UserId,
    target_channel_id: ChannelId,
    provider: ProviderKind,
) {
    prune_model_picker_pending(shared);
    shared.overrides.model_picker_pending.insert(
        message_id,
        super::super::ModelPickerPendingState {
            owner_user_id,
            target_channel_id,
            provider,
            pending_model: None,
            updated_at: Instant::now(),
        },
    );
}

pub(in crate::services::chat) fn clear_model_picker_pending(
    shared: &Arc<SharedData>,
    message_id: MessageId,
) {
    shared.overrides.model_picker_pending.remove(&message_id);
}

impl ModelPickerAction {
    fn prefix(&self) -> &'static str {
        match self {
            Self::Select(_) => "agentdesk:model-picker",
            Self::Submit => "agentdesk:model-submit",
            Self::Reset => "agentdesk:model-reset",
            Self::Cancel => "agentdesk:model-cancel",
        }
    }

    fn custom_id(self, target: ChannelId) -> String {
        let id = format!("{}:{}", self.prefix(), target.get());
        match self {
            Self::Select(Some(p)) => format!("{id}:{}", p.as_str()),
            _ => id,
        }
    }
}

pub(in crate::services::chat) fn parse_model_picker_custom_id(
    custom_id: &str,
    fallback_channel_id: ChannelId,
) -> Option<(ModelPickerAction, ChannelId)> {
    use ModelPickerAction::*;
    [Select(None), Submit, Reset, Cancel]
        .into_iter()
        .find_map(|action| {
            let suffix = custom_id.strip_prefix(action.prefix())?;
            let (action, suffix) = match (&action, suffix.rsplit_once(':')) {
                (Select(_), Some((channel, id))) if !channel.is_empty() => {
                    let p = super::session::PROVIDERS
                        .into_iter()
                        .find(|p| p.as_str() == id)?;
                    (Select(Some(p)), channel)
                }
                _ => (action, suffix),
            };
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

#[derive(Clone, Copy, Default)]
pub(in crate::services::chat) struct ModelPickerAutoMode {
    pub enabled: Option<bool>,
    pub selectable: bool,
}

pub(in crate::services::chat) async fn model_picker_auto_mode(
    pool: Option<&sqlx::PgPool>,
    channel: ChannelId,
) -> ModelPickerAutoMode {
    if crate::services::chat::e2e_control::is_e2e_channel(channel) {
        return ModelPickerAutoMode::default();
    }
    let Some(pool) = pool else {
        return ModelPickerAutoMode::default();
    };
    let parent = crate::services::chat::session_runtime::known_thread_parent(channel)
        .unwrap_or(channel.get());
    let enabled = crate::db::agents::auto_channel_mode(pool, channel.get(), parent)
        .await
        .ok();
    ModelPickerAutoMode {
        enabled,
        selectable: enabled.is_some() && crate::services::chat::models::auto::available(),
    }
}

pub(in crate::services::chat) fn build_model_picker_embed_from_snapshot(
    snapshot: &EffectiveModelSnapshot,
    provider: &ProviderKind,
    pending_model: Option<&str>,
    notice: Option<&str>,
    can_switch: bool,
    auto_mode: ModelPickerAutoMode,
) -> serenity::CreateEmbed {
    let pending_model = pending_model.filter(|value| {
        auto_mode.selectable
            || !value
                .split_once('|')
                .is_some_and(|(_, value)| is_auto_picker_value(value))
    });
    let mut lines =
        build_model_picker_summary_lines(provider, &snapshot.effective, pending_model, notice)
            .to_vec();
    if let Some(enabled) = auto_mode.enabled {
        lines.insert(
            2,
            format!("모델 선택 방식 · {}", if enabled { "오토" } else { "수동" }),
        );
    }
    serenity::CreateEmbed::new()
        .title(if can_switch {
            "AI와 모델 선택"
        } else {
            "모델 선택"
        })
        .description(lines.join("\n"))
        .color(provider_card_color(provider))
}

fn build_model_picker_action_rows(
    target_channel_id: ChannelId,
    provider: &ProviderKind,
    pending_model: Option<&str>,
    snapshot: &EffectiveModelSnapshot,
    can_switch: bool,
    auto_mode: ModelPickerAutoMode,
) -> Vec<serenity::CreateActionRow> {
    let mut rows = Vec::new();
    for p in super::session::selectable_providers(provider, can_switch) {
        let active = &p == provider;
        let selected = pending_model.and_then(|raw| match raw.split_once('|') {
            Some((id, value)) => (id == p.as_str()).then_some(value),
            None => active.then_some(raw),
        });
        let mut entries = build_model_picker_option_specs(
            &p,
            selected,
            snapshot
                .override_model
                .as_deref()
                .filter(|_| active && pending_model.is_none()),
            if active {
                &snapshot.default_model
            } else {
                "default"
            },
            if active {
                snapshot.default_source
            } else {
                SOURCE_PROVIDER_DEFAULT
            },
        );
        if active {
            add_auto_picker_option(
                &mut entries,
                auto_mode.enabled.filter(|_| auto_mode.selectable),
                selected.or(pending_model),
            );
        }
        let menu = serenity::CreateSelectMenu::new(
            ModelPickerAction::Select(Some(p.clone())).custom_id(target_channel_id),
            serenity::CreateSelectMenuKind::String {
                options: build_model_picker_options(entries),
            },
        )
        .placeholder(format!("{} 모델 선택", p.display_name()))
        .min_values(1)
        .max_values(1);
        rows.push(serenity::CreateActionRow::SelectMenu(menu));
    }

    let pending_auto = pending_model
        .and_then(|raw| raw.split_once('|'))
        .is_some_and(|(_, value)| is_auto_picker_value(value));
    let can_submit = if pending_auto {
        auto_mode.selectable
    } else {
        pending_model.is_some_and(|value| value.contains('|'))
            || snapshot.can_save(provider, pending_model)
    };

    use ModelPickerAction::*;
    use serenity::ButtonStyle::*;
    let button = |action: ModelPickerAction, label: &'static str, style, enabled: bool| {
        serenity::CreateButton::new(action.custom_id(target_channel_id))
            .label(label)
            .style(style)
            .disabled(!enabled)
    };
    let submit_button = button(Submit, "저장", Primary, can_submit);
    let reset_button = button(
        Reset,
        "기본값",
        Secondary,
        auto_mode.enabled == Some(true)
            || snapshot.override_model.is_some()
            || pending_model.is_some_and(|pending| !is_default_picker_value(pending)),
    );
    let cancel_button = button(Cancel, "취소", Danger, true);
    rows.push(serenity::CreateActionRow::Buttons(vec![
        submit_button,
        reset_button,
        cancel_button,
    ]));
    rows
}

#[test]
fn picker_menu_ids_identify_the_provider_and_keep_the_target_channel() {
    let channel = ChannelId::new(42);
    let mut ids = std::collections::HashSet::new();
    for provider in super::session::PROVIDERS {
        assert!(super::session::selectable_providers(&provider, false).eq([provider.clone()]));
        assert!(
            super::session::selectable_providers(&provider, true).eq(super::session::PROVIDERS)
        );
        let action = ModelPickerAction::Select(Some(provider));
        let id = action.clone().custom_id(channel);
        assert!(ids.insert(id.clone()));
        assert_eq!(
            parse_model_picker_custom_id(&id, ChannelId::new(1)),
            Some((action, channel))
        );
    }
    assert_eq!(ids.len(), 3);
    assert_eq!(
        parse_model_picker_custom_id("agentdesk:model-picker:42", ChannelId::new(1)),
        Some((ModelPickerAction::Select(None), channel))
    );
    assert!(parse_model_picker_custom_id("agentdesk:model-picker:42:unknown", channel).is_none());
}

pub(in crate::services::chat) async fn build_model_picker_components_from_snapshot(
    snapshot: EffectiveModelSnapshot,
    target_channel_id: ChannelId,
    provider: ProviderKind,
    pending_model: Option<String>,
    can_switch: bool,
    auto_mode: ModelPickerAutoMode,
) -> Result<Vec<serenity::CreateActionRow>, tokio::task::JoinError> {
    tokio::task::spawn_blocking(move || {
        build_model_picker_action_rows(
            target_channel_id,
            &provider,
            pending_model.as_deref(),
            &snapshot,
            can_switch,
            auto_mode,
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

#[doc = "모든 사용자의 봇 사용을 허용하거나 차단합니다 (소유자 전용)"]
#[poise::command(slash_command, rename = "allowall")]
pub(in crate::services::chat) async fn cmd_allowall(
    ctx: Context<'_>,
    #[description = "공개 접근 허용(on), 차단(off), 현재 설정 확인(status)"] action: AllowAllAction,
) -> Result<(), Error> {
    let author_id = ids::user_id(ctx.author().id);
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
        text_reply::say(ctx, "공개 접근 권한은 소유자만 바꿀 수 있어요.").await?;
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
        if action != AllowAllAction::Status
            && settings
                .set_allow_all_users(&ctx.data().token, action == AllowAllAction::On)
                .is_err()
        {
            drop(settings);
            text_reply::say(
                ctx,
                "공개 접근 설정을 저장하지 못했어요. 이전 설정을 유지해요.",
            )
            .await?;
            return Ok(());
        }
        if settings.allow_all_users {
            "공개 접근이 켜져 있어요. 허용된 채널에서는 누구나 이 봇과 대화할 수 있어요."
        } else {
            "공개 접근이 꺼져 있어요. 소유자와 허용된 사용자만 이 봇과 대화할 수 있어요."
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
    "**주의** 이 설정은 이 컴퓨터의 이 봇에만 적용돼요. 에이전트가 권한을 다시 묻지 않아 대화할 수 있는 사람은 누구나 이 컴퓨터에서 명령을 실행시킬 수 있어요. `/allowall`은 소유자만 쓸 수 있어요."
}

#[cfg(all(test, unix))]
#[path = "config/allowall_tests.rs"]
mod allowall_tests;

#[cfg(test)]
#[path = "config/session_override_cluster_characterization_tests"]
mod session_override_cluster_characterization_tests {
    use super::*;

    use crate::services::chat::make_shared_data_for_tests;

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

    pub(in crate::services::chat::actions) fn test_rt() -> tokio::runtime::Runtime {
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
        let saved = crate::services::chat::settings::load_bot_settings("test-token");
        assert!(saved.channel_fast_modes.is_empty());
        assert!(saved.channel_fast_mode_reset_pending.is_empty());
    }
}

#[cfg(test)]
#[path = "config/effort_settings_tests.rs"]
mod effort_settings_tests;

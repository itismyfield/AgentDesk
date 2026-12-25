use crate::services::discord::text_reply;

use std::time::{Duration, Instant};

use poise::serenity_prelude as serenity;

use crate::services::discord::model_catalog::is_default_picker_value;
use crate::services::provider::ProviderKind;

use super::commands::ProviderSettingsExt;
use super::commands::channel_settings::{SettingOutcome, SettingOutcome::*, SettingResult, Target};
use super::picker_components::{ephemeral_reply, selected_string_value};
use super::{Data, Error, check_auth};

pub(super) fn build_model_picker_close_response() -> serenity::CreateInteractionResponse {
    serenity::CreateInteractionResponse::Acknowledge
}

pub(super) fn build_model_picker_saved_response(
    content: impl Into<String>,
) -> serenity::CreateInteractionResponse {
    serenity::CreateInteractionResponse::UpdateMessage(
        text_reply::response()
            .content(content)
            .embeds(Vec::new())
            .components(Vec::new()),
    )
}

async fn close_model_picker_interaction(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
) -> Result<(), Error> {
    component
        .create_response(ctx, build_model_picker_close_response())
        .await?;
    let _ =
        adk_runtime::services::discord_http::admitted(component.message.delete(&ctx.http)).await;

    Ok(())
}

fn model_picker_save_result_response(
    result: std::io::Result<String>,
) -> serenity::CreateInteractionResponse {
    match result {
        Ok(notice) => build_model_picker_saved_response(notice),
        Err(error) => serenity::CreateInteractionResponse::Message(
            text_reply::response()
                .content(format!("모델 설정을 저장하지 못했습니다: {error}"))
                .ephemeral(true),
        ),
    }
}

pub(super) async fn persist_model_picker_notice(
    shared: &std::sync::Arc<super::SharedData>,
    token: &str,
    channel: serenity::ChannelId,
    provider: &crate::services::provider::ProviderKind,
    next: Option<Option<String>>,
) -> std::io::Result<String> {
    save_model(shared, token, channel, provider, next)
        .await
        .map(|(_, notice)| notice)
        .map_err(|(_, error)| error)
}

impl Target<'_> {
    pub(super) async fn set_model(self, value: String) -> SettingResult {
        let Self {
            shared,
            token,
            channel,
        } = self;
        let provider = &shared.provider;
        if !super::commands::provider_supports_model_override(provider) {
            return (
                Refused,
                "Model override is unavailable for this channel’s provider.".into(),
            );
        }
        let model = if value.trim() == "default" {
            None
        } else {
            match validated_model(provider.clone(), value).await {
                Ok(Ok(model)) => Some(model),
                Ok(Err(reason)) => return (Refused, reason),
                Err(error) => return (Failed, error.to_string()),
            }
        };
        save_model(shared, token, channel, provider, Some(model))
            .await
            .unwrap_or_else(|(outcome, error)| (outcome, error.to_string()))
    }
}

fn validated_model(
    provider: ProviderKind,
    value: String,
) -> tokio::task::JoinHandle<Result<String, String>> {
    tokio::task::spawn_blocking(move || super::commands::validate_model_input(&provider, &value))
}

async fn save_model(
    shared: &std::sync::Arc<super::SharedData>,
    token: &str,
    channel: serenity::ChannelId,
    provider: &ProviderKind,
    next: Option<Option<String>>,
) -> Result<SettingResult, (SettingOutcome, std::io::Error)> {
    shared
        .check_settings_owner(provider, channel)
        .await
        .map_err(|error| (Refused, error))?;
    if next.is_some() && super::e2e_control::is_e2e_channel(channel) {
        return Ok((
            Refused,
            "E2E 채널의 모델은 채널 설정 파일에서 지정합니다.".into(),
        ));
    }
    let Some(model) = next else {
        return Ok((Unchanged, model_picker_no_change_notice()));
    };
    let update = super::commands::update_channel_model_override;
    let change = match update(shared, token, channel, provider, model.clone()).await {
        Ok(Some(change)) => change,
        Ok(None) => return Ok((Unchanged, model_picker_no_change_notice())),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => {
            return Err((Refused, error));
        }
        Err(error) => return Err((Failed, error)),
    };
    let saved = model.as_deref();
    let key = channel.get().to_string();
    let relaunch = shared
        .settings
        .read()
        .await
        .channel_relaunch_pending
        .contains(&key);
    let mut notice = model_picker_change_notice(
        provider,
        saved,
        relaunch,
        shared
            .overrides
            .model_session_reset_pending
            .contains(&channel),
    );
    if change.effort_reset {
        notice.push_str(match saved {
            Some(_) => "\n저장된 effort를 지우고 effort도 모델 이름의 등급으로 바꿨습니다.",
            None => "\n기본 모델이 저장된 effort를 지원하지 않아 effort도 기본값으로 되돌렸습니다.",
        });
    } else if super::commands::model_grade_replaces_configured_effort(shared, channel, provider)
        .await
    {
        notice.push_str("\n상위 채널이나 설정 파일의 effort 대신 모델 이름의 등급으로 실행합니다.");
    }
    Ok((Deferred, notice))
}

fn model_picker_change_notice(
    provider: &crate::services::provider::ProviderKind,
    saved: Option<&str>,
    relaunch: bool,
    reset_pending: bool,
) -> String {
    if *provider == ProviderKind::Antigravity && !reset_pending {
        return format!("{} 다음 턴부터 적용됩니다.", model_picker_saved(saved));
    }
    let mut notice = if relaunch {
        model_picker_relaunch_notice(saved)
    } else {
        model_picker_submit_notice(saved, reset_pending)
    };
    if (relaunch || !reset_pending) && provider.supports_resume() {
        notice.push_str(
            " 기존 세션 ID가 있으면 `/restart`로 대화를 유지한 채 바로 적용할 수 있습니다.",
        );
    }
    notice
}

fn model_picker_submit_notice(saved_model: Option<&str>, reset_pending: bool) -> String {
    let session_note = if reset_pending {
        "다음 사용자 턴 시작 전 세션 리셋이 필요합니다(맥락 소실). 리셋 후 새 세션에 반영됩니다."
    } else {
        "현재 대화는 유지됩니다. 저장한 모델은 TUI를 다시 띄우거나 새 세션을 시작할 때 적용됩니다."
    };
    format!("{} {session_note}", model_picker_saved(saved_model))
}

fn model_picker_saved(saved_model: Option<&str>) -> String {
    match saved_model {
        Some(model) => format!("모델 설정을 `{model}`로 저장했습니다."),
        None => "모델 설정을 기본값으로 저장했습니다.".to_string(),
    }
}

fn model_picker_relaunch_notice(saved_model: Option<&str>) -> String {
    let saved = saved_model.map_or("기본값".to_string(), |model| format!("`{model}`"));
    format!(
        "모델 설정을 {saved}(으)로 저장했습니다. 다음 새 턴 시작 때 같은 세션에 적용하고, 실행 중에 바꿀 수 없으면 TUI를 재기동합니다(맥락 유지, 수 초). 진행 중인 턴에 합류하는 메시지는 기존 모델로 처리됩니다."
    )
}

fn model_picker_no_change_notice() -> String {
    "변경 사항이 없습니다. 현재 모델 설정을 유지합니다.".to_string()
}
pub(super) async fn handle_model_picker_interaction(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<(), Error> {
    const UNSUPPORTED: &str = "Unsupported model picker interaction.";
    const EXPIRED: &str = "This model picker has expired. Run `/model` again.";

    let ts = chrono::Local::now().format("%H:%M:%S");
    let display_channel_id = component.channel_id;
    let user_id = component.user.id;
    let user_name = &component.user.name;
    tracing::info!(
        "  [{ts}] ◀ [{}] model picker {}",
        user_name,
        display_channel_id
    );

    if !check_auth(user_id, user_name, &data.shared, &data.token).await {
        return ephemeral_reply(ctx, component, "Not authorized for this bot.").await;
    }

    if !super::commands::provider_supports_model_override(&data.provider) {
        return ephemeral_reply(
            ctx,
            component,
            "Model override is unavailable for this channel’s provider.",
        )
        .await;
    }

    let Some((action, target_channel_id)) = super::commands::parse_model_picker_custom_id(
        &component.data.custom_id,
        display_channel_id,
    ) else {
        return ephemeral_reply(ctx, component, UNSUPPORTED).await;
    };

    let message_id = component.message.id;
    let Some(state_snapshot) = data
        .shared
        .overrides
        .model_picker_pending
        .get(&message_id)
        .map(|entry| entry.clone())
    else {
        return ephemeral_reply(ctx, component, EXPIRED).await;
    };

    if Instant::now().duration_since(state_snapshot.updated_at) > Duration::from_secs(30 * 60) {
        data.shared
            .overrides
            .model_picker_pending
            .remove(&message_id);
        return ephemeral_reply(ctx, component, EXPIRED).await;
    }

    if state_snapshot.owner_user_id != user_id {
        return ephemeral_reply(
            ctx,
            component,
            "Only the original requester can use this model picker.",
        )
        .await;
    }

    if state_snapshot.target_channel_id != target_channel_id {
        return ephemeral_reply(
            ctx,
            component,
            "This picker no longer matches the target channel.",
        )
        .await;
    }

    let provider = data
        .shared
        .settings_provider(target_channel_id, &data.provider)
        .await;

    let notice = match action {
        super::commands::ModelPickerAction::Select => {
            let Some(selected) = selected_string_value(&component.data.kind) else {
                return ephemeral_reply(ctx, component, UNSUPPORTED).await;
            };

            let pending_model = if is_default_picker_value(&selected) {
                Some(selected)
            } else {
                let validated = match validated_model(provider.clone(), selected).await? {
                    Ok(model) => model,
                    Err(message) => {
                        return ephemeral_reply(ctx, component, message).await;
                    }
                };
                Some(validated)
            };

            if let Some(mut state) = data
                .shared
                .overrides
                .model_picker_pending
                .get_mut(&message_id)
            {
                state.pending_model = pending_model;
                state.updated_at = Instant::now();
            }
            "선택을 임시 저장했습니다. `저장`을 눌러 적용하세요."
        }
        super::commands::ModelPickerAction::Submit | super::commands::ModelPickerAction::Reset => {
            let next_override = if action == super::commands::ModelPickerAction::Reset {
                Some(None)
            } else {
                let pending = data
                    .shared
                    .overrides
                    .model_picker_pending
                    .get(&message_id)
                    .and_then(|state| state.pending_model.clone());
                super::commands::model_picker_pending_to_override(pending.as_deref())
            };
            let result = persist_model_picker_notice(
                &data.shared,
                &data.token,
                target_channel_id,
                &provider,
                next_override,
            )
            .await;
            if result.is_ok() {
                super::commands::clear_model_picker_pending(&data.shared, message_id);
            }
            component
                .create_response(ctx, model_picker_save_result_response(result))
                .await?;
            return Ok(());
        }
        super::commands::ModelPickerAction::Cancel => {
            super::commands::clear_model_picker_pending(&data.shared, message_id);
            close_model_picker_interaction(ctx, component).await?;
            return Ok(());
        }
    };

    let pending_model = data
        .shared
        .overrides
        .model_picker_pending
        .get(&message_id)
        .and_then(|state| state.pending_model.clone());

    let snapshot = super::commands::effective_model_snapshot(&data.shared, target_channel_id).await;
    let embed = super::commands::build_model_picker_embed_from_snapshot(
        &snapshot,
        &provider,
        pending_model.as_deref(),
        Some(notice),
    );
    let components = super::commands::build_model_picker_components_from_snapshot(
        snapshot,
        target_channel_id,
        provider,
        pending_model,
    )
    .await?;
    component
        .create_response(
            ctx,
            serenity::CreateInteractionResponse::UpdateMessage(
                serenity::CreateInteractionResponseMessage::new()
                    .embed(embed)
                    .components(components),
            ),
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod truthful_tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn herdr_saved_model_defers_once_and_keeps_the_current_session() {
        use crate::services::discord::admin_host_guard::tests::Recorder;
        use crate::services::discord::commands::reset_provider_session_if_pending;
        use crate::services::provider::ProviderKind;

        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let discord = Recorder::start().await;
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = serenity::ChannelId::new(648615);
        let provider = ProviderKind::Claude;
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
        let _hosts =
            crate::config::session_hosts::force_for_test(Some(&local), &[(channel.get(), &local)]);
        crate::services::discord::host_defer_gate::tests::map_channel(
            &shared,
            channel,
            "herdr-model",
        )
        .await;
        shared
            .core
            .lock()
            .await
            .sessions
            .get_mut(&channel)
            .unwrap()
            .session_id = Some("live-session".into());

        let result = persist_model_picker_notice(
            &shared,
            "test-token",
            channel,
            &provider,
            Some(Some("sonnet".into())),
        )
        .await;
        let response = serde_json::to_value(model_picker_save_result_response(result)).unwrap();
        let pending_at_save = shared.overrides.session_reset_pending.contains(&channel);
        for _ in 0..3 {
            reset_provider_session_if_pending(
                &discord.http,
                &shared,
                &provider,
                channel,
                channel,
                None,
            )
            .await;
        }

        let calls = discord.take();
        assert!(
            calls.is_empty(),
            "the next three turns post no reset notice: {calls:?}"
        );
        assert_eq!(response["type"], 7, "{response}");
        let content = response["data"]["content"].as_str().unwrap();
        assert!(
            content.contains("`sonnet`") && content.contains("새 세션"),
            "{content}"
        );
        assert!(
            content.contains("/restart") && content.contains("바로"),
            "{content}"
        );
        assert_eq!(response["data"]["flags"], 4);
        assert!(!pending_at_save);
        assert!(!shared.overrides.session_reset_pending.contains(&channel));
        assert_eq!(
            shared.core.lock().await.sessions[&channel]
                .session_id
                .as_deref(),
            Some("live-session")
        );
        let _e2e = super::super::e2e_control::TestControlGuard::set(true, [channel.get()]);
        let change = persist_model_picker_notice(
            &shared,
            "test-token",
            channel,
            &provider,
            Some(Some("opus".into())),
        )
        .await;
        assert!(change.unwrap().contains("E2E"));
        let saved = crate::services::discord::settings::load_bot_settings("test-token");
        assert_eq!(
            saved.channel_model_overrides[&channel.to_string()],
            "sonnet"
        );
    }

    #[test]
    fn truthful_reset_notice_explicitly_warns_about_context_loss() {
        let notice = model_picker_submit_notice(Some("model-a"), true);
        assert!(notice.contains("맥락 소실"), "{notice}");
        assert!(!notice.contains("세션을 유지"));
        assert!(model_picker_submit_notice(None, false).contains("새 세션"));
    }
    #[test]
    fn restart_hint_tracks_resume_capability_without_overriding_reset_warning() {
        use crate::services::provider::ProviderKind;
        let live = model_picker_change_notice(&ProviderKind::Antigravity, None, false, false);
        assert!(live.contains("다음 턴부터") && !live.contains("/restart"));
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            for relaunch in [false, true] {
                assert!(
                    model_picker_change_notice(&provider, None, relaunch, false)
                        .contains("/restart")
                );
            }
            let reset = model_picker_change_notice(&provider, None, false, true);
            assert!(reset.contains("맥락 소실") && !reset.contains("/restart"));
        }
        let legacy = ProviderKind::Unsupported("claude".into());
        for reset in [false, true] {
            assert_eq!(
                model_picker_change_notice(&legacy, None, false, reset),
                model_picker_submit_notice(None, reset)
            );
        }
        assert_eq!(
            model_picker_change_notice(&legacy, None, true, false),
            model_picker_relaunch_notice(None)
        );
    }

    #[test]
    fn truthful_failed_save_response_is_failure_and_keeps_session_state() {
        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &root.path().join("config/agentdesk.yaml"),
        );
        std::fs::create_dir_all(root.path().join("config/bot_settings.json")).unwrap();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = serenity::ChannelId::new(64869);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = rt.block_on(persist_model_picker_notice(
            &shared,
            "test-token",
            channel,
            &crate::services::provider::ProviderKind::Codex,
            Some(Some("model-a".into())),
        ));
        assert!(result.is_err());
        let response = serde_json::to_value(model_picker_save_result_response(result)).unwrap();
        assert_eq!(response["type"], 4);
        let flags = response["data"]["flags"].as_u64().unwrap();
        assert_eq!(flags, 68, "{response}");
        let content = response["data"]["content"].as_str().unwrap();
        assert!(content.contains("저장하지 못했습니다"), "{response}");
        assert!(!content.contains("저장했습니다"), "{response}");
        assert!(!shared.overrides.model_overrides.contains_key(&channel));
        assert!(
            !shared
                .overrides
                .model_session_reset_pending
                .contains(&channel)
        );
        assert!(!shared.overrides.session_reset_pending.contains(&channel));
    }
}

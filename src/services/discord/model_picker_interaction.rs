use crate::domain::ids::ChannelId;
use crate::services::discord::id_bridge;
use crate::services::discord::text_reply;

use std::time::{Duration, Instant};

use poise::serenity_prelude as serenity;

use crate::domain::provider::ProviderKind;
use crate::services::discord::model_catalog::is_default_picker_value;

use super::commands::channel_settings::{SettingOutcome, SettingOutcome::*, SettingResult, Target};
use super::picker_components::{ephemeral_reply, private_followup, selected_string_value};
use super::{Data, Error, check_auth};

fn model_picker_save_result_response(
    result: std::io::Result<String>,
) -> serenity::CreateInteractionResponse {
    match result {
        Ok(notice) => serenity::CreateInteractionResponse::UpdateMessage(
            text_reply::response()
                .content(notice)
                .embeds(Vec::new())
                .components(Vec::new()),
        ),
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
    channel: ChannelId,
    provider: &crate::domain::provider::ProviderKind,
    next: Option<Option<String>>,
) -> std::io::Result<String> {
    save_model(shared, token, channel, provider, next)
        .await
        .map(|(_, notice)| notice)
        .map_err(|(_, error)| error)
}

pub(super) async fn set_model(target: Target<'_>, value: String) -> SettingResult {
    let provider = &target.shared.provider;
    if !super::commands::provider_supports_model_override(provider) {
        return (
            Refused,
            "이 채널의 AI는 모델 변경을 지원하지 않아요.".into(),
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
    let save = save_model(
        target.shared,
        target.token,
        target.channel,
        provider,
        Some(model),
    );
    save.await
        .unwrap_or_else(|(outcome, error)| (outcome, error.to_string()))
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
    channel: ChannelId,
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
    let update = super::commands::config::update_channel_model_override;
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
    let relayed = crate::services::session_host::surface_policy::uses_relay;
    let mut notice = model_picker_change_notice(
        (provider, relayed(provider, channel.get())),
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
    } else if super::commands::config::model_grade_replaces_configured_effort(
        shared, channel, provider,
    )
    .await
    {
        notice.push_str("\n상위 채널이나 설정 파일의 effort 대신 모델 이름의 등급으로 실행합니다.");
    }
    Ok((Deferred, notice))
}

fn model_picker_change_notice(
    (provider, relayed): (&crate::domain::provider::ProviderKind, bool),
    saved: Option<&str>,
    relaunch: bool,
    reset_pending: bool,
) -> String {
    if relayed && !reset_pending {
        return format!("{} 다음 턴부터 적용됩니다.", model_picker_saved(saved));
    }
    let mut notice = if relaunch {
        let model = saved.map_or_else(|| "기본값".to_string(), |model| format!("`{model}`"));
        format!(
            "모델 설정을 {model}(으)로 저장했습니다. 다음 새 턴 시작 때 같은 세션에 적용하고, 실행 중에 바꿀 수 없으면 TUI를 재기동합니다(맥락 유지, 수 초). 진행 중인 턴에 합류하는 메시지는 기존 모델로 처리됩니다."
        )
    } else {
        let session_note = if reset_pending {
            "다음 사용자 턴 시작 전 세션 리셋이 필요합니다(맥락 소실). 리셋 후 새 세션에 반영됩니다."
        } else {
            "현재 대화는 유지됩니다. 저장한 모델은 TUI를 다시 띄우거나 새 세션을 시작할 때 적용됩니다."
        };
        format!("{} {session_note}", model_picker_saved(saved))
    };
    if (relaunch || !reset_pending) && provider.supports_resume() {
        notice.push_str(
            " 기존 세션 ID가 있으면 `/restart`로 대화를 유지한 채 바로 적용할 수 있습니다.",
        );
    }
    notice
}

fn model_picker_saved(saved_model: Option<&str>) -> String {
    match saved_model {
        Some(model) => format!("모델 설정을 `{model}`로 저장했습니다."),
        None => "모델 설정을 기본값으로 저장했습니다.".to_string(),
    }
}

fn model_picker_no_change_notice() -> String {
    "변경 사항이 없습니다. 현재 모델 설정을 유지합니다.".to_string()
}
pub(super) async fn handle_model_picker_interaction(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<(), Error> {
    const UNSUPPORTED: &str = "지원하지 않는 모델 선택 동작이에요.";
    const EXPIRED: &str = "모델 선택 기한이 지났어요. `/model`을 다시 실행해 주세요.";

    let ts = chrono::Local::now().format("%H:%M:%S");
    let display_channel_id = id_bridge::channel_id(component.channel_id);
    let user_id = id_bridge::user_id(component.user.id);
    let user_name = &component.user.name;
    tracing::info!(
        "  [{ts}] ◀ [{}] model picker {}",
        user_name,
        display_channel_id
    );

    if !check_auth(user_id, user_name, &data.shared, &data.token).await {
        return ephemeral_reply(ctx, component, "이 봇을 사용할 권한이 없어요.").await;
    }

    if !super::commands::provider_supports_model_override(&data.provider) {
        return ephemeral_reply(
            ctx,
            component,
            "이 채널의 AI는 모델 변경을 지원하지 않아요.",
        )
        .await;
    }

    let Some((action, target_channel_id)) = super::commands::parse_model_picker_custom_id(
        &component.data.custom_id,
        display_channel_id,
    ) else {
        return ephemeral_reply(ctx, component, UNSUPPORTED).await;
    };

    let message_id = id_bridge::message_id(component.message.id);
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
        return ephemeral_reply(ctx, component, EXPIRED).await;
    }

    if state_snapshot.owner_user_id != user_id {
        return ephemeral_reply(ctx, component, "목록을 연 사람만 모델을 선택할 수 있어요.").await;
    }

    if state_snapshot.target_channel_id != target_channel_id {
        return ephemeral_reply(ctx, component, "이 목록은 현재 채널에서 사용할 수 없어요.").await;
    }

    component
        .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
        .await?;
    let provider = data.provider.clone();
    let notice = match action {
        super::commands::ModelPickerAction::Select => {
            let Some(selected) = selected_string_value(&component.data.kind) else {
                return private_followup(ctx, component, UNSUPPORTED).await;
            };

            let Some((id, value)) = selected.split_once('|') else {
                return private_followup(ctx, component, UNSUPPORTED).await;
            };
            let Some(target) = ProviderKind::from_str(id).filter(ProviderKind::is_supported) else {
                return private_followup(ctx, component, UNSUPPORTED).await;
            };
            let value = if is_default_picker_value(value) {
                value.to_owned()
            } else {
                match validated_model(target.clone(), value.to_owned()).await? {
                    Ok(model) => model,
                    Err(message) => return private_followup(ctx, component, message).await,
                }
            };
            let pending_model = format!("{}|{value}", target.as_str());
            if let Some(mut state) = data
                .shared
                .overrides
                .model_picker_pending
                .get_mut(&message_id)
            {
                state.pending_model = Some(pending_model);
                state.updated_at = Instant::now();
            }
            "선택을 임시 저장했습니다. `저장`을 눌러 적용하세요."
        }
        super::commands::ModelPickerAction::Submit | super::commands::ModelPickerAction::Reset => {
            let reset = action == super::commands::ModelPickerAction::Reset;
            let chosen = state_snapshot.pending_model.as_deref().filter(|_| !reset);
            let (p, model) = match chosen.and_then(|v| v.split_once('|')) {
                Some((id, value)) => (ProviderKind::from_str_or_unsupported(id), Some(value)),
                None => (provider.clone(), chosen),
            };
            let next = if reset {
                Some(None)
            } else {
                super::commands::config::model_picker_pending_to_override(model)
            };
            let result = async {
                if p == provider {
                    return persist_model_picker_notice(
                        &data.shared,
                        &data.token,
                        target_channel_id,
                        &provider,
                        next,
                    )
                    .await;
                }
                let target = data
                    .authorized_target(target_channel_id, user_id, user_name, &p)
                    .await
                    .map_err(std::io::Error::other)?;
                let fixed = super::e2e_control::is_e2e_channel(target_channel_id);
                let saved = if fixed {
                    "시험 채널의 모델은 설정 파일을 따릅니다.".to_owned()
                } else {
                    persist_model_picker_notice(
                        &target.shared,
                        &target.token,
                        target_channel_id,
                        &p,
                        next,
                    )
                    .await?
                };
                data.choose(target_channel_id, &p)
                    .await
                    .map_err(std::io::Error::other)?;
                Ok(format!(
                    "진행 중인 답이 끝나면 {}가 다음 글부터 답합니다. {saved}",
                    p.as_str()
                ))
            }
            .await;
            if result.is_ok() {
                super::commands::clear_model_picker_pending(&data.shared, message_id);
            }
            match model_picker_save_result_response(result) {
                serenity::CreateInteractionResponse::UpdateMessage(edit) => {
                    ctx.http
                        .edit_original_interaction_response(&component.token, &edit, vec![])
                        .await?;
                }
                serenity::CreateInteractionResponse::Message(reply) => {
                    ctx.http
                        .create_followup_message(&component.token, &reply, vec![])
                        .await?;
                }
                _ => unreachable!(),
            }
            return Ok(());
        }
        super::commands::ModelPickerAction::Cancel => {
            super::commands::clear_model_picker_pending(&data.shared, message_id);
            component.delete_response(ctx).await?;
            return Ok(());
        }
    };

    let pending_model = data
        .shared
        .overrides
        .model_picker_pending
        .get(&message_id)
        .and_then(|state| state.pending_model.clone());

    let snapshot =
        super::commands::config::effective_model_snapshot(&data.shared, target_channel_id).await;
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
        .edit_response(
            ctx,
            serenity::EditInteractionResponse::new()
                .embed(embed)
                .components(components),
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod truthful_tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn hosted_saved_model_defers_once_and_keeps_the_current_session() {
        use crate::domain::provider::ProviderKind;
        use crate::services::discord::admin_host_guard::tests::Recorder;
        use crate::services::discord::commands::control::reset_provider_session_if_pending;

        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let discord = Recorder::start().await;
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = ChannelId::new(648615);
        let provider = ProviderKind::Claude;
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
        let _hosts =
            crate::config::session_hosts::force_for_test(Some(&local), &[(channel.get(), &local)]);
        crate::services::discord::host_defer_gate::tests::map_channel(
            &shared,
            channel,
            "hosted-model",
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
        let _rest =
            crate::services::discord::shared_state::test_rest::install(discord.http.clone());
        for _ in 0..3 {
            reset_provider_session_if_pending(
                (&discord.http).into(),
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
        let channel = ChannelId::new(64869);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = rt.block_on(persist_model_picker_notice(
            &shared,
            "test-token",
            channel,
            &crate::domain::provider::ProviderKind::Codex,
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
        let saved = crate::services::discord::settings::load_bot_settings("test-token");
        assert!(
            !saved
                .channel_model_overrides
                .contains_key(&channel.to_string())
        );
    }
}

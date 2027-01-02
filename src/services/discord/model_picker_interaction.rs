use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;

use std::time::{Duration, Instant};

use poise::serenity_prelude as serenity;

use crate::services::chat::models::is_default_picker_value;

use super::actions::channel_settings::{SettingOutcome, save_failed};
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
                .content(save_failed("모델을", error))
                .ephemeral(true),
        ),
    }
}

async fn submit_model_picker_choice(
    current: &Data,
    other: Option<&Data>,
    channel: ChannelId,
    provider: &ProviderKind,
    next: Option<Option<String>>,
) -> std::io::Result<String> {
    let target = other.unwrap_or(current);
    let save = async {
        match save_model(&target.shared, &target.token, channel, provider, next).await {
            Ok((SettingOutcome::Failed | SettingOutcome::Refused, notice)) => {
                Err(std::io::Error::other(notice))
            }
            Ok(result) => Ok(result),
            Err((_, error)) => Err(error),
        }
    };
    if other.is_none() {
        return save.await.map(|(_, notice)| notice);
    }
    let (outcome, saved) = current
        .choose(channel, provider, async { Ok(save.await?) })
        .await
        .map_err(std::io::Error::other)?;
    let switched = format!(
        "진행 중인 답이 끝나면 {}가 다음 글부터 답합니다.",
        provider.display_name()
    );
    Ok(if matches!(outcome, SettingOutcome::Unchanged) {
        switched
    } else {
        format!("{switched} {saved}")
    })
}

use super::models::settings::{save_auto_model_mode, save_model, validated_model};
pub async fn handle_model_picker_interaction(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<(), Error> {
    const UNSUPPORTED: &str = "지원하지 않는 모델 선택 동작이에요.";
    const EXPIRED: &str = "모델 선택 기한이 지났어요. `/model`을 다시 실행해 주세요.";

    let ts = chrono::Local::now().format("%H:%M:%S");
    let display_channel_id = ids::channel_id(component.channel_id);
    let user_id = ids::user_id(component.user.id);
    let user_name = &component.user.name;
    tracing::info!(
        "  [{ts}] ◀ [{}] model picker {}",
        user_name,
        display_channel_id
    );

    if !check_auth(user_id, user_name, &data.shared, &data.token).await {
        return ephemeral_reply(ctx, component, "이 봇을 사용할 권한이 없어요.").await;
    }

    let Some((action, target_channel_id)) = crate::commands::config::parse_model_picker_custom_id(
        &component.data.custom_id,
        display_channel_id,
    ) else {
        return ephemeral_reply(ctx, component, UNSUPPORTED).await;
    };

    let message_id = ids::message_id(component.message.id);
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
        return ephemeral_reply(ctx, component, "패널을 연 사람만 모델을 선택할 수 있어요.").await;
    }

    if state_snapshot.target_channel_id != target_channel_id {
        return ephemeral_reply(ctx, component, "이 목록은 현재 채널에서 사용할 수 없어요.").await;
    }

    component
        .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
        .await?;
    use crate::commands::config::ModelPickerAction;
    let selected = if action == ModelPickerAction::Cancel {
        None
    } else {
        match data
            .selected_for_command(target_channel_id, user_id, user_name)
            .await
        {
            Ok(selected) => selected,
            Err(error) => {
                tracing::warn!(%error, "model picker provider unavailable");
                return private_followup(
                    ctx,
                    component,
                    "현재 담당 AI와 사용 권한을 확인해 주세요.",
                )
                .await;
            }
        }
    };
    let current = selected.as_ref().unwrap_or(data);
    let provider = current.provider.clone();
    if action != ModelPickerAction::Cancel && provider != state_snapshot.provider {
        return private_followup(ctx, component, EXPIRED).await;
    }
    let (notice, can_switch) = match action {
        ModelPickerAction::Select(menu) => {
            let Some(selected) = selected_string_value(&component.data.kind) else {
                return private_followup(ctx, component, UNSUPPORTED).await;
            };

            let (target, value) = if let Some(target) = menu {
                (target, selected.as_str())
            } else {
                let (id, value) = selected
                    .split_once('|')
                    .unwrap_or((provider.as_str(), selected.as_str()));
                let Some(target) = ProviderKind::from_str(id).filter(ProviderKind::is_supported)
                else {
                    return private_followup(ctx, component, UNSUPPORTED).await;
                };
                (target, value)
            };
            let can_switch = current
                .can_switch_ai(target_channel_id)
                .await
                .unwrap_or(false);
            if !can_switch && target != provider {
                return private_followup(ctx, component, EXPIRED).await;
            }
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
            (
                "선택을 임시로 저장했어요. 적용하려면 `저장`을 눌러 주세요.",
                can_switch,
            )
        }
        ModelPickerAction::Auto | ModelPickerAction::Submit | ModelPickerAction::Reset => {
            let reset = action == ModelPickerAction::Reset;
            let chosen = state_snapshot.pending_model.as_deref().filter(|_| !reset);
            let (p, model) = match chosen.and_then(|v| v.split_once('|')) {
                Some((id, value)) => (ProviderKind::from_str_or_unsupported(id), Some(value)),
                None => (provider.clone(), None),
            };
            let next = if reset {
                Some(None)
            } else {
                crate::commands::config::model_picker_pending_to_override(model)
            };
            let result = async {
                if action == ModelPickerAction::Auto {
                    return save_auto_model_mode(data, target_channel_id, user_id, user_name).await;
                }
                let other = if p == provider {
                    None
                } else {
                    Some(
                        current
                            .authorized_target(target_channel_id, user_id, user_name, &p)
                            .await
                            .map_err(std::io::Error::other)?,
                    )
                };
                submit_model_picker_choice(current, other.as_ref(), target_channel_id, &p, next)
                    .await
            }
            .await;
            if result.is_ok() {
                crate::commands::config::clear_model_picker_pending(&data.shared, message_id);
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
        ModelPickerAction::Cancel => {
            crate::commands::config::clear_model_picker_pending(&data.shared, message_id);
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
        crate::commands::config::effective_model_snapshot(&current.shared, target_channel_id).await;
    let auto_mode = crate::commands::config::model_picker_auto_mode(
        current.shared.pg_pool.as_ref(),
        target_channel_id,
    )
    .await;
    let embed = crate::commands::config::build_model_picker_embed_from_snapshot(
        &snapshot,
        &provider,
        pending_model.as_deref(),
        Some(notice),
        can_switch,
        &auto_mode,
    );
    let components = crate::commands::config::build_model_picker_components_from_snapshot(
        snapshot,
        target_channel_id,
        provider,
        pending_model,
        can_switch,
        auto_mode,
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
#[path = "model_picker_interaction/truthful_tests"]
mod truthful_tests {
    use super::super::actions::model_options::persist_model_picker_notice;
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn hosted_saved_model_defers_once_and_keeps_the_current_session() {
        use crate::domain::ids::{MessageId, UserId};
        use crate::domain::provider::ProviderKind;
        use crate::services::chat::actions::control::reset_provider_session_if_pending;
        use crate::services::chat::test_fixtures::recorder::Recorder;

        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let discord = Recorder::start().await;
        let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        let channel = ChannelId::new(648615);
        let provider = ProviderKind::Claude;
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
        let _hosts =
            crate::config::session_hosts::force_for_test(Some(&local), &[(channel.get(), &local)]);
        crate::services::chat::host_defer_gate::tests::map_channel(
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
        let _rest = crate::services::chat::state::test_rest::install(discord.http.clone());
        for _ in 0..3 {
            reset_provider_session_if_pending(
                crate::services::chat::outbound::channel::turn_io(&discord.http),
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
            content.contains("모델을 `sonnet`로 저장했어요. 다음 글부터 적용돼요."),
            "{content}"
        );
        assert!(!content.contains("/restart"), "{content}");
        assert_eq!(response["data"]["flags"], 4);
        assert_eq!(
            shared.core.lock().await.sessions[&channel]
                .session_id
                .as_deref(),
            Some("live-session")
        );
        let token = std::sync::Arc::new(crate::services::provider::CancelToken::new());
        let (user, message) = (UserId::new(1), MessageId::new(648616));
        let started =
            crate::services::chat::mailbox_try_start_turn(&shared, channel, token, user, message);
        assert!(started.await);
        let next = Some(Some("haiku".into()));
        let busy = persist_model_picker_notice(&shared, "test-token", channel, &provider, next);
        let busy = busy.await.unwrap();
        assert!(
            busy.contains(
                "지금 답은 쓰던 모델로 마쳐요. 지금 답이 끝난 뒤 보내는 글부터 적용돼요."
            ),
            "{busy}"
        );
        assert!(busy.contains("대화는 그대로 이어져요."), "{busy}");
        let _e2e = crate::services::chat::e2e_control::TestControlGuard::set(true, [channel.get()]);
        let change = persist_model_picker_notice(
            &shared,
            "test-token",
            channel,
            &provider,
            Some(Some("opus".into())),
        )
        .await;
        assert!(change.unwrap_err().to_string().contains("E2E"));
        let saved = crate::services::chat::settings::load_bot_settings("test-token");
        assert_eq!(saved.channel_model_overrides[&channel.to_string()], "haiku");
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
        let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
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
        assert!(content.contains("모델을 저장하지 못했어요."), "{response}");
        assert!(!content.contains("저장했어요"), "{response}");
        assert!(!shared.overrides.model_overrides.contains_key(&channel));
        let saved = crate::services::chat::settings::load_bot_settings("test-token");
        assert!(
            !saved
                .channel_model_overrides
                .contains_key(&channel.to_string())
        );
    }

    #[tokio::test]
    async fn ai_switch_with_unchanged_default_model_omits_no_change_notice_pg() {
        use crate::db::agents::{channel_selection, finish_switch};
        use crate::domain::provider::ProviderKind::{Claude, Codex};

        const CHANNEL: u64 = 900_000_000_125_519_401;
        let mut config = crate::config::Config::default();
        let agent = format!(
            "{{id: picker_switch, name: PickerSwitch, provider: claude, channels: {{claude: {{id: '{CHANNEL}'}}}}}}"
        );
        config.agents.push(serde_yaml::from_str(&agent).unwrap());
        config
            .discord
            .channel_ai_switch
            .push("picker_switch".into());

        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _live = crate::config_live_reload::test_live_guard(lock);
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &root.path().join("config/agentdesk.yaml"),
        );
        crate::config_live_reload::install(config.clone());
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
        let _hosts =
            crate::config::session_hosts::force_for_test(Some(&local), &[(CHANNEL, &local)]);

        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        crate::services::settings::startup::sync_agents_from_config_pg(&pool, &config.agents)
            .await
            .unwrap();

        let registry = std::sync::Arc::new(crate::new_registry());
        let make_data = |provider: ProviderKind, token: &str| {
            let mut shared =
                crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                    Some(pool.clone()),
                );
            let inner = std::sync::Arc::get_mut(&mut shared).unwrap();
            inner.provider = provider.clone();
            inner.settings.get_mut().provider = provider.clone();
            inner.health_registry = std::sync::Arc::downgrade(&registry);
            inner.http.cached_bot_token.set(token.into()).unwrap();
            Data {
                shared,
                token: token.into(),
                provider,
            }
        };
        let claude = make_data(Claude, "picker-claude-token");
        let codex = make_data(Codex, "picker-codex-token");
        registry
            .register("claude".into(), claude.shared.clone())
            .await;
        registry
            .register("codex".into(), codex.shared.clone())
            .await;

        let channel = ChannelId::new(CHANNEL);
        let switched =
            submit_model_picker_choice(&claude, Some(&codex), channel, &Codex, Some(None))
                .await
                .unwrap();
        assert!(
            switched.contains("진행 중인 답이 끝나면 Codex가 다음 글부터 답합니다."),
            "{switched}"
        );
        assert!(!switched.contains("바뀐 설정은 없어요."), "{switched}");
        assert!(!switched.contains("이미 기본값이에요."), "{switched}");
        assert_eq!(
            channel_selection(&pool, CHANNEL)
                .await
                .unwrap()
                .map(|(next, _)| next),
            Some(Codex)
        );

        finish_switch(&pool, CHANNEL, &Claude, &Codex)
            .await
            .unwrap();
        let switched_with_model = submit_model_picker_choice(
            &codex,
            Some(&claude),
            channel,
            &Claude,
            Some(Some("sonnet".into())),
        )
        .await
        .unwrap();
        assert!(
            switched_with_model.contains("진행 중인 답이 끝나면 Claude가 다음 글부터 답합니다."),
            "{switched_with_model}"
        );
        assert!(
            switched_with_model.contains("모델을 `sonnet`로 저장했어요."),
            "{switched_with_model}"
        );
        assert!(
            !switched_with_model.contains("바뀐 설정은 없어요."),
            "{switched_with_model}"
        );

        finish_switch(&pool, CHANNEL, &Codex, &Claude)
            .await
            .unwrap();
        let same_ai_unchanged = submit_model_picker_choice(
            &claude,
            None,
            channel,
            &Claude,
            Some(Some("sonnet".into())),
        )
        .await
        .unwrap();
        assert!(
            same_ai_unchanged.contains("바뀐 설정은 없어요."),
            "{same_ai_unchanged}"
        );

        pool.close().await;
        db.drop().await;
    }
}

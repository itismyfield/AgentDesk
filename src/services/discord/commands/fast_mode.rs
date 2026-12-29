use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use crate::services::chat::outbound::bot_http::provider_http;
use crate::services::chat::outbound::channel::turn_io;
use crate::services::session_host::surface_policy::uses_relay;

use super::super::{Error, formatting::Context, models::effort::codex_supports_fast, org_schema};
use super::config::{
    feature_target, resolve_model_for_turn, session_toggle_reset_line, update_channel_fast_mode,
};
use crate::services::chat::actions::config::provider_settings::settings_store_channel;

fn build_fast_notice(provider: &ProviderKind, enabled: bool, reset_pending: bool) -> String {
    let (state, detail) = if enabled {
        (
            "켜도록",
            "속도 우선 모드는 공급자 정책에 따라 동작합니다. provider 정책상 응답은 더 빨라질 수 있지만 사용량/비용은 더 크게 집계될 수 있습니다.",
        )
    } else {
        ("끄도록", "리셋 후 기본 응답 모드로 실행합니다.")
    };
    format!(
        "`/fast` 설정 저장: {} 채널의 native fast mode를 {state} 저장했습니다.\n{detail}\n{}",
        provider.display_name(),
        session_toggle_reset_line(reset_pending),
    )
}

pub(super) fn feature_scope_notice(shared_with_parent: bool) -> &'static str {
    if shared_with_parent {
        "\n이 스레드는 부모 채널과 설정을 공유합니다. 부모 채널 또는 이 설정을 공유하는 스레드 중 먼저 턴을 시작하는 세션이 리셋됩니다(맥락 소실)."
    } else {
        ""
    }
}

#[doc = "현재 대화의 빠른 모드를 켜거나 끕니다"]
#[poise::command(slash_command, rename = "fast")]
pub(in crate::services::chat) async fn cmd_fast(ctx: Context<'_>) -> Result<(), Error> {
    authorize_command!(ctx, "/fast");

    let channel_id = ids::channel_id(ctx.channel_id());
    let (effective_provider, _) = feature_target(ctx).await;
    if let Err(reason) = effective_provider.session_feature(|f| f.fast) {
        text_reply::say(ctx, reason).await?;
        return Ok(());
    }

    ctx.defer().await?;
    let notice = fast_save_notice(
        &ctx.data().shared,
        &ctx.data().token,
        channel_id,
        &effective_provider,
        ctx.data().shared.feature_command_channel_id(
            &turn_io(&provider_http(
                &ctx.data().shared.http,
                ctx.serenity_context(),
            )),
            channel_id,
        ),
    )
    .await;
    text_reply::say(
        ctx,
        notice.unwrap_or_else(|error| {
            format!(
                "설정을 저장하지 못했어요. {}",
                text_reply::command_reason(error)
            )
        }),
    )
    .await?;
    Ok(())
}

pub(in crate::services::chat) async fn fast_save_notice(
    shared: &std::sync::Arc<super::super::SharedData>,
    token: &str,
    channel_id: ChannelId,
    effective_provider: &ProviderKind,
    settings_channel: impl std::future::Future<Output = ChannelId>,
) -> std::io::Result<String> {
    use crate::services::chat::actions::tui_passthrough::hosted_settings;
    let method = effective_provider
        .session_feature(|f| f.fast)
        .map_err(std::io::Error::other)?;
    let relayed = uses_relay(effective_provider, channel_id.get());
    let command = match method {
        crate::domain::provider::TuiSetting::LiveTui if !relayed => {
            Some(hosted_settings::Command::begin(shared, channel_id).await)
        }
        _ => None,
    };
    shared
        .check_settings_owner(effective_provider, channel_id)
        .await?;
    let endpoint = super::config::session_endpoint(shared, effective_provider, channel_id).await;
    if let Some(command) = command
        && endpoint.is_some()
    {
        let store = settings_store_channel(channel_id, settings_channel).await;
        if !hosted_settings::dormant(shared, channel_id).await {
            let model = resolve_model_for_turn(shared, channel_id, effective_provider).await;
            let model = cfg!(unix).then(|| model.unwrap_or("기본값".into()));
            let applied = command.fast(token, store, None, model).await;
            let (enabled, applied) = applied.map_err(std::io::Error::other)?;
            #[cfg(unix)]
            if let Some(model) = applied.relaunch {
                let (runtime, provider) = (shared.clone(), effective_provider);
                let (id, said) = (uuid::Uuid::new_v4().to_string(), std::sync::OnceLock::new());
                let (by, warn) = ((&*id, "/fast", "/fast"), async || Ok(()));
                let say = async |text| said.set(text).map_err(Error::from);
                let run = crate::services::chat::actions::restart::hosted::run;
                let ran = run(runtime, provider.clone(), channel_id, by, None, warn, say).await;
                ran.map_err(std::io::Error::other)?;
                let mut notice = said.into_inner().unwrap_or_default();
                if hosted_settings::dormant(shared, channel_id).await {
                    let save = update_channel_fast_mode;
                    save(shared, token, store, provider, false, channel_id).await?;
                    notice = format!("fast mode를 껐습니다. 새 세션 모델: `{model}`.\n{notice}");
                }
                return Ok(notice);
            }
            let note = applied.note;
            return Ok(format!("fast mode를 `{enabled}`로 적용했습니다.{note}"));
        }
        drop(command);
        let next = !shared
            .channel_fast_mode_setting(store)
            .await
            .unwrap_or(false);
        let (provider, runtime) = (effective_provider, channel_id);
        update_channel_fast_mode(shared, token, store, provider, next, runtime).await?;
        return Ok(format!(
            "fast mode를 `{next}`로 저장했습니다. 다음 글부터 적용됩니다."
        ));
    }
    let runtime_channel_id = channel_id;
    let channel_id = settings_channel.await;
    let next_enabled = !shared
        .channel_fast_mode_setting(channel_id)
        .await
        .unwrap_or(false);
    if next_enabled && *effective_provider == ProviderKind::Codex {
        let model = resolve_model_for_turn(shared, runtime_channel_id, effective_provider).await;
        match tokio::task::spawn_blocking(move || {
            let home = org_schema::predicted_launch_home(
                ProviderKind::Codex,
                Some(runtime_channel_id.get()),
                "",
            )
            .ok()?;
            codex_supports_fast(model.as_deref(), home.as_deref())
        })
        .await
        {
            Ok(Some(false)) => return Ok("이 모델에서는 빠른 모드를 켤 수 없어요.".into()),
            Ok(Some(true)) => {}
            _ => return Ok("현재 모델의 빠른 모드 지원 여부를 확인하지 못했어요.".into()),
        }
    }
    update_channel_fast_mode(
        shared,
        token,
        channel_id,
        effective_provider,
        next_enabled,
        runtime_channel_id,
    )
    .await?;

    if relayed {
        return Ok(format!(
            "fast mode를 `{next_enabled}`로 저장했습니다. 다음 글부터 적용됩니다."
        ));
    }
    if endpoint.is_some() {
        let scope = if runtime_channel_id != channel_id {
            "\n이 스레드는 부모 채널과 설정을 공유합니다. 설정을 공유하는 각 세션은 다음 새 턴에서 변경을 반영합니다."
        } else {
            ""
        };
        return Ok(format!(
            "`/fast` 설정 저장: {} TUI의 fast mode를 `{next_enabled}`로 저장했습니다(실제 적용은 아직 확인하지 않았어요).\n다음 새 턴에서 변경을 시도하고, 실행 중에 바꿀 수 없으면 TUI를 설정된 속도로 재기동합니다(맥락 유지, 수 초). 진행 중인 턴에 합류하는 메시지는 기존 설정으로 처리됩니다.\n실제 활성 여부와 추가 사용량은 계정과 모델에 따라 달라집니다.{scope}",
            effective_provider.display_name()
        ));
    }
    let reset_pending = shared
        .settings
        .read()
        .await
        .fast_reset_pending(channel_id, None)
        || shared
            .overrides
            .model_session_reset_pending
            .contains(&channel_id);
    let notice = build_fast_notice(effective_provider, next_enabled, reset_pending);
    let scope = feature_scope_notice(runtime_channel_id != channel_id);
    Ok(format!("{notice}{scope}"))
}

use crate::services::discord::text_reply;
use crate::services::provider::ProviderKind;

use super::super::{Context, Error, check_auth};
use super::config::provider_settings::{ProviderSettingsExt, settings_store_channel};
use super::config::{
    channel_fast_mode_setting, effective_provider_for_channel,
    fallback_channel_name_for_feature_toggle, resolve_model_for_turn, session_toggle_reset_line,
    update_channel_fast_mode,
};

fn build_fast_enabled_notice(provider: &ProviderKind, reset_pending: bool) -> String {
    format!(
        "`/fast` 설정 저장: {} 채널의 native fast mode를 켜도록 저장했습니다.\n속도 우선 모드는 공급자 정책에 따라 동작합니다. provider 정책상 응답은 더 빨라질 수 있지만 사용량/비용은 더 크게 집계될 수 있습니다.\n{}",
        provider.display_name(),
        session_toggle_reset_line(reset_pending),
    )
}

fn build_fast_disabled_notice(provider: &ProviderKind, reset_pending: bool) -> String {
    format!(
        "`/fast` 설정 저장: {} 채널의 native fast mode를 끄도록 저장했습니다.\n리셋 후 기본 응답 모드로 실행합니다.\n{}",
        provider.display_name(),
        session_toggle_reset_line(reset_pending),
    )
}

fn build_fast_relaunch_notice(
    provider: &ProviderKind,
    enabled: bool,
    shared_with_parent: bool,
) -> String {
    let state = if enabled { "켜도록" } else { "끄도록" };
    let scope = if shared_with_parent {
        "\n이 스레드는 부모 채널과 설정을 공유합니다. 설정을 공유하는 각 세션은 다음 새 턴에서 변경을 반영합니다."
    } else {
        ""
    };
    format!(
        "`/fast` 설정 저장: {} TUI의 fast mode를 {state} 저장했습니다.\n다음 새 턴 시작 때 같은 세션에 적용하고, 실행 중에 바꿀 수 없으면 TUI를 재기동합니다(맥락 유지, 수 초). 진행 중인 턴에 합류하는 메시지는 기존 설정으로 처리됩니다.\n실제 활성 여부와 추가 사용량은 계정과 모델에 따라 달라집니다.{scope}",
        provider.display_name()
    )
}

pub(super) fn feature_scope_notice(shared_with_parent: bool) -> &'static str {
    if shared_with_parent {
        "\n이 스레드는 부모 채널과 설정을 공유합니다. 부모 채널 또는 이 설정을 공유하는 스레드 중 먼저 턴을 시작하는 세션이 리셋됩니다(맥락 소실)."
    } else {
        ""
    }
}

/// /fast — Toggle native fast mode for the current provider session
#[poise::command(slash_command, rename = "fast")]
pub(in crate::services::discord) async fn cmd_fast(ctx: Context<'_>) -> Result<(), Error> {
    let user_id = ctx.author().id;
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    log_command_received!(ctx.channel_id().get(), user_name, "/fast");

    let channel_id = ctx.channel_id();
    let channel_name_hint = fallback_channel_name_for_feature_toggle(ctx, channel_id).await;
    let effective_provider = effective_provider_for_channel(
        &ctx.data().shared,
        channel_id,
        &ctx.data().provider,
        channel_name_hint.as_deref(),
    )
    .await;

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
        ctx.data()
            .shared
            .feature_command_channel_id(&ctx.serenity_context().http, channel_id),
    )
    .await;
    text_reply::say(
        ctx,
        notice.unwrap_or_else(|error| format!("설정을 저장하지 못했습니다: {error}")),
    )
    .await?;
    Ok(())
}

pub(in crate::services::discord) async fn fast_save_notice(
    shared: &std::sync::Arc<super::super::SharedData>,
    token: &str,
    channel_id: poise::serenity_prelude::ChannelId,
    effective_provider: &ProviderKind,
    settings_channel: impl std::future::Future<Output = poise::serenity_prelude::ChannelId>,
) -> std::io::Result<String> {
    use super::tui_passthrough::herdr_settings;
    let method = effective_provider
        .session_feature(|f| f.fast)
        .map_err(std::io::Error::other)?;
    let command = match method {
        crate::domain::provider::TuiSetting::LiveTui => {
            Some(herdr_settings::Command::begin(shared, channel_id).await)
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
        if !herdr_settings::dormant(shared, channel_id).await {
            let model = resolve_model_for_turn(shared, channel_id, effective_provider).await;
            let model = cfg!(unix).then(|| model.unwrap_or("기본값".into()));
            let applied = command.fast(token, store, None, model).await;
            let (enabled, applied) = applied.map_err(std::io::Error::other)?;
            #[cfg(unix)]
            if let Some(model) = applied.relaunch {
                let (said, provider) = (std::sync::OnceLock::new(), effective_provider);
                let id = uuid::Uuid::new_v4().to_string();
                let (by, warn) = ((&*id, "/fast", "/fast"), async || Ok(()));
                let (runtime, say) = (shared.clone(), async |text| {
                    said.set(text).map_err(Error::from)
                });
                let run = super::restart::herdr::run;
                let ran = run(runtime, provider.clone(), channel_id, by, None, warn, say).await;
                ran.map_err(std::io::Error::other)?;
                let mut notice = said.into_inner().unwrap_or_default();
                if herdr_settings::dormant(shared, channel_id).await {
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
        let next = !channel_fast_mode_setting(shared, store)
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
    let currently_enabled = channel_fast_mode_setting(shared, channel_id)
        .await
        .unwrap_or(false);
    let next_enabled = !currently_enabled;
    update_channel_fast_mode(
        shared,
        token,
        channel_id,
        effective_provider,
        next_enabled,
        runtime_channel_id,
    )
    .await?;

    if endpoint.is_some() {
        let shared_with_parent = runtime_channel_id != channel_id;
        return Ok(build_fast_relaunch_notice(
            effective_provider,
            next_enabled,
            shared_with_parent,
        ));
    }
    let reset_pending = shared.overrides.session_reset_pending.contains(&channel_id);
    let notice = if next_enabled {
        build_fast_enabled_notice(effective_provider, reset_pending)
    } else {
        build_fast_disabled_notice(effective_provider, reset_pending)
    };
    let scope = feature_scope_notice(runtime_channel_id != channel_id);
    Ok(format!("{notice}{scope}"))
}

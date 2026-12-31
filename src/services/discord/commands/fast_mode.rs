use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use crate::services::chat::outbound::bot_http::provider_http;
use crate::services::chat::outbound::channel::turn_io;
use crate::services::session_host::surface_policy::uses_relay;

use super::super::{Error, formatting::Context, models::effort::codex_supports_fast, org_schema};
use super::config::{feature_target, resolve_model_for_turn};
use super::config_channel::session_toggle_reset_line;
use super::provider_settings::update_channel_fast_mode;
use crate::services::chat::actions::provider_settings::settings_store_channel;

use super::channel_settings::{Change, NEXT, save_failed};

fn saved_for_next(enabled: bool) -> String {
    format!("{} {NEXT}", Change::Fast(enabled).saved())
}

#[doc = "현재 대화의 빠른 모드를 켜거나 꺼요"]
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
    text_reply::say(ctx, notice.unwrap_or_else(text_reply::command_reason)).await?;
    Ok(())
}

pub(in crate::services::chat) async fn fast_save_notice(
    shared: &std::sync::Arc<super::super::SharedData>,
    token: &str,
    channel_id: ChannelId,
    effective_provider: &ProviderKind,
    settings_channel: impl std::future::Future<Output = ChannelId>,
) -> std::io::Result<String> {
    use crate::services::chat::actions::tui_hosted_settings;
    let method = effective_provider
        .session_feature(|f| f.fast)
        .map_err(std::io::Error::other)?;
    let save = async |store, enabled| {
        update_channel_fast_mode(
            shared,
            token,
            store,
            effective_provider,
            enabled,
            channel_id,
        )
        .await
        .map_err(|e| std::io::Error::other(save_failed("빠른 모드를", e)))
    };
    let toggle = async |store| {
        !shared
            .channel_fast_mode_setting(store)
            .await
            .unwrap_or(false)
    };
    let relayed = uses_relay(effective_provider, channel_id.get());
    let command = match method {
        crate::domain::provider::TuiSetting::LiveTui if !relayed => {
            Some(tui_hosted_settings::Command::begin(shared, channel_id).await)
        }
        _ => None,
    };
    shared
        .check_settings_owner(effective_provider, channel_id)
        .await?;
    let endpoint =
        super::provider_settings::session_endpoint(shared, effective_provider, channel_id).await;
    if let Some(command) = command
        && endpoint.is_some()
    {
        let store = settings_store_channel(channel_id, settings_channel).await;
        if !tui_hosted_settings::dormant(shared, channel_id).await {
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
                let run = crate::services::chat::actions::restart_hosted::run;
                let ran = run(runtime, provider.clone(), channel_id, by, None, warn, say).await;
                ran.map_err(std::io::Error::other)?;
                let mut notice = said.into_inner().unwrap_or_default();
                if tui_hosted_settings::dormant(shared, channel_id).await {
                    save(store, false).await?;
                    notice = format!(
                        "{} 새 세션 모델은 `{model}`이에요.\n{notice}",
                        Change::Fast(false).saved()
                    );
                }
                return Ok(notice);
            }
            let note = applied.note;
            return Ok(format!("{}{note}", Change::Fast(enabled).applied()));
        }
        drop(command);
        let next = toggle(store).await;
        save(store, next).await?;
        return Ok(saved_for_next(next));
    }
    let runtime_channel_id = channel_id;
    let channel_id = settings_channel.await;
    let next_enabled = toggle(channel_id).await;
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
    save(channel_id, next_enabled).await?;

    if relayed {
        return Ok(saved_for_next(next_enabled));
    }
    let saved = Change::Fast(next_enabled).saved();
    let provider = effective_provider.display_name();
    let shared_scope = runtime_channel_id != channel_id;
    if endpoint.is_some() {
        let scope = shared_scope
            .then_some("\n부모 채널과 공유하며 각 세션의 다음 답부터 반영해요.")
            .unwrap_or_default();
        return Ok(format!(
            "{saved} {provider} TUI의 빠른 모드 적용 여부를 아직 확인하지 못했어요.\n다음 답부터 시도해요. 실행 중 변경이 안 되면 맥락을 유지하고 설정한 속도로 TUI를 다시 시작해요(몇 초). 지금 답에 합친 글엔 기존 설정을 써요.\n`/fast` 활성 여부와 추가 사용량·비용은 계정·모델에 따라 달라요.{scope}"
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
    let detail = if next_enabled {
        "서비스 정책에 따라 답이 빨라지고 사용량과 비용이 늘 수 있어요."
    } else {
        "초기화 후 기본 속도로 답해요."
    };
    let scope = if shared_scope {
        "\n부모 채널과 설정을 공유해요. 부모 채널과 공유하는 스레드 중 먼저 답을 시작하는 세션이 초기화돼요."
    } else {
        ""
    };
    let timing = session_toggle_reset_line(reset_pending, NEXT);
    Ok(format!(
        "{saved} {provider} 채널의 `/fast` 설정이에요.\n{detail}\n{timing}{scope}"
    ))
}

use crate::domain::ids::ChannelId;
use crate::services::chat::formatting::{Context, text_reply};
use crate::services::chat::ids;
use crate::services::chat::outbound::bot_http::provider_http;
use crate::services::chat::outbound::channel::turn_io;
#[path = "text_commands/native_stop.rs"]
mod native_stop;
use poise::serenity_prelude as serenity;

use super::super::*;
use super::control::clear_audit::{ClearCommand, failure_reply};
use super::text_command_match::{
    TextCommand,
    TextCommandMatch::{Kept, Retired},
    match_text_command,
};

#[doc = "현재 작업을 중지하고 대화 세션은 유지합니다"]
#[poise::command(slash_command, rename = "stop")]
pub(in crate::services::chat) async fn cmd_stop(ctx: Context<'_>) -> Result<(), Error> {
    let user_id = ids::user_id(ctx.author().id);
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    run_authorized_stop(ctx).await
}

pub(super) async fn run_authorized_stop(ctx: Context<'_>) -> Result<(), Error> {
    use super::stop;
    use crate::services::session_forwarding::{
        ForwardCallerContext, revalidate_local_cancel_owner,
    };

    ctx.defer().await?;
    let channel_id = ids::channel_id(ctx.channel_id());
    log_command_received!(channel_id.get(), &ctx.author().name, "/stop");

    let (shared, provider) = (&ctx.data().shared, &ctx.data().provider);
    let forward = ForwardCallerContext::from_live_globals(shared.pg_pool.clone());
    match stop::forward_cancel(&forward, channel_id).await {
        Ok(Some(answer)) => {
            text_reply::say(ctx, answer).await?;
            log_info_event!(
                "discord_cancel_acknowledged",
                channel_id = channel_id.get(),
                provider = provider.as_str(),
                status = "acknowledged",
            );
            return Ok(());
        }
        Ok(None) => {}
        Err((axum::http::StatusCode::NOT_FOUND, _)) => {
            text_reply::say(ctx, stop::NO_ACTIVE_TURN_RESPONSE).await?;
            return Ok(());
        }
        Err((_, error)) => {
            tracing::error!(channel_id = channel_id.get(), error = %error, "/stop remote cancel failed closed");
            text_reply::say(ctx, stop::FORWARD_FAILED).await?;
            return Ok(());
        }
    }

    if let Err(error) = revalidate_local_cancel_owner(&forward, &channel_id.to_string(), None).await
    {
        tracing::error!(channel_id = channel_id.get(), error = %error, "/stop owner moved before local mutation");
        text_reply::say(
            ctx,
            "중지 요청 중 owner가 변경됐어요. 잠시 후 다시 시도해 주세요.",
        )
        .await?;
        return Ok(());
    }

    let reply = stop::run_slash_stop(shared, provider, channel_id).await;
    let notice = text_reply::say(ctx, reply.text()).await;
    reply.finish(shared, provider, channel_id).await;
    notice.map_err(Into::into)
}

#[doc = "현재 대화 기록을 비웁니다"]
#[poise::command(slash_command, rename = "clear")]
pub(in crate::services::chat) async fn cmd_clear(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let data = ctx.data();
    let channel = ids::channel_id(ctx.channel_id());
    let user_id = ids::user_id(ctx.author().id);
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &data.shared, &data.token).await {
        text_reply::say(ctx, "권한이 없어 세션을 초기화하지 않았어요.").await?;
        return Ok(());
    }

    log_command_received!(channel.get(), user_name, "/clear");
    let http = provider_http(&data.shared.http, ctx.serenity_context());
    let report = match ClearCommand::Slash(ctx.id())
        .clear_all(&turn_io(&http), data, channel, ctx.author())
        .await
    {
        Ok(report) => report,
        Err(error) => {
            tracing::error!(channel_id = channel.get(), %error, "clear failed");
            text_reply::say(ctx, failure_reply(&error)).await?;
            return Ok(());
        }
    };
    text_reply::say(ctx, report.reply()).await?;
    log_info_event!(
        "discord_session_cleared",
        channel_id = channel.get(),
        provider = data.provider.as_str(),
        user_name = %user_name,
        status = if report.confirmed() { "cleared" } else { "partial" },
    );
    Ok(())
}

pub(in crate::services::chat) async fn clear_from_component(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> String {
    match ClearCommand::Slash(component.id.get())
        .clear_all(
            &turn_io(&ctx.http),
            data,
            ids::channel_id(component.channel_id),
            &component.user,
        )
        .await
    {
        Ok(report) if report.confirmed() => report.reply(),
        Err(error) => failure_reply(&error),
        _ => "세션 초기화를 확인하지 못했어요. 직접 `/clear`를 입력해 주세요.".to_owned(),
    }
}

pub async fn handle_text_command(
    ctx: &serenity::Context,
    msg: &serenity::Message,
    data: &Data,
    channel_id: ChannelId,
    text: &str,
) -> Result<bool, Error> {
    use crate::services::chat::http::send_channel_message_reply;
    let say = |text: String| async move {
        send_channel_message_reply(&ctx.http, msg, text).await?;
        Ok::<_, Error>(())
    };
    let reply = match match_text_command(text) {
        None => return Ok(false),
        Some(Retired(name, replacement)) => {
            tracing::info!(
                event = "discord_text_command_retired",
                channel_id = channel_id.get(),
                user_id = msg.author.id.get(),
                command = name,
                "discord_text_command_retired"
            );
            match replacement {
                Some(slash) => {
                    format!("`{name}` 텍스트 명령은 없어졌어요. `{slash}` 커맨드를 쓰세요.")
                }
                None => format!("`{name}` 텍스트 명령은 없어졌어요."),
            }
        }
        Some(Kept(TextCommand::Stop)) => {
            return native_stop::handle(ctx, msg, data, channel_id).await;
        }
        Some(Kept(TextCommand::Model(provider))) => {
            let target = data.shared.channel_runtime(channel_id, &provider).await;
            if let Ok(target) = target
                && data.shared.accepts_command(&msg.author).await
                && target.shared.accepts_command(&msg.author).await
                && data
                    .choose(channel_id, &provider, std::future::ready(Ok(())))
                    .await
                    .is_ok()
            {
                format!("다음 답변 AI로 {}를 선택했어요.", provider.as_str())
            } else {
                "AI를 바꾸지 못했어요.".into()
            }
        }
        Some(Kept(TextCommand::TuiMode(mode))) => {
            super::tuimode::answer(
                data,
                (ctx, channel_id, &msg.author),
                msg.id.get(),
                mode,
                std::future::ready(Ok(())),
                say,
            )
            .await?;
            return Ok(true);
        }
        Some(Kept(TextCommand::Terminal(engine))) => {
            super::restart::run_text_terminal(ctx, msg, data, channel_id, engine).await?;
            return Ok(true);
        }
        Some(Kept(TextCommand::Clear)) => {
            match ClearCommand::Text(msg.id.get())
                .clear_all(&turn_io(&ctx.http), data, channel_id, &msg.author)
                .await
            {
                Ok(report) => report.excluding(ids::message_id(msg.id)).reply(),
                Err(error) => {
                    tracing::warn!(
                        event = "discord_command_failed",
                        channel_id = channel_id.get(),
                        user_id = msg.author.id.get(),
                        user_name = %msg.author.name,
                        command = "!clear",
                        reason = %error,
                        "discord_command_failed"
                    );
                    failure_reply(&error)
                }
            }
        }
        Some(Kept(TextCommand::Restart)) => {
            super::restart::run_text_restart(ctx, msg, data, channel_id).await?;
            return Ok(true);
        }
    };
    let _ = say(reply).await;
    Ok(true)
}

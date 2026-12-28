use crate::domain::ids::ChannelId;
use crate::services::discord::id_bridge;
mod native_stop;
use poise::serenity_prelude as serenity;

use super::super::*;
use super::control::clear_audit::{ClearCommand, failure_reply};
use super::text_command_match::{TextCommand, TextCommandMatch, match_text_command};

#[cfg(test)]
#[path = "text_commands/clear_refusal_reply_tests.rs"]
mod clear_refusal_reply_tests;

/// /clear — Clear AI conversation history
#[poise::command(slash_command, rename = "clear")]
pub(in crate::services::discord) async fn cmd_clear(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let data = ctx.data();
    let channel = id_bridge::channel_id(ctx.channel_id());
    let user_id = id_bridge::user_id(ctx.author().id);
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &data.shared, &data.token).await {
        text_reply::say(ctx, "권한이 없어 세션을 초기화하지 않았어요.").await?;
        return Ok(());
    }

    log_command_received!(channel.get(), user_name, "/clear");
    let http = data.shared.provider_http(ctx.serenity_context());
    let report = match ClearCommand::Slash
        .run(&http, &data.shared, &data.provider, channel, user_id)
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

pub(in crate::services::discord) async fn clear_from_component(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> String {
    match ClearCommand::Slash
        .run(
            &ctx.http,
            &data.shared,
            &data.provider,
            id_bridge::channel_id(component.channel_id),
            id_bridge::user_id(component.user.id),
        )
        .await
    {
        Ok(report) if report.confirmed() => report.reply(),
        Err(error) => failure_reply(&error),
        _ => "세션 초기화를 확인하지 못했어요. 직접 `/clear`를 입력해 주세요.".to_owned(),
    }
}

pub(in crate::services::discord) async fn handle_text_command(
    ctx: &serenity::Context,
    msg: &serenity::Message,
    data: &Data,
    channel_id: ChannelId,
    text: &str,
) -> Result<bool, Error> {
    let command = match match_text_command(text) {
        Some(TextCommandMatch::Kept(command)) => command,
        Some(TextCommandMatch::Retired(name, replacement)) => {
            tracing::info!(
                event = "discord_text_command_retired",
                channel_id = channel_id.get(),
                user_id = msg.author.id.get(),
                command = name,
                "discord_text_command_retired"
            );
            let reply = match replacement {
                Some(slash) => {
                    format!("`{name}` 텍스트 명령은 없어졌어요. `{slash}` 커맨드를 쓰세요.")
                }
                None => format!("`{name}` 텍스트 명령은 없어졌어요."),
            };
            let _ =
                crate::services::discord::http::send_channel_message_reply(&ctx.http, msg, reply)
                    .await;
            return Ok(true);
        }
        None => return Ok(false),
    };

    match command {
        TextCommand::Stop => native_stop::handle(ctx, msg, data, channel_id).await,
        TextCommand::TuiMode(mode) => {
            let say = |text: String| async move {
                crate::services::discord::http::send_channel_message_reply(&ctx.http, msg, text)
                    .await
                    .map(|_| ())
                    .map_err(Error::from)
            };
            super::tuimode::answer(
                data,
                (ctx, channel_id, &msg.author),
                msg.id.get(),
                mode,
                std::future::ready(Ok(())),
                say,
            )
            .await?;
            Ok(true)
        }
        TextCommand::Clear => {
            let reply = match ClearCommand::Text
                .run(
                    &ctx.http,
                    &data.shared,
                    &data.provider,
                    channel_id,
                    id_bridge::user_id(msg.author.id),
                )
                .await
            {
                Ok(report) => report.excluding(id_bridge::message_id(msg.id)).reply(),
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
            };
            let _ =
                crate::services::discord::http::send_channel_message_reply(&ctx.http, msg, reply)
                    .await;
            Ok(true)
        }
        TextCommand::Restart => {
            super::restart::run_text_restart(ctx, msg, data, channel_id).await?;
            Ok(true)
        }
    }
}

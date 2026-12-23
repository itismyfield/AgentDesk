//! Text stop execution shares native delivery results with slash and mailbox stops.
use super::*;
use crate::services::discord::turn_stop::CommandStop;
use crate::services::session_forwarding::{ForwardCallerContext, forward_remote_cancel_if_needed};

pub(super) async fn handle(
    ctx: &serenity::Context,
    msg: &serenity::Message,
    data: &Data,
    channel_id: ChannelId,
) -> Result<bool, Error> {
    {
        let stop_lookup = super::super::super::turn_stop::begin_user_stop(
            &data.shared,
            &data.provider,
            channel_id,
            true,
            "!stop",
        )
        .await;
        if matches!(
            &stop_lookup,
            CommandStop::NoActiveTurn | CommandStop::HostRefused
        ) && data.shared.pg_pool.is_some()
            && let Some(reply) = remote_reply(&data.shared, channel_id).await
        {
            let _ =
                crate::services::discord::http::send_channel_message_reply(&ctx.http, msg, reply)
                    .await;
            return Ok(true);
        }
        match stop_lookup {
            CommandStop::Native(stop) => {
                if stop.should_reply() {
                    let _ = crate::services::discord::http::send_channel_message_reply(
                        &ctx.http,
                        msg,
                        stop.text(),
                    )
                    .await;
                }
                if stop.finish().await.token.is_some() {
                    super::super::stop::after_native_publish(
                        &data.shared,
                        &data.provider,
                        channel_id,
                        Some("!stop"),
                    )
                    .await;
                }
            }
            CommandStop::Session(stop) => {
                stop.interrupt("!stop").await;
            }
            CommandStop::Stop(stop) => {
                let policy = crate::domain::tmux_cleanup::TmuxCleanupPolicy::PreserveSession;
                let termination_recorded = stop.stop(policy, "!stop").await.termination_recorded;
                super::super::stop::complete_text_stop(
                    &data.shared,
                    &data.provider,
                    channel_id,
                    "!stop",
                    termination_recorded,
                );
            }
            CommandStop::Observed(_)
            | CommandStop::AlreadyStopping
            | CommandStop::HostRefused
            | CommandStop::ActiveTurnRefused
            | CommandStop::NoActiveTurn => {
                let _ = crate::services::discord::http::send_channel_message_reply(
                    &ctx.http,
                    msg,
                    super::super::stop::command_text(&stop_lookup),
                )
                .await;
            }
            #[cfg(unix)]
            CommandStop::Herdr(stop) => {
                let _ = crate::services::discord::http::send_channel_message_reply(
                    &ctx.http,
                    msg,
                    stop.reply(),
                )
                .await;
            }
        }
        Ok(true)
    }
}

async fn remote_reply(shared: &Arc<SharedData>, channel: ChannelId) -> Option<String> {
    let forward = ForwardCallerContext::from_live_globals(shared.pg_pool.clone());
    match forward_remote_cancel_if_needed(
        &forward,
        &axum::http::HeaderMap::new(),
        &channel.to_string(),
        &serde_json::json!({"force": false}),
    )
    .await
    {
        Ok(answer) => answer.as_ref().map(super::super::stop::remote_cancel_reply),
        Err(error) => {
            tracing::warn!(channel_id = channel.get(), %error, "!stop remote cancel failed");
            Some("중지 요청을 owner에 전달하지 못했어요. 잠시 후 다시 시도해 주세요.".into())
        }
    }
}

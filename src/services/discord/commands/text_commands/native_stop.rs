use super::super::stop::{self, TEXT_STOP};
use super::*;
use crate::services::discord::turn_stop::{CommandStop, begin_user_stop};
use crate::services::session_forwarding::ForwardCallerContext;

pub(super) async fn handle(
    ctx: &serenity::Context,
    msg: &serenity::Message,
    data: &Data,
    channel_id: ChannelId,
) -> Result<bool, Error> {
    let (shared, provider) = (&data.shared, &data.provider);
    let local = begin_user_stop(shared, provider, channel_id, TEXT_STOP).await;
    if let CommandStop::Stop(stop) = local {
        stop::finish_native_stop(shared, provider, channel_id, TEXT_STOP, stop).await;
        return Ok(true);
    }
    let remote = if matches!(local, CommandStop::NoActiveTurn | CommandStop::HostRefused)
        && shared.pg_pool.is_some()
    {
        let forward = ForwardCallerContext::from_live_globals(shared.pg_pool.clone());
        match stop::forward_cancel(&forward, channel_id).await {
            Ok(reply) => reply,
            Err((_, error)) => {
                tracing::warn!(channel_id = channel_id.get(), %error, "!stop remote cancel failed");
                Some(stop::FORWARD_FAILED.into())
            }
        }
    } else {
        None
    };
    let reply = remote.unwrap_or_else(|| stop::command_text(&local).into());
    let _ = crate::services::discord::http::send_channel_message_reply(&ctx.http, msg, reply).await;
    Ok(true)
}

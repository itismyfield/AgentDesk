use super::super::stop::{self, TEXT_STOP};
use super::*;
use crate::services::chat::stop::{CommandStop, begin_user_stop};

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
    let reply = if matches!(local, CommandStop::NoActiveTurn | CommandStop::HostRefused)
        && shared.pg_pool.is_some()
    {
        let actor = ids::user_id(msg.author.id);
        stop::discord_stop(data, channel_id, actor, msg.id.get(), Some(local))
            .await
            .0
    } else {
        stop::command_text(&local).into()
    };
    let _ = crate::services::chat::http::send_channel_message_reply(&ctx.http, msg, reply).await;
    Ok(true)
}

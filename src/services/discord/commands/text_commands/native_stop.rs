use super::super::stop::{self, TEXT_STOP};
use super::*;
use crate::services::chat::stop::{CommandStop, judged_stop::begin_local_stop};

pub(super) async fn handle(
    ctx: &serenity::Context,
    msg: &serenity::Message,
    data: &Data,
    channel_id: ChannelId,
) -> Result<bool, Error> {
    let (shared, provider) = (&data.shared, &data.provider);
    let local = begin_local_stop(
        shared,
        provider,
        channel_id,
        TEXT_STOP,
        Some(msg.author.id.get()),
    )
    .await
    .0;
    let (reply, local) = if matches!(local, CommandStop::NoActiveTurn | CommandStop::HostRefused)
        && shared.pg_pool.is_some()
    {
        let actor = ids::user_id(msg.author.id);
        let (reply, _) =
            stop::discord_stop(data, channel_id, actor, msg.id.get(), Some(local)).await;
        (reply, None)
    } else {
        (stop::command_text(&local), Some(local))
    };
    let send = crate::services::chat::http::send_channel_message_reply(&ctx.http, msg, reply);
    stop::reply_to_text_stop(shared, provider, channel_id, local, send).await;
    Ok(true)
}

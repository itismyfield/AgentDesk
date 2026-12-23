use poise::serenity_prelude as serenity;
#[cfg(unix)]
use serenity::ChannelId;
use serenity::{GuildChannel, GuildId};
use std::sync::Arc;

pub(super) async fn active_threads(
    http: &Arc<serenity::Http>,
    guild: GuildId,
) -> Vec<GuildChannel> {
    match guild.get_active_threads(http).await {
        Ok(result) => result.threads,
        Err(error) => {
            tracing::debug!(%guild, %error, "could not list active Discord threads");
            Vec::new()
        }
    }
}

#[cfg(unix)]
pub(super) const CONNECT: &str = "adk:bg:connect";

#[cfg(unix)]
pub(super) async fn has_output_starter(
    http: &serenity::Http,
    bot: serenity::UserId,
    parent: ChannelId,
    thread: ChannelId,
) -> bool {
    let starter = thread.get().into();
    adk_discord::services::discord::http::channel_message_value(http, parent, starter)
        .await
        .is_ok_and(|card| {
            card["author"]["id"] == bot.to_string() && has_connect(&card["components"])
        })
}

#[cfg(unix)]
fn has_connect(components: &serde_json::Value) -> bool {
    let mut parts = components.as_array().into_iter().flatten();
    parts.any(|part| part["custom_id"] == CONNECT || has_connect(&part["components"]))
}

#[cfg(unix)]
pub(super) async fn archive_threads(http: Arc<serenity::Http>, parent: ChannelId) {
    let lookup = tokio::try_join!(parent.to_channel(&http), http.get_current_user());
    let Ok((serenity::Channel::Guild(channel), bot)) = lookup else {
        tracing::warn!(%parent, "subagent thread archive skipped");
        return;
    };
    for thread in active_threads(&http, channel.guild_id).await {
        if thread.parent_id == Some(parent)
            && thread.owner_id == Some(bot.id)
            && has_output_starter(&http, bot.id, parent, thread.id).await
        {
            let end = serenity::EditThread::new().archived(true);
            if let Err(error) = thread.id.edit_thread(&http, end).await {
                tracing::warn!(thread = %thread.id, %error, "subagent thread archive failed");
            }
        }
    }
}

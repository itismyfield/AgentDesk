use std::sync::Arc;

use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude::{
    self as serenity, AutoArchiveDuration, ChannelType, CreateThread, EditThread, Http,
};

use super::rest::build_serenity_http;
use super::transport::{SerenityOutboundClient, channel_unavailable};
use crate::domain::channel::{ChannelInfo, ChannelMessage, MarkedMessage};
use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::domain::outbound::OutboundDelivery;
use crate::services::discord::id_bridge::checked_read;
use crate::services::discord::outbound::bot_http::RuntimeHttpCache;
use crate::services::discord::shared_state::PortFuture;
use crate::services::discord::{SharedData, safety_refusal_card, settings, thread_api};

fn bot(cache: &RuntimeHttpCache) -> Result<Arc<Http>, String> {
    cache.bot().ok_or_else(|| "no http".to_string())
}

pub fn outbound(
    shared: &SharedData,
    token_hash: Option<&str>,
) -> Option<Arc<dyn OutboundDelivery>> {
    let http = match token_hash {
        Some(hash) => {
            let token = settings::resolve_discord_token_by_hash(hash)?;
            Arc::new(build_serenity_http(&token))
        }
        None => shared.http.bot()?,
    };
    Some(Arc::new(SerenityOutboundClient::new(
        http,
        shared.api_timestamps.clone(),
    )))
}

pub fn channel(
    cache: &RuntimeHttpCache,
    channel: ChannelId,
) -> PortFuture<'_, Result<Option<ChannelInfo>, String>> {
    Box::pin(async move {
        let http = bot(cache)?;
        let read = admitted(channel.to_channel(&http)).await;
        checked_read(channel, read.as_ref().map_err(ToString::to_string))
    })
}

pub fn message(
    cache: &RuntimeHttpCache,
    (channel, message): (ChannelId, MessageId),
) -> PortFuture<'_, Result<ChannelMessage, String>> {
    Box::pin(async move {
        let http = bot(cache)?;
        let read = admitted(channel.message(&http, message)).await;
        let read = read.map_err(|error| error.to_string())?;
        Ok(ChannelMessage {
            id: read.id,
            channel_id: read.channel_id,
            guild_id: read.guild_id.map(|guild| guild.get()),
            author_id: read.author.id,
            author_is_bot: read.author.bot,
            content: read.content,
        })
    })
}

pub fn marked_message(
    cache: &RuntimeHttpCache,
    wanted: MarkedMessage,
) -> PortFuture<'_, Result<Option<MessageId>, (String, bool)>> {
    Box::pin(async move {
        let http = bot(cache).map_err(|error| (error, false))?;
        let found = find_marked(&http, &wanted).await;
        found.map_err(|error| (error.to_string(), channel_unavailable(&error)))
    })
}

async fn find_marked(
    http: &serenity::Http,
    wanted: &MarkedMessage,
) -> serenity::Result<Option<MessageId>> {
    let bot_id = admitted(http.get_current_user()).await?.id;
    let mut cursor = wanted.after;
    loop {
        let page = serenity::GetMessages::new().after(cursor).limit(100);
        let messages = admitted(wanted.channel.messages(http, page)).await?;
        if let Some(posted) = messages.iter().find(|message| {
            message.author.id == bot_id
                && wanted.texts.contains(&message.content.as_str())
                && message.embeds.iter().any(|embed| {
                    embed
                        .footer
                        .as_ref()
                        .is_some_and(|footer| footer.text == wanted.footer)
                })
        }) {
            return Ok(Some(posted.id));
        }
        if messages.len() < 100 {
            return Ok(None);
        }
        cursor = messages
            .iter()
            .map(|message| message.id)
            .max()
            .filter(|next| *next > cursor)
            .ok_or(serenity::Error::Other(
                "custody notice history cursor did not advance",
            ))?;
    }
}

pub fn user_name(cache: &RuntimeHttpCache, user: UserId) -> PortFuture<'_, Option<String>> {
    Box::pin(async move {
        let http = bot(cache).ok()?;
        let read = admitted(user.to_user(&http)).await;
        read.ok().map(|user| user.name)
    })
}

pub fn safety_refused(cache: &RuntimeHttpCache, channel: u64, key: &str) {
    safety_refusal_card::refused(channel, key, cache.bot());
}

pub fn archive_threads(cache: &RuntimeHttpCache, source: ChannelId) {
    if let Some(http) = cache.bot() {
        thread_api::archive_threads(http, source);
    }
}

pub fn safety_reset(channel: u64) -> Option<PortFuture<'static, ()>> {
    let retire = safety_refusal_card::reset(channel, None)?;
    Some(Box::pin(retire))
}

pub fn typing(cache: &RuntimeHttpCache, channel: ChannelId) -> PortFuture<'_, Result<(), String>> {
    Box::pin(async move {
        let http = bot(cache)?;
        super::rest::typing(&http, channel).await
    })
}

pub fn open_thread(
    cache: &RuntimeHttpCache,
    parent: ChannelId,
    name: String,
) -> PortFuture<'_, Result<ChannelId, String>> {
    Box::pin(async move {
        let builder = CreateThread::new(name)
            .kind(ChannelType::PublicThread)
            .auto_archive_duration(AutoArchiveDuration::OneWeek);
        admitted(parent.create_thread(&bot(cache)?, builder))
            .await
            .map(|thread| thread.id)
            .map_err(|error| error.to_string())
    })
}

pub fn close_thread(
    cache: &RuntimeHttpCache,
    thread: ChannelId,
) -> PortFuture<'_, Result<(), String>> {
    Box::pin(async move {
        let closed = EditThread::new().archived(true).locked(true);
        admitted(thread.edit_thread(&bot(cache)?, closed))
            .await
            .map(drop)
            .map_err(|error| error.to_string())
    })
}

pub async fn report_managed_reset(
    reset: &crate::services::discord::shared_state::ManagedReset,
    http: &poise::serenity_prelude::Http,
    channel_id: ChannelId,
    command: &str,
) -> bool {
    let crate::services::discord::shared_state::ManagedReset::Refused(reason) = reset else {
        return false;
    };
    let notice = format!("{command}을(를) 적용하지 않았어요: {reason}");
    if let Err(error) =
        crate::services::discord::http::send_channel_message(http, channel_id, &notice).await
    {
        tracing::warn!(channel_id = channel_id.get(), %error, "refusal notice failed");
    }
    true
}

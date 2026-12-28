use std::sync::Arc;

use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude::{AutoArchiveDuration, ChannelType, CreateThread, EditThread, Http};

use crate::domain::ids::{ChannelId, UserId};
use crate::services::discord::shared_state::{PortFuture, RuntimeHttpCache};

fn bot(cache: &RuntimeHttpCache) -> Result<Arc<Http>, String> {
    cache.bot().ok_or_else(|| "no http".to_string())
}

pub fn typing(cache: &RuntimeHttpCache, channel: ChannelId) -> PortFuture<'_, Result<(), String>> {
    Box::pin(async move { super::rest::typing(&bot(cache)?, channel).await })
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

pub fn user_name(cache: &RuntimeHttpCache, user: UserId) -> PortFuture<'_, Option<String>> {
    Box::pin(async move {
        let http = bot(cache).ok()?;
        admitted(user.to_user(&http))
            .await
            .ok()
            .map(|user| user.name)
    })
}

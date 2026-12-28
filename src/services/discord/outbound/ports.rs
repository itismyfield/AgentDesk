use std::sync::Arc;

use adk_runtime::services::discord_http::{self, admitted};
use poise::serenity_prelude::{
    AutoArchiveDuration, ChannelType, CreateThread, EditThread, Http, UserId,
};

use super::transport::SerenityOutboundClient;
use crate::domain::ids::ChannelId;
use crate::domain::outbound::OutboundDelivery;
use crate::services::discord::SharedData;
use crate::services::discord::shared_state::PortFuture;

fn bot(shared: &SharedData) -> Result<Arc<Http>, String> {
    shared
        .serenity_http_or_token_fallback()
        .ok_or_else(|| "no http".to_string())
}

pub fn outbound(shared: &Arc<SharedData>) -> Option<Arc<dyn OutboundDelivery>> {
    let http = shared.serenity_http_or_token_fallback()?;
    Some(Arc::new(SerenityOutboundClient::new(http, shared.clone())))
}

pub fn typing(shared: &SharedData, channel: ChannelId) -> PortFuture<'_, Result<(), String>> {
    Box::pin(async move { discord_http::typing(&bot(shared)?, channel).await })
}

pub fn open_thread(
    shared: &SharedData,
    parent: ChannelId,
    name: String,
) -> PortFuture<'_, Result<ChannelId, String>> {
    Box::pin(async move {
        let builder = CreateThread::new(name)
            .kind(ChannelType::PublicThread)
            .auto_archive_duration(AutoArchiveDuration::OneWeek);
        admitted(parent.create_thread(&bot(shared)?, builder))
            .await
            .map(|thread| thread.id)
            .map_err(|error| error.to_string())
    })
}

pub fn close_thread(shared: &SharedData, thread: ChannelId) -> PortFuture<'_, Result<(), String>> {
    Box::pin(async move {
        let closed = EditThread::new().archived(true).locked(true);
        admitted(thread.edit_thread(&bot(shared)?, closed))
            .await
            .map(drop)
            .map_err(|error| error.to_string())
    })
}

pub fn user_name(shared: &SharedData, user: UserId) -> PortFuture<'_, Option<String>> {
    Box::pin(async move {
        let http = bot(shared).ok()?;
        admitted(user.to_user(&http))
            .await
            .ok()
            .map(|user| user.name)
    })
}

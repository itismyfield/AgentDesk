use poise::serenity_prelude as serenity;
use serenity::{ChannelId, GuildChannel, GuildId};
use std::sync::Arc;

pub async fn active_threads(http: &Arc<serenity::Http>, guild: GuildId) -> Vec<GuildChannel> {
    match adk_runtime::services::discord_http::admitted(guild.get_active_threads(http)).await {
        Ok(result) => result.threads,
        Err(error) => {
            tracing::debug!(%guild, %error, "could not list active Discord threads");
            Vec::new()
        }
    }
}

pub const CONNECT: &str = "adk:bg:connect";

pub fn connect_source(id: &str, parent: ChannelId) -> Option<ChannelId> {
    match id.strip_prefix(CONNECT)? {
        "" => Some(parent),
        suffix => suffix.strip_prefix(':')?.parse().ok(),
    }
}

pub fn connect_button(parts: &serde_json::Value, parent: ChannelId) -> Option<(&str, ChannelId)> {
    parts.as_array()?.iter().find_map(|part| {
        part["custom_id"]
            .as_str()
            .and_then(|id| Some((id, connect_source(id, parent)?)))
            .or_else(|| connect_button(&part["components"], parent))
    })
}

pub fn card_parent(channel: &GuildChannel) -> Option<ChannelId> {
    use serenity::ChannelType::{NewsThread, PublicThread};
    matches!(channel.kind, NewsThread | PublicThread)
        .then_some(channel.parent_id)
        .flatten()
}

pub async fn starter_source(
    http: &serenity::Http,
    bot: serenity::UserId,
    parent: ChannelId,
    thread: ChannelId,
) -> Option<ChannelId> {
    let card = super::http::channel_message_value(http, parent, thread.get().into())
        .await
        .ok()?;
    (card["author"]["id"] == bot.to_string()).then_some(())?;
    Some(connect_button(&card["components"], parent)?.1)
}

impl super::SharedData {
    pub fn archive_replaced_session(
        &self,
        provider: &super::ProviderKind,
        channel: ChannelId,
        (previous, next): (Option<&str>, Option<&str>),
        http: Option<&Arc<serenity::Http>>,
    ) {
        let uuid = |id: &str| uuid::Uuid::parse_str(id.trim()).ok();
        if cfg!(unix)
            && *provider == super::ProviderKind::Claude
            && let Some(old) = previous.map(str::trim).filter(|id| !id.is_empty())
            && !next.is_some_and(|id| {
                old == id.trim() || uuid(old).is_some_and(|a| Some(a) == uuid(id))
            })
            && let Some(http) = http
                .cloned()
                .or_else(|| self.serenity_http_or_token_fallback())
        {
            archive_threads(http, channel);
        }
    }
}

pub fn archive_threads(http: Arc<serenity::Http>, source: ChannelId) {
    let before = chrono::Utc::now().timestamp_millis();
    drop(tokio::spawn(archive_before(http, source, before)));
}

async fn archive_before(http: Arc<serenity::Http>, source: ChannelId, before: i64) {
    let lookup = tokio::try_join!(
        adk_runtime::services::discord_http::admitted(source.to_channel(&http)),
        adk_runtime::services::discord_http::admitted(http.get_current_user())
    );
    let Ok((serenity::Channel::Guild(channel), bot)) = lookup else {
        tracing::warn!(%source, "subagent thread archive skipped");
        return;
    };
    let parent = card_parent(&channel).unwrap_or(source);
    for thread in active_threads(&http, channel.guild_id).await {
        if thread.parent_id == Some(parent)
            && thread.id.created_at().timestamp_millis() < before
            && thread.owner_id == Some(bot.id)
            && starter_source(&http, bot.id, parent, thread.id).await == Some(source)
        {
            let end = serenity::EditThread::new().archived(true);
            if let Err(error) =
                adk_runtime::services::discord_http::admitted(thread.id.edit_thread(&http, end))
                    .await
            {
                tracing::warn!(thread = %thread.id, %error, "subagent thread archive failed");
            }
        }
    }
}

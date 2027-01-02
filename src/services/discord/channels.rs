use crate::domain::ids::ChannelId;
use crate::services::chat::{decision_forums, ids, settings};
use adk_runtime::services::discord_http::rest_admission::admitted;
use poise::serenity_prelude as serenity;
use serde_json::{Value, json};
use std::num::NonZeroU64;

pub async fn create(
    http: &serenity::Http,
    guild: NonZeroU64,
    name: &str,
    is_category: bool,
    category_id: Option<&str>,
    topic: Option<&str>,
) -> Result<Value, String> {
    let guild_id = serenity::GuildId::new(guild.get());
    let category = category_id
        .map(|raw| {
            raw.parse::<u64>()
                .map(serenity::ChannelId::new)
                .map_err(|err| format!("invalid category id {raw:?}: {err}"))
        })
        .transpose()?;
    let (channel_kind, kind_name, create_name) = if is_category {
        (serenity::ChannelType::Category, "category", "category")
    } else {
        (serenity::ChannelType::Text, "text", "channel")
    };
    let existing = admitted("read", guild_id.channels(http))
        .await
        .map_err(|err| format!("list channels for guild {guild_id}: {err}"))?;
    let (id, channel, created) = if let Some((id, channel)) =
        existing.into_iter().find(|(_, channel)| {
            channel.kind == channel_kind
                && channel.name == name
                && (is_category || channel.parent_id == category)
        }) {
        (id, channel, false)
    } else {
        let mut builder = serenity::builder::CreateChannel::new(name).kind(channel_kind);
        if let Some(category) = category {
            builder = builder.category(category);
        }
        if let Some(topic) = topic {
            builder = builder.topic(topic);
        }
        let channel = admitted("command", guild_id.create_channel(http, builder))
            .await
            .map_err(|err| format!("create {create_name} {name:?}: {err}"))?;
        (channel.id, channel, true)
    };
    let mut result = json!({
        "id": id.get().to_string(),
        "name": channel.name,
        "kind": kind_name,
    });
    if !is_category {
        result["category_id"] = json!(category.map(|c| c.get().to_string()));
    }
    result["created"] = json!(created);
    Ok(result)
}

pub async fn update_topic(
    http: &serenity::Http,
    guild: NonZeroU64,
    id: u64,
    topic: &str,
    registered: bool,
) -> Result<Value, String> {
    let guild = serenity::GuildId::new(guild.get());
    let channel = serenity::ChannelId::new(id);
    let read = || async {
        admitted("read", http.get_channel(channel))
            .await
            .map_err(|err| err.to_string())?
            .guild()
            .filter(|c| c.guild_id == guild && c.id == channel)
            .ok_or_else(|| "channel outside configured guild".to_string())
    };
    let current = read().await?;
    if !registered
        && settings::direct_role_binding(ChannelId::new(id), Some(&current.name)).is_none()
    {
        return Err("channel not registered".into());
    }
    admitted(
        "command",
        http.edit_channel(channel, &json!({"topic": topic}), None),
    )
    .await
    .map_err(|err| err.to_string())?;
    let updated = read().await?;
    if updated.topic.as_deref().unwrap_or_default() != topic {
        return Err("channel topic verification failed".into());
    }
    Ok(
        json!({"id": id.to_string(), "name": current.name, "previous_topic": current.topic, "topic": updated.topic}),
    )
}

pub async fn create_forum(
    pool: &sqlx::PgPool,
    http: &serenity::Http,
    config: &crate::config::decisions::DecisionsConfig,
    guild: NonZeroU64,
    category: ChannelId,
    name: &str,
    topic: Option<&str>,
) -> Result<Value, String> {
    let guild = serenity::GuildId::new(guild.get());
    let forum = decision_forums::resolve_or_create(
        pool,
        http,
        config,
        guild,
        ids::sdk_channel(category),
        name,
        topic,
    )
    .await
    .map_err(|error| error.to_string())?;
    Ok(json!({
        "id": forum.id.to_string(),
        "name": forum.name,
        "kind": "forum",
        "category_id": category.get().to_string(),
        "created": forum.created,
    }))
}

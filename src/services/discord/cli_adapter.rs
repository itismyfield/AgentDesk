use crate::services::chat::status::HealthRegistry;
use poise::serenity_prelude::{
    self as serenity, ChannelId, Error, Http, UserId,
    http::{LightMethod, Request, Route},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub fn command_http(registry: Option<&HealthRegistry>) -> Result<Arc<serenity::Http>, String> {
    let registry = registry.ok_or_else(|| "Discord health registry not available".to_string())?;
    crate::services::chat::outbound::bot_http::clients(registry)
        .utility_bot(crate::domain::bot_role::UtilityBotRole::Command)
        .client()
        .http
        .clone()
        .ok_or_else(|| "command bot HTTP not initialized (missing command token?)".to_string())
}

pub fn parse_guild_id(raw: &str) -> Result<u64, String> {
    raw.parse::<u64>()
        .map(|id| serenity::GuildId::new(id).get())
        .map_err(|err| format!("invalid guild id {raw:?}: {err}"))
}

pub async fn create_channel(
    http: &serenity::Http,
    guild_id: u64,
    name: &str,
    category_only: bool,
    category_id: Option<&str>,
    topic: Option<&str>,
) -> Result<Value, String> {
    let guild_id = serenity::GuildId::new(guild_id);
    let category = category_id
        .map(|raw| {
            raw.parse::<u64>()
                .map(serenity::ChannelId::new)
                .map_err(|err| format!("invalid category id {raw:?}: {err}"))
        })
        .transpose()?;
    let (channel_kind, kind_name, create_name) = if category_only {
        (serenity::ChannelType::Category, "category", "category")
    } else {
        (serenity::ChannelType::Text, "text", "channel")
    };
    let existing = guild_id
        .channels(http)
        .await
        .map_err(|err| format!("list channels for guild {guild_id}: {err}"))?;
    let (id, channel, created) = if let Some((id, channel)) =
        existing.into_iter().find(|(_, channel)| {
            channel.kind == channel_kind
                && channel.name == name
                && (category_only || channel.parent_id == category)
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
        let channel = guild_id
            .create_channel(http, builder)
            .await
            .map_err(|err| format!("create {create_name} {name:?}: {err}"))?;
        (channel.id, channel, true)
    };
    let mut result = json!({
        "id": id.get().to_string(),
        "name": channel.name,
        "kind": kind_name,
    });
    if !category_only {
        result["category_id"] = json!(category.map(|c| c.get().to_string()));
    }
    result["created"] = json!(created);
    Ok(result)
}

pub async fn update_channel_topic(
    http: &serenity::Http,
    guild_id: u64,
    id: u64,
    topic: &str,
    remote_agents: &crate::config::remote_agents::RemoteAgentsConfig,
) -> Result<Value, String> {
    let guild = serenity::GuildId::new(guild_id);
    let channel = serenity::ChannelId::new(id);
    let read = || async {
        http.get_channel(channel)
            .await
            .map_err(|err| err.to_string())?
            .guild()
            .filter(|c| c.guild_id == guild && c.id == channel)
            .ok_or_else(|| "channel outside configured guild".to_string())
    };
    let current = read().await?;
    if !remote_agents
        .bindings
        .iter()
        .any(|binding| binding.channel_id == id)
        && crate::services::chat::settings::direct_role_binding(
            crate::domain::ids::ChannelId::new(id),
            Some(&current.name),
        )
        .is_none()
    {
        return Err("channel not registered".into());
    }
    http.edit_channel(channel, &json!({"topic": topic}), None)
        .await
        .map_err(|err| err.to_string())?;
    let updated = read().await?;
    if updated.topic.as_deref().unwrap_or_default() != topic {
        return Err("channel topic verification failed".into());
    }
    Ok(json!({"id": id.to_string(), "name": current.name, "previous_topic": current.topic, "topic": updated.topic}))
}

pub async fn create_forum(
    pool: Option<&sqlx::PgPool>,
    config: &crate::config::decisions::DecisionsConfig,
    http: &serenity::Http,
    guild_id: u64,
    name: &str,
    category_id: Option<&str>,
    topic: Option<&str>,
) -> Result<Value, String> {
    let raw = category_id.ok_or("--kind forum needs --category-id")?;
    let category = raw
        .parse()
        .map(serenity::ChannelId::new)
        .map_err(|err| format!("invalid category id {raw:?}: {err}"))?;
    let pool = pool.ok_or("--kind forum needs PostgreSQL for its create journal")?;
    let guild = serenity::GuildId::new(guild_id);
    let forum = crate::services::chat::decision_forums::resolve_or_create(
        pool, http, config, guild, category, name, topic,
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

pub async fn archive(
    http: &Http,
    thread: &str,
    expect_parent: &str,
    remove_owner: bool,
    owner_id: Option<u64>,
) -> Result<Value, String> {
    let owner = if remove_owner {
        let id = owner_id
            .filter(|id| *id != 0)
            .ok_or("cannot remove owner: discord.owner_id is not configured")?;
        Some(UserId::new(id))
    } else {
        None
    };
    let thread_id = thread
        .parse::<ChannelId>()
        .map_err(|err| format!("invalid thread id {thread:?}: {err}"))?;
    let expected_parent_id = expect_parent
        .parse::<ChannelId>()
        .map_err(|err| format!("invalid expected parent id {expect_parent:?}: {err}"))?;

    let route = Route::Channel {
        channel_id: thread_id,
    };
    let channel: Value = http
        .fire(Request::new(route, LightMethod::Get))
        .await
        .map_err(|err| format!("read thread {thread_id}: {err}"))?;
    if !matches!(channel["type"].as_u64(), Some(10..=12)) {
        return Err(format!("channel {thread_id} is not a Discord thread"));
    }
    let parent_id = ChannelId::deserialize(&channel["parent_id"])
        .map_err(|err| format!("invalid parent_id for thread {thread_id}: {err}"))?;
    if parent_id != expected_parent_id {
        return Err(format!(
            "thread {thread_id} has parent {parent_id}, expected {expected_parent_id}"
        ));
    }

    let already_archived = is_archived(&channel);
    let patch_archived = |archived: bool| {
        let body = json!({ "archived": archived }).to_string().into_bytes();
        http.fire::<Value>(Request::new(route, LightMethod::Patch).body(Some(body)))
    };
    let mut needs_archive = !already_archived;
    let mut owner_error = None;
    if let Some(user) = owner {
        let mut removal = http.remove_thread_channel_member(thread_id, user).await;
        if already_archived && status(&removal) == Some(400) {
            removal = patch_archived(false).await.map(drop);
            needs_archive = !matches!(status(&removal), Some(400..=499));
            if removal.is_ok() {
                removal = http.remove_thread_channel_member(thread_id, user).await;
            }
        }
        if status(&removal) != Some(404) {
            owner_error = removal.err();
        }
    }
    if needs_archive {
        let updated = patch_archived(true)
            .await
            .map_err(|err| format!("archive thread {thread_id}: {err}"))?;
        if !is_archived(&updated) {
            return Err(format!(
                "Discord did not confirm archival of thread {thread_id}"
            ));
        }
    }

    let mut result = json!({
        "id": thread_id.to_string(),
        "parent_channel_id": parent_id.to_string(),
        "archived": true,
        "already_archived": already_archived,
    });
    if let Some(err) = owner_error {
        eprintln!("command bot could not remove owner from thread {thread_id}: {err}");
        result["owner_remove_error"] = json!(err.to_string());
    }
    Ok(result)
}

fn status(result: &Result<(), Error>) -> Option<u16> {
    match result {
        Err(Error::Http(err)) => err.status_code().map(|status| status.as_u16()),
        _ => None,
    }
}

fn is_archived(channel: &Value) -> bool {
    channel["thread_metadata"]["archived"].as_bool() == Some(true)
}

use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude as serenity;
use sqlx::PgPool;

use crate::config::decisions::DecisionsConfig;
use crate::db::decision_forums::{self as store, ForumState};
use crate::db::postgres::PooledAdvisoryLock;

#[path = "decision_forums/contract.rs"]
mod contract;
pub use contract::ForumError;
use contract::usable;

#[path = "decision_forums/audience.rs"]
pub mod audience;
#[path = "decision_forums/tags.rs"]
pub mod tags;

const ROOT: &str = "@root";
const LOCK_NAMESPACE: &str = "decision_forum";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedForum {
    pub id: u64,
    pub name: String,
    pub created: bool,
}

fn key(category: Option<serenity::ChannelId>) -> String {
    category.map_or_else(|| ROOT.to_owned(), |id| id.to_string())
}

pub async fn resolve_publication(
    pool: &PgPool,
    http: &serenity::Http,
    config: &DecisionsConfig,
    guild: serenity::GuildId,
    category: Option<serenity::ChannelId>,
    source: serenity::ChannelId,
    allow_wider: bool,
) -> Result<ResolvedForum, ForumError> {
    if category.is_some_and(|id| config.is_quiet(id.get())) {
        let category = category.ok_or(ForumError::Unconfigured)?;
        let forum = if let Some(raw) = config.quiet_forums_by_category.get(&category.to_string()) {
            if config
                .root_forums_by_guild
                .values()
                .any(|root| root.forum_id == *raw)
            {
                return Err(ForumError::OverrideInvalid(raw.clone()));
            }
            verified(http, guild, Some(category), raw).await?
        } else {
            registered_category(pool, http, guild, category).await?
        };
        return register(pool, guild, Some(category), &forum, false).await;
    }
    if let Some(root) = config.root_forums_by_guild.get(&guild.to_string()) {
        if root.audience_digest.is_empty() {
            return Err(ForumError::AudienceUnverified);
        }
        let id = parse_id(&root.forum_id)?;
        let lock =
            PooledAdvisoryLock::acquire(pool, LOCK_NAMESPACE, &format!("{guild}:{ROOT}")).await?;
        let result = async {
            let report = audience::inspect(
                http,
                guild,
                id,
                config,
                Some((source, category, allow_wider)),
            )
            .await?;
            if report.audience_digest != root.audience_digest {
                return Err(ForumError::AudienceUnverified);
            }
            let result = register(pool, guild, None, &report.channel, false).await?;
            store::preserve_publications(pool, guild.get(), &report.forums.0, &report.forums.1)
                .await?;
            Ok(result)
        }
        .await;
        lock.unlock().await?;
        return result;
    }
    let category = category.ok_or(ForumError::Unconfigured)?;
    let forum = registered_category(pool, http, guild, category).await?;
    register(pool, guild, Some(category), &forum, false).await
}

pub async fn verify_destination(
    pool: &PgPool,
    http: &serenity::Http,
    config: &DecisionsConfig,
    guild: serenity::GuildId,
    category: Option<serenity::ChannelId>,
    (source, allow_wider): (serenity::ChannelId, bool),
    (forum, was_quiet, digest): (serenity::ChannelId, bool, Option<&str>),
) -> Result<(), ForumError> {
    let root = config.root_forums_by_guild.get(&guild.to_string());
    if !was_quiet && category.is_some_and(|id| config.is_quiet(id.get())) {
        return Err(ForumError::AudienceUnverified);
    }
    if !was_quiet && let Some(slot) = root {
        if Some(slot.audience_digest.as_str()) != digest
            || digest == Some("")
            || parse_id(&slot.forum_id)? != forum
        {
            return Err(ForumError::AudienceUnverified);
        }
        let report = audience::inspect(
            http,
            guild,
            forum,
            config,
            Some((source, category, allow_wider)),
        )
        .await?;
        if report.audience_digest != slot.audience_digest {
            return Err(ForumError::AudienceUnverified);
        }
        return Ok(());
    }
    if digest.is_some() {
        return Err(ForumError::AudienceUnverified);
    }
    let category = category.ok_or(ForumError::Unconfigured)?;
    let registered = store::load(pool, guild.get(), category.get())
        .await?
        .map(|r| r.state);
    if registered != Some(ForumState::Ready(forum.to_string())) {
        return Err(ForumError::AudienceUnverified);
    }
    if was_quiet {
        return verify_pinned_quiet(http, config, guild, Some(category), forum).await;
    }
    verified(http, guild, Some(category), &forum.to_string()).await?;
    Ok(())
}

async fn verify_pinned_quiet(
    http: &serenity::Http,
    config: &DecisionsConfig,
    guild: serenity::GuildId,
    category: Option<serenity::ChannelId>,
    forum: serenity::ChannelId,
) -> Result<(), ForumError> {
    let category = category.ok_or(ForumError::Unconfigured)?;
    let raw = forum.to_string();
    if config
        .root_forums_by_guild
        .values()
        .any(|root| root.forum_id == raw)
        || config
            .quiet_forums_by_category
            .get(&category.to_string())
            .is_some_and(|current| current != &raw)
    {
        return Err(ForumError::OverrideInvalid(raw));
    }
    verified(http, guild, Some(category), &raw).await?;
    Ok(())
}

async fn registered_category(
    pool: &PgPool,
    http: &serenity::Http,
    guild: serenity::GuildId,
    category: serenity::ChannelId,
) -> Result<serenity::GuildChannel, ForumError> {
    if let Some(row) = store::load(pool, guild.get(), category.get()).await? {
        return match row.state {
            ForumState::Ready(id) => verified(http, guild, Some(category), &id).await,
            _ => Err(ForumError::Unconfigured),
        };
    }
    let prior: std::collections::HashSet<_> =
        store::published_forums(pool).await?.into_iter().collect();
    if prior.is_empty() || !sees_every_channel(http, guild).await? {
        return Err(ForumError::Unconfigured);
    }
    let mut channels = admitted(http.get_channels(guild))
        .await?
        .into_iter()
        .filter(|ch| {
            ch.guild_id == guild
                && ch.parent_id == Some(category)
                && ch.kind == serenity::ChannelType::Forum
                && prior.contains(&ch.id.to_string())
        });
    let forum = channels.next().ok_or(ForumError::Unconfigured)?;
    if channels.next().is_some() {
        return Err(ForumError::Unconfigured);
    }
    usable(&forum, Some(category))?;
    Ok(forum)
}

fn parse_id(raw: &str) -> Result<serenity::ChannelId, ForumError> {
    raw.parse::<std::num::NonZeroU64>()
        .map(Into::into)
        .map_err(|_| ForumError::OverrideInvalid(raw.into()))
}

pub async fn resolve_or_create(
    pool: &PgPool,
    http: &serenity::Http,
    config: &DecisionsConfig,
    guild: serenity::GuildId,
    category: Option<serenity::ChannelId>,
    name: &str,
    topic: Option<&str>,
) -> Result<ResolvedForum, ForumError> {
    if category.is_some_and(|id| !config.is_quiet(id.get())) {
        return Err(ForumError::OrdinaryCategory);
    }
    let key = format!("{guild}:{}", key(category));
    let lock = PooledAdvisoryLock::acquire(pool, LOCK_NAMESPACE, &key).await?;
    let result = resolve_locked(pool, http, config, guild, category, name, topic).await;
    if let Err(error) = lock.unlock().await {
        tracing::warn!(%error, "decision forum lock release failed; the session end frees it");
    }
    result
}

async fn register(
    pool: &PgPool,
    guild: serenity::GuildId,
    category: Option<serenity::ChannelId>,
    forum: &serenity::GuildChannel,
    created: bool,
) -> Result<ResolvedForum, ForumError> {
    store::store_key(
        pool,
        guild.get(),
        &key(category),
        &forum.name,
        &ForumState::Ready(forum.id.to_string()),
    )
    .await?;
    Ok(resolved(forum, created))
}

async fn resolve_locked(
    pool: &PgPool,
    http: &serenity::Http,
    config: &DecisionsConfig,
    guild: serenity::GuildId,
    category: Option<serenity::ChannelId>,
    name: &str,
    topic: Option<&str>,
) -> Result<ResolvedForum, ForumError> {
    let key = key(category);
    let root = config.root_forums_by_guild.get(&guild.to_string());
    let configured = match category {
        None => root.map(|entry| &entry.forum_id),
        Some(_) => config.quiet_forums_by_category.get(&key),
    };
    if let Some(raw) = configured {
        if category.is_some() && root.is_some_and(|entry| entry.forum_id == *raw) {
            return Err(ForumError::OverrideInvalid(raw.clone()));
        }
        let forum = verified(http, guild, category, raw).await?;
        return register(pool, guild, category, &forum, false).await;
    }
    let row = store::load_key(pool, guild.get(), &key).await?;
    let mut pending_name = None;
    if let Some(row) = row {
        match row.state {
            ForumState::Ready(id) => {
                return Ok(resolved(
                    &verified(http, guild, category, &id).await?,
                    false,
                ));
            }
            ForumState::CreateMayHaveSent => pending_name = Some(row.forum_name),
            ForumState::Failed(_) => {}
        }
    }
    let name = pending_name.as_deref().unwrap_or(name);
    if category.is_none() && !sees_every_channel(http, guild).await? {
        return Err(ForumError::InventoryUnavailable);
    }
    let found: Vec<_> = admitted(http.get_channels(guild))
        .await?
        .into_iter()
        .filter(|channel| {
            channel.guild_id == guild
                && channel.kind == serenity::ChannelType::Forum
                && channel.parent_id == category
                && channel.name == name
        })
        .collect();
    match found.as_slice() {
        [forum] => {
            usable(forum, category)?;
            return register(pool, guild, category, forum, false).await;
        }
        [] => {}
        many => return Err(ForumError::Ambiguous(many.len(), name.to_string())),
    }
    if pending_name.is_some() {
        return Err(ForumError::CreateUnknown);
    }
    if category.is_some() && !sees_every_channel(http, guild).await? {
        return Err(ForumError::InventoryUnavailable);
    }
    store::store_key(
        pool,
        guild.get(),
        &key,
        name,
        &ForumState::CreateMayHaveSent,
    )
    .await?;
    let mut builder =
        serenity::builder::CreateChannel::new(name).kind(serenity::ChannelType::Forum);
    builder = match category {
        Some(category) => builder.category(category),
        None => builder
            .position(0)
            .permissions([serenity::PermissionOverwrite {
                kind: serenity::PermissionOverwriteType::Role(serenity::RoleId::new(guild.get())),
                deny: serenity::Permissions::VIEW_CHANNEL,
                allow: serenity::Permissions::empty(),
            }]),
    };
    if let Some(topic) = topic {
        builder = builder.topic(topic);
    }
    match admitted(guild.create_channel(http, builder)).await {
        Ok(forum) => {
            if forum.guild_id != guild
                || forum.parent_id != category
                || forum.kind != serenity::ChannelType::Forum
            {
                return Err(ForumError::CreateUnknown);
            }
            usable(&forum, category)?;
            register(pool, guild, category, &forum, true).await
        }
        Err(error) if matches!(status(&error), Some(400 | 401 | 403)) => {
            let reason = error.to_string();
            store::store_key(
                pool,
                guild.get(),
                &key,
                name,
                &ForumState::Failed(reason.clone()),
            )
            .await?;
            Err(ForumError::CreateRejected(reason))
        }
        Err(error) => {
            tracing::warn!(%error,"decision forum create result unknown; it will not be re-sent");
            Err(ForumError::CreateUnknown)
        }
    }
}

async fn verified(
    http: &serenity::Http,
    guild: serenity::GuildId,
    category: Option<serenity::ChannelId>,
    raw: &str,
) -> Result<serenity::GuildChannel, ForumError> {
    let id = parse_id(raw)?;
    match admitted(http.get_channel(id)).await {
        Ok(serenity::Channel::Guild(channel))
            if channel.id == id
                && channel.guild_id == guild
                && channel.kind == serenity::ChannelType::Forum
                && channel.parent_id == category =>
        {
            usable(&channel, category)?;
            Ok(channel)
        }
        Err(error) if status(&error) != Some(404) => Err(error.into()),
        _ => Err(ForumError::OverrideInvalid(raw.into())),
    }
}

async fn sees_every_channel(
    http: &serenity::Http,
    guild: serenity::GuildId,
) -> Result<bool, serenity::Error> {
    let me = admitted(http.get_current_user()).await?.id;
    let member = admitted(http.get_member(guild, me)).await?;
    let everyone = serenity::RoleId::new(guild.get());
    Ok(admitted(http.get_guild_roles(guild))
        .await?
        .iter()
        .any(|role| {
            (role.id == everyone || member.roles.contains(&role.id))
                && role.permissions.administrator()
        }))
}

pub(super) fn status(error: &serenity::Error) -> Option<u16> {
    match error {
        serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response)) => {
            Some(response.status_code.as_u16())
        }
        _ => None,
    }
}

fn resolved(forum: &serenity::GuildChannel, created: bool) -> ResolvedForum {
    ResolvedForum {
        id: forum.id.get(),
        name: forum.name.clone(),
        created,
    }
}

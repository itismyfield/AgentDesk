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
) -> Result<ResolvedForum, ForumError> {
    let destination = category.filter(|id| config.is_quiet(id.get()));
    resolve_or_create(pool, http, config, guild, destination, "decision", None).await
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
    preserve: Option<&[serenity::GuildChannel]>,
) -> Result<ResolvedForum, ForumError> {
    let (ids, names): (Vec<_>, Vec<_>) = preserve
        .into_iter()
        .flatten()
        .filter(|c| c.guild_id == guild && c.kind == serenity::ChannelType::Forum)
        .map(|c| (c.id.to_string(), c.name.clone()))
        .unzip();
    store::store_key_preserving(
        pool,
        guild.get(),
        &key(category),
        &forum.name,
        &ForumState::Ready(forum.id.to_string()),
        (&ids, &names),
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
    let configured = match category {
        None => config.root_forums_by_guild.get(&guild.to_string()),
        Some(_) => config.quiet_forums_by_category.get(&key),
    };
    if let Some(raw) = configured {
        let overlaps = match category {
            None => config.quiet_forums_by_category.values().any(|id| id == raw),
            Some(_) => config.root_forums_by_guild.values().any(|id| id == raw),
        };
        if overlaps {
            return Err(ForumError::OverrideInvalid(raw.clone()));
        }
        let forum = verified(http, guild, category, raw).await?;
        let preserve = if category.is_none()
            && store::load_key(pool, guild.get(), &key)
                .await?
                .is_none_or(|row| row.state != ForumState::Ready(forum.id.to_string()))
        {
            Some(admitted(http.get_channels(guild)).await?)
        } else {
            None
        };
        return register(pool, guild, category, &forum, false, preserve.as_deref()).await;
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
    let channels = admitted(http.get_channels(guild)).await?;
    let found: Vec<_> = channels
        .iter()
        .filter(|channel| {
            channel.guild_id == guild
                && channel.kind == serenity::ChannelType::Forum
                && channel.parent_id == category
                && channel.name == name
        })
        .collect();
    let preserve = category.is_none().then_some(channels.as_slice());
    match found.as_slice() {
        [forum] => {
            usable(forum)?;
            return register(pool, guild, category, forum, false, preserve).await;
        }
        [] => {}
        many => return Err(ForumError::Ambiguous(many.len(), name.to_string())),
    }
    if pending_name.is_some() {
        return Err(ForumError::CreateUnknown);
    }
    if !sees_every_channel(http, guild).await? {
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
            usable(&forum)?;
            register(pool, guild, category, &forum, true, preserve).await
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
            usable(&channel)?;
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

pub fn status(error: &serenity::Error) -> Option<u16> {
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

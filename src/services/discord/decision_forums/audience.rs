use super::contract::{ForumError, usable};
use crate::config::decisions::DecisionsConfig;
use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude as serenity;
use serenity::{
    ChannelId, ChannelType, GuildChannel, GuildId, Http, Member, PartialGuild, Permissions, RoleId,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(serde::Serialize)]
pub struct Difference {
    pub channel: u64,
    pub category: Option<u64>,
    pub gained_viewers: usize,
    pub lost_readers: usize,
    pub lost_writers: usize,
}

#[derive(serde::Serialize)]
pub struct Report {
    pub audience_digest: String,
    pub sources: Vec<Difference>,
    #[serde(skip)]
    pub(super) channel: GuildChannel,
    #[serde(skip)]
    pub(super) forums: (Vec<String>, Vec<String>),
}

fn access(guild: &PartialGuild, channel: &GuildChannel, member: &Member) -> u8 {
    let p = guild.user_permissions_in(channel, member);
    u8::from(p.view_channel())
        | (u8::from(p.contains(Permissions::VIEW_CHANNEL | Permissions::READ_MESSAGE_HISTORY)) << 1)
        | (u8::from(p.contains(Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES_IN_THREADS))
            << 2)
}

async fn members(http: &Http, guild: &PartialGuild) -> Result<BTreeMap<u64, Member>, ForumError> {
    let mut result = BTreeMap::new();
    let mut after = None;
    loop {
        let page = admitted(http.get_guild_members(guild.id, Some(1000), after)).await?;
        let size = page.len();
        for member in page {
            let id = member.user.id.get();
            if after.is_some_and(|last| id <= last)
                || member.guild_id != guild.id
                || !member
                    .roles
                    .iter()
                    .all(|role| guild.roles.contains_key(role))
                || result.insert(id, member).is_some()
            {
                return Err(ForumError::AudienceUnverified);
            }
        }
        if size < 1000 {
            break;
        }
        after = result.last_key_value().map(|(id, _)| *id);
    }
    if !result.contains_key(&guild.owner_id.get()) {
        return Err(ForumError::AudienceUnverified);
    }
    Ok(result)
}

fn routable(kind: ChannelType) -> bool {
    matches!(
        kind,
        ChannelType::Text
            | ChannelType::News
            | ChannelType::Category
            | ChannelType::Forum
            | ChannelType::Unknown(16)
            | ChannelType::Voice
            | ChannelType::Stage
    )
}

pub async fn inspect(
    http: &Http,
    guild_id: GuildId,
    root_id: ChannelId,
    config: &DecisionsConfig,
    source: Option<(ChannelId, Option<ChannelId>, bool)>,
) -> Result<Report, ForumError> {
    let guild = admitted(http.get_guild(guild_id)).await?;
    let me = admitted(http.get_current_user()).await?.id;
    let identity = admitted(http.get_member(guild_id, me)).await?;
    if guild.id != guild_id
        || identity.user.id != me
        || identity.guild_id != guild_id
        || !guild.roles.contains_key(&RoleId::new(guild_id.get()))
        || !guild.member_permissions(&identity).administrator()
    {
        return Err(ForumError::InventoryUnavailable);
    }
    let inventory = admitted(http.get_channels(guild_id)).await?;
    let mut channels = BTreeMap::new();
    for chan in inventory {
        if chan.guild_id != guild_id || channels.insert(chan.id, chan).is_some() {
            return Err(ForumError::AudienceUnverified);
        }
    }
    if channels
        .values()
        .any(|c| c.parent_id.is_some_and(|id| !channels.contains_key(&id)))
    {
        return Err(ForumError::InventoryUnavailable);
    }
    let root = channels
        .get(&root_id)
        .ok_or(ForumError::AudienceUnverified)?;
    if root.kind != ChannelType::Forum
        || root.parent_id.is_some()
        || config
            .quiet_forums_by_category
            .values()
            .any(|id| id == &root_id.to_string())
    {
        return Err(ForumError::AudienceUnverified);
    }
    usable(root, None)?;
    let users = members(http, &guild).await?;
    if !users.contains_key(&me.get()) {
        return Err(ForumError::AudienceUnverified);
    }
    let mut digest = blake3::Hasher::new();
    digest.update(b"decision-forum/audience/v1");
    for id in [guild_id.get(), root_id.get()] {
        digest.update(&id.to_be_bytes());
    }
    let root_users: Vec<_> = users
        .values()
        .map(|member| access(&guild, root, member))
        .collect();
    for (id, value) in users.keys().zip(&root_users) {
        digest.update(&id.to_be_bytes());
        digest.update(&[*value]);
    }
    let mut sources = Vec::new();
    let mut safe_channels = BTreeSet::new();
    for (&id, channel) in &channels {
        let category = channel.parent_id;
        if id == root_id
            || !routable(channel.kind)
            || category.is_some_and(|id| config.is_quiet(id.get()))
            || config.is_quiet(id.get())
        {
            continue;
        }
        digest.update(&id.get().to_be_bytes());
        digest.update(&category.map_or(0, ChannelId::get).to_be_bytes());
        digest.update(&[channel.kind.into()]);
        let mut delta = Difference {
            channel: id.get(),
            category: category.map(ChannelId::get),
            gained_viewers: 0,
            lost_readers: 0,
            lost_writers: 0,
        };
        for (member, &to) in users.values().zip(&root_users) {
            let from = access(&guild, channel, member);
            delta.gained_viewers += usize::from(to & !from & 3 != 0);
            delta.lost_readers += usize::from(from & !to & 3 != 0);
            delta.lost_writers += usize::from(from & !to & 4 != 0);
            digest.update(&[from]);
        }
        if delta.gained_viewers == 0 {
            safe_channels.insert(id);
        }
        sources.push(delta);
    }
    if let Some((source, expected, allow_wider)) = source {
        let fetch = admitted(http.get_channel(source)).await?;
        let Some(channel) = fetch.guild() else {
            return Err(ForumError::AudienceUnverified);
        };
        if channel.guild_id != guild_id || channel.id != source {
            return Err(ForumError::AudienceUnverified);
        }
        let thread = matches!(
            channel.kind,
            ChannelType::NewsThread | ChannelType::PublicThread | ChannelType::PrivateThread
        );
        let base = if thread {
            channel.parent_id.and_then(|id| channels.get(&id))
        } else {
            channels.get(&source)
        }
        .ok_or(ForumError::AudienceUnverified)?;
        if !sources.iter().any(|s| s.channel == base.id.get()) || base.parent_id != expected {
            return Err(ForumError::AudienceUnverified);
        }
        if !allow_wider
            && (!safe_channels.contains(&base.id)
                || sources.iter().any(|s| {
                    s.category == expected.map(ChannelId::get)
                        && s.gained_viewers > 0
                        && channels
                            .get(&ChannelId::new(s.channel))
                            .is_some_and(|c| c.kind == ChannelType::Forum)
                }))
        {
            return Err(ForumError::AudienceUnverified);
        }
        if channel.kind == ChannelType::PrivateThread {
            if channel.thread_metadata.as_ref().is_none_or(|m| m.locked)
                || !safe_channels.contains(&base.id)
            {
                return Err(ForumError::AudienceUnverified);
            }
            let mut participants = BTreeSet::new();
            for m in admitted(http.get_channel_thread_members(source)).await? {
                if m.id != source || !users.contains_key(&m.user_id.get()) {
                    return Err(ForumError::AudienceUnverified);
                }
                participants.insert(m.user_id);
            }
            for (member, &to) in users.values().zip(&root_users) {
                if to & 1 != 0
                    && !participants.contains(&member.user.id)
                    && !guild.user_permissions_in(base, member).manage_threads()
                {
                    return Err(ForumError::AudienceUnverified);
                }
            }
        }
    }
    let forums = channels
        .values()
        .filter(|c| c.kind == ChannelType::Forum)
        .map(|c| (c.id.to_string(), c.name.clone()))
        .unzip();
    Ok(Report {
        forums,
        audience_digest: digest.finalize().to_hex().to_string(),
        sources,
        channel: root.clone(),
    })
}

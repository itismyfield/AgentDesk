use crate::services::chat::http::ArchivedPublicPage;
use adk_runtime::services::discord_http::rest_admission::admitted;
use poise::serenity_prelude::{
    self as serenity, ChannelId, Error, Http, UserId,
    http::{LightMethod, Request, Route},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ParentMode {
    Text,
    News,
    Forum,
    Media,
}

impl ParentMode {
    fn from_channel_type(kind: serenity::ChannelType) -> Result<Self, String> {
        match kind {
            serenity::ChannelType::Text => Ok(Self::Text),
            serenity::ChannelType::News => Ok(Self::News),
            serenity::ChannelType::Forum => Ok(Self::Forum),
            serenity::ChannelType::Unknown(16) => Ok(Self::Media),
            other => Err(format!(
                "unsupported parent channel type {} ({}); expected text, news, forum, or media",
                u8::from(other),
                other.name()
            )),
        }
    }

    fn supports_tags(self) -> bool {
        matches!(self, Self::Forum | Self::Media)
    }
}

#[derive(Debug)]
struct ParentInfo {
    guild_id: serenity::GuildId,
    mode: ParentMode,
    flags: serenity::ChannelFlags,
    available_tag_ids: HashSet<u64>,
}

fn normalized_name(name: &str) -> String {
    name.trim().nfkc().collect()
}

fn parse_archive_duration(minutes: u16) -> Result<serenity::AutoArchiveDuration, String> {
    match minutes {
        60 => Ok(serenity::AutoArchiveDuration::OneHour),
        1440 => Ok(serenity::AutoArchiveDuration::OneDay),
        4320 => Ok(serenity::AutoArchiveDuration::ThreeDays),
        10080 => Ok(serenity::AutoArchiveDuration::OneWeek),
        other => Err(format!(
            "auto_archive_minutes must be 60, 1440, 4320, or 10080; got {other}"
        )),
    }
}

fn result_json(
    id: serenity::ChannelId,
    name: &str,
    parent_id: serenity::ChannelId,
    created: bool,
) -> Value {
    json!({
        "id": id.get().to_string(),
        "name": name,
        "kind": "thread",
        "parent_channel_id": parent_id.get().to_string(),
        "created": created,
    })
}

fn json_snowflake(value: &Value, field: &str) -> Result<u64, String> {
    let raw = value
        .get(field)
        .ok_or_else(|| format!("Discord parent channel response omitted {field}"))?;
    raw.as_str()
        .map(str::parse::<u64>)
        .transpose()
        .map_err(|err| format!("invalid {field} in Discord parent channel response: {err}"))?
        .or_else(|| raw.as_u64())
        .ok_or_else(|| format!("invalid {field} in Discord parent channel response"))
}

fn parent_flags(value: &Value) -> Result<serenity::ChannelFlags, String> {
    match value.get("flags") {
        None | Some(Value::Null) => Ok(serenity::ChannelFlags::empty()),
        Some(raw) => raw
            .as_u64()
            .map(serenity::ChannelFlags::from_bits_retain)
            .ok_or_else(|| "invalid flags in Discord parent channel response".to_string()),
    }
}

fn parent_available_tag_ids(value: &Value) -> Result<HashSet<u64>, String> {
    let Some(raw_tags) = value.get("available_tags") else {
        return Ok(HashSet::new());
    };
    let tags = raw_tags.as_array().ok_or_else(|| {
        "invalid available_tags in Discord parent channel response; creation was not attempted"
            .to_string()
    })?;
    tags.iter().map(|tag| json_snowflake(tag, "id")).collect()
}

async fn resolve_parent(
    http: &serenity::Http,
    parent_id: serenity::ChannelId,
) -> Result<ParentInfo, String> {
    let request = serenity::http::Request::new(
        serenity::http::Route::Channel {
            channel_id: parent_id,
        },
        serenity::http::LightMethod::Get,
    );
    let response = admitted("read", http.request(request))
        .await
        .map_err(|err| format!("resolve parent channel {parent_id}: {err}"))?;
    let value = response
        .json::<Value>()
        .await
        .map_err(|err| format!("decode parent channel {parent_id}: {err}"))?;
    let guild_id = serenity::GuildId::new(json_snowflake(&value, "guild_id")?);
    let raw_kind = value
        .get("type")
        .and_then(Value::as_u64)
        .and_then(|kind| u8::try_from(kind).ok())
        .ok_or_else(|| "invalid type in Discord parent channel response".to_string())?;
    Ok(ParentInfo {
        guild_id,
        mode: ParentMode::from_channel_type(serenity::ChannelType::from(raw_kind))?,
        flags: parent_flags(&value)?,
        available_tag_ids: parent_available_tag_ids(&value)?,
    })
}

fn validated_tags(info: &ParentInfo, requested: &[u64]) -> Result<Vec<u64>, String> {
    if !info.mode.supports_tags() && !requested.is_empty() {
        return Err(
            "--tag-id is only valid for forum or media parent channels; creation was not attempted"
                .into(),
        );
    }

    let mut seen = HashSet::new();
    let mut applied = Vec::new();
    for tag_id in requested {
        if !info.available_tag_ids.contains(tag_id) {
            return Err(format!(
                "tag id {tag_id} is not available on the parent channel; creation was not attempted"
            ));
        }
        if seen.insert(*tag_id) {
            applied.push(*tag_id);
        }
    }
    if info.flags.contains(serenity::ChannelFlags::REQUIRE_TAG) && applied.is_empty() {
        return Err(
            "parent channel requires at least one available --tag-id; creation was not attempted"
                .into(),
        );
    }
    Ok(applied)
}

fn same_thread_key(
    thread: &serenity::GuildChannel,
    parent_id: serenity::ChannelId,
    name: &str,
) -> bool {
    thread.parent_id == Some(parent_id) && normalized_name(&thread.name) == name
}

async fn archived_public_page(
    http: &serenity::Http,
    parent_id: serenity::ChannelId,
    before: Option<&str>,
) -> Result<ArchivedPublicPage, String> {
    let mut params = vec![("limit", "100".to_string())];
    if let Some(before) = before {
        params.push(("before", before.to_string()));
    }
    let request = serenity::http::Request::new(
        serenity::http::Route::ChannelArchivedPublicThreads {
            channel_id: parent_id,
        },
        serenity::http::LightMethod::Get,
    )
    .params(Some(params));
    let response = admitted("read", http.request(request))
        .await
        .map_err(|err| {
            format!(
                "list archived public threads under {parent_id}: {err}; creation was not attempted"
            )
        })?;
    response.json::<ArchivedPublicPage>().await.map_err(|err| {
        format!(
            "decode archived public threads under {parent_id}: {err}; creation was not attempted"
        )
    })
}

async fn find_existing_thread(
    http: &serenity::Http,
    guild_id: serenity::GuildId,
    parent_id: serenity::ChannelId,
    name: &str,
) -> Result<Option<serenity::GuildChannel>, String> {
    let active = admitted("read", guild_id.get_active_threads(http))
        .await
        .map_err(|err| {
            format!("list active threads in guild {guild_id}: {err}; creation was not attempted")
        })?;
    if let Some(thread) = active
        .threads
        .into_iter()
        .find(|thread| same_thread_key(thread, parent_id, name))
    {
        return Ok(Some(thread));
    }

    let mut before = None::<String>;
    let mut previous_cursor = None::<serenity::Timestamp>;
    let mut seen_cursors = HashSet::new();
    loop {
        let page = archived_public_page(http, parent_id, before.as_deref()).await?;
        if let Some(thread) = page
            .threads
            .iter()
            .find(|thread| same_thread_key(thread, parent_id, name))
        {
            return Ok(Some(thread.clone()));
        }
        if !page.has_more {
            return Ok(None);
        }
        let next = page
            .threads
            .last()
            .and_then(|thread| thread.thread_metadata)
            .and_then(|metadata| metadata.archive_timestamp)
            .ok_or_else(|| {
                format!(
                    "archived thread page under {parent_id} has_more but no archive cursor; creation was not attempted"
                )
            })?;
        let next_string = next.to_string();
        if previous_cursor.is_some_and(|previous| next >= previous) {
            return Err(format!(
                "archived thread pagination under {parent_id} did not strictly progress before {next_string}; creation was not attempted"
            ));
        }
        if !seen_cursors.insert(next_string.clone()) {
            return Err(format!(
                "archived thread pagination under {parent_id} repeated cursor {next_string}; creation was not attempted"
            ));
        }
        previous_cursor = Some(next);
        before = Some(next_string);
    }
}

async fn create_forum_post(
    http: &serenity::Http,
    parent_id: serenity::ChannelId,
    name: &str,
    starter: &str,
    applied_tags: &[u64],
    auto_archive_minutes: u16,
) -> Result<serenity::GuildChannel, String> {
    let flags = crate::services::chat::http::link_preview_flags(Some(
        crate::services::chat::ids::channel_id(parent_id),
    ));
    let body = serde_json::to_vec(&json!({
        "name": name,
        "auto_archive_duration": auto_archive_minutes,
        "message": crate::services::chat::http::relay_message_payload(starter, flags),
        "applied_tags": applied_tags.iter().map(u64::to_string).collect::<Vec<_>>(),
    }))
    .map_err(|err| format!("serialize forum post {name:?}: {err}"))?;
    let request = serenity::http::Request::new(
        serenity::http::Route::ChannelForumPosts {
            channel_id: parent_id,
        },
        serenity::http::LightMethod::Post,
    )
    .body(Some(body));
    let response = admitted("thread", http.request(request))
        .await
        .map_err(|err| format!("create forum/media post {name:?} under {parent_id}: {err}"))?;
    response
        .json::<serenity::GuildChannel>()
        .await
        .map_err(|err| format!("decode created forum/media post {name:?}: {err}"))
}

pub async fn create<L>(
    http: &serenity::Http,
    parent_channel_id: &str,
    name: &str,
    message: Option<&str>,
    tag_ids: &[u64],
    auto_archive_minutes: u16,
    acquire: impl AsyncFnOnce(crate::domain::ids::ChannelId, String) -> Result<L, String>,
) -> Result<Value, String> {
    let parent_id = parent_channel_id
        .parse::<u64>()
        .map(serenity::ChannelId::new)
        .map_err(|err| format!("invalid parent channel id {parent_channel_id:?}: {err}"))?;
    let archive = parse_archive_duration(auto_archive_minutes)?;
    let request_name = name.trim();
    if request_name.is_empty() {
        return Err("thread name must not be empty".into());
    }
    let normalized = normalized_name(request_name);
    let starter = message.filter(|message| !message.trim().is_empty());

    let _lock = acquire(
        crate::services::chat::ids::channel_id(parent_id),
        normalized.clone(),
    )
    .await?;
    let parent = resolve_parent(http, parent_id).await?;
    if let Some(thread) =
        find_existing_thread(http, parent.guild_id, parent_id, &normalized).await?
    {
        return Ok(result_json(thread.id, &thread.name, parent_id, false));
    }

    let thread = match parent.mode {
        ParentMode::Text | ParentMode::News => {
            validated_tags(&parent, tag_ids)?;
            let kind = if parent.mode == ParentMode::Text {
                serenity::ChannelType::PublicThread
            } else {
                serenity::ChannelType::NewsThread
            };
            let builder = serenity::CreateThread::new(request_name)
                .kind(kind)
                .auto_archive_duration(archive);
            admitted("thread", parent_id.create_thread(http, builder))
                .await
                .map_err(|err| format!("create thread {request_name:?} under {parent_id}: {err}"))?
        }
        ParentMode::Forum | ParentMode::Media => {
            let kind = if parent.mode == ParentMode::Forum {
                "forum"
            } else {
                "media"
            };
            let starter = starter.ok_or_else(|| format!(
                "{kind} parent channel {parent_id} requires a non-empty starter message; pass --message <TEXT> (or --starter-message <TEXT>)"
            ))?;
            let applied_tags = validated_tags(&parent, tag_ids)?;
            create_forum_post(
                http,
                parent_id,
                request_name,
                starter,
                &applied_tags,
                auto_archive_minutes,
            )
            .await?
        }
    };

    Ok(result_json(thread.id, &thread.name, parent_id, true))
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
    let channel: Value = admitted("read", http.fire(Request::new(route, LightMethod::Get)))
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
        admitted(
            "thread",
            http.fire::<Value>(Request::new(route, LightMethod::Patch).body(Some(body))),
        )
    };
    let mut needs_archive = !already_archived;
    let mut owner_error = None;
    if let Some(user) = owner {
        let remove = || admitted("thread", http.remove_thread_channel_member(thread_id, user));
        let mut removal = remove().await;
        if already_archived && status(&removal) == Some(400) {
            removal = patch_archived(false).await.map(drop);
            needs_archive = !matches!(status(&removal), Some(400..=499));
            if removal.is_ok() {
                removal = remove().await;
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

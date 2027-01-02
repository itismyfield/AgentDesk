use std::{
    collections::HashSet,
    path::{Component, Path},
    time::Duration,
};

use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude::{
    ChannelFlags, ChannelId, Http,
    http::{LightMethod, Request, Route},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use unicode_normalization::UnicodeNormalization;

use super::contract::ForumError;
use crate::{config::Config, utils::format::expand_tilde_string};

pub fn channel_workspace<'a>(
    config: &'a Config,
    channel_id: &str,
    parent_id: Option<&str>,
    node: &str,
) -> Option<&'a str> {
    let channels = [Some(channel_id), parent_id];
    let mapping = &config.discord.decisions.workspace_by_channel;
    if let Some(id) = channels
        .into_iter()
        .flatten()
        .find_map(|channel| mapping.get(channel))
    {
        return config.workspaces.contains_key(id).then_some(id.as_str());
    }
    if node.is_empty() {
        return None;
    }
    for channel_id in channels.into_iter().flatten() {
        let mut matches = config
            .agents
            .iter()
            .flat_map(|agent| agent.channels.iter())
            .filter(|(_, channel)| channel.channel_id().as_deref() == Some(channel_id));
        let Some((_, channel)) = matches.next() else {
            continue;
        };
        if matches.next().is_some() {
            return None;
        }
        let path = expand_tilde_string(&channel.workspace()?);
        let path = Path::new(&path);
        if !safe_path(path) {
            return None;
        }
        let mut roots = config.workspaces.iter().filter(|(_, workspace)| {
            workspace.worktree_dirs.get(node).is_some_and(|root| {
                let root = expand_tilde_string(root);
                let root = Path::new(&root);
                safe_path(root) && path.starts_with(root)
            })
        });
        let (id, _) = roots.next()?;
        return roots.next().is_none().then_some(id.as_str());
    }
    None
}

fn safe_path(path: &Path) -> bool {
    path.is_absolute()
        && path.parent().is_some()
        && !path
            .components()
            .any(|component| component == Component::ParentDir)
}

fn normalized(name: &str) -> String {
    name.nfkc()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn tag_name(config: &Config, workspace_id: &str) -> Option<String> {
    let names: Vec<_> = config
        .workspaces
        .iter()
        .map(|(id, workspace)| (id.as_str(), normalized(&workspace.name)))
        .collect();
    let candidate = |id: &str, name: &str| {
        if name.is_empty() || name.chars().any(char::is_control) {
            return None;
        }
        if name.encode_utf16().count() <= 20
            && names.iter().filter(|(_, other)| other == name).count() == 1
        {
            return Some(name.to_owned());
        }
        let digest = blake3::hash(id.as_bytes()).to_hex();
        let mut prefix = String::new();
        for ch in name.chars() {
            if prefix.encode_utf16().count() + ch.len_utf16() > 11 {
                break;
            }
            prefix.push(ch);
        }
        Some(format!("{}-{}", prefix.trim_end(), &digest[..8]))
    };
    let name = candidate(
        workspace_id,
        &names.iter().find(|(id, _)| *id == workspace_id)?.1,
    )?;
    names
        .iter()
        .all(|(id, other)| *id == workspace_id || candidate(id, other).as_ref() != Some(&name))
        .then_some(name)
}

fn requires_tag(value: &Value) -> bool {
    value["flags"].as_u64().is_some_and(|flags| {
        ChannelFlags::from_bits_retain(flags).contains(ChannelFlags::REQUIRE_TAG)
    })
}

fn available_tags(value: &Value) -> Option<&Vec<Value>> {
    let tags = value["available_tags"].as_array()?;
    let mut ids = HashSet::new();
    (value["type"].as_u64() == Some(15)
        && tags.len() <= 20
        && tags.iter().all(|tag| {
            tag["id"]
                .as_str()
                .and_then(|id| id.parse::<u64>().ok())
                .is_some_and(|id| id != 0 && ids.insert(id))
                && tag["name"].is_string()
                && tag["moderated"].is_boolean()
        }))
    .then_some(tags)
}

fn existing(tags: &[Value], name: &str) -> Option<u64> {
    let mut found = tags.iter().filter(|tag| tag["name"].as_str() == Some(name));
    let tag = found.next()?;
    if found.next().is_some() || tag["moderated"].as_bool() != Some(false) {
        return None;
    }
    tag["id"].as_str()?.parse().ok()
}

async fn channel(http: &Http, forum: ChannelId) -> Result<Value, poise::serenity_prelude::Error> {
    admitted(http.fire(Request::new(
        Route::Channel { channel_id: forum },
        LightMethod::Get,
    )))
    .await
}

async fn update(
    http: &Http,
    forum: ChannelId,
    name: &str,
    original: &[Value],
) -> Result<Option<u64>, ForumError> {
    if original.len() >= 20
        || original
            .iter()
            .any(|tag| tag["name"].as_str() == Some(name))
    {
        return Ok(None);
    }
    let mut tags = original.to_vec();
    tags.push(json!({"name": name, "moderated": false}));
    let body = json!({"available_tags": tags}).to_string().into_bytes();
    let _: Value = admitted(http.fire(
        Request::new(Route::Channel { channel_id: forum }, LightMethod::Patch).body(Some(body)),
    ))
    .await?;
    let result = channel(http, forum).await?;
    if requires_tag(&result) {
        return Err(ForumError::RequiresTag);
    }
    let Some(tags) = available_tags(&result) else {
        return Ok(None);
    };
    if tags.len() != original.len() + 1 || tags.get(..original.len()) != Some(original) {
        return Ok(None);
    }
    Ok(existing(tags, name))
}

pub async fn prepare(
    pool: &PgPool,
    http: &Http,
    forum: ChannelId,
    config: &Config,
    workspace_id: Option<&str>,
) -> Result<Option<u64>, ForumError> {
    let work = prepare_locked(
        pool,
        http,
        forum,
        workspace_id.and_then(|id| tag_name(config, id)),
    );
    match tokio::time::timeout(Duration::from_secs(15), work).await {
        Ok(Ok(tag)) => Ok(tag),
        Ok(Err(ForumError::RequiresTag)) => Err(ForumError::RequiresTag),
        _ => {
            tracing::warn!("decision forum tag unavailable");
            Ok(None)
        }
    }
}

async fn prepare_locked(
    pool: &PgPool,
    http: &Http,
    forum: ChannelId,
    name: Option<String>,
) -> Result<Option<u64>, ForumError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout = '5s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('decision_forum_tags'), hashtext($1))")
        .bind(forum.to_string())
        .execute(&mut *tx)
        .await?;
    let value = channel(http, forum).await?;
    if requires_tag(&value) {
        return Err(ForumError::RequiresTag);
    }
    let result = match (name.as_deref(), available_tags(&value)) {
        (Some(name), Some(tags)) => match existing(tags, name) {
            Some(id) => Some(id),
            None => update(http, forum, name, tags).await?,
        },
        _ => None,
    };
    tx.commit().await?;
    if result.is_none() && name.is_some() {
        tracing::warn!("decision forum tag unavailable");
    }
    Ok(result)
}

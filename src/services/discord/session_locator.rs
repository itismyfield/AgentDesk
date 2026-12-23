use sqlx::PgPool;
use std::time::Instant;

use super::{SharedData, adk_session, session_identity::SessionIdentity};
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, resolve_session_row_pg,
};
use crate::services::provider::ProviderKind;

fn identity<'a>(hash: &'a str, channel: &'a str) -> CanonicalSessionIdentity<'a> {
    CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: hash,
        channel_id: channel,
    }
}

pub async fn current_row(
    pool: &PgPool,
    hash: &str,
    provider: &ProviderKind,
    channel: u64,
) -> Result<Option<(i64, String)>, String> {
    current_row_typed(pool, hash, provider, channel)
        .await
        .map_err(|error| format!("session locator: {error:?}"))
}

pub(super) async fn current_row_typed(
    pool: &PgPool,
    hash: &str,
    provider: &ProviderKind,
    channel: u64,
) -> Result<
    Option<(i64, String)>,
    crate::db::dispatched_session_canonical_identity::HookSessionUpsertError,
> {
    resolve_session_row_pg(
        pool,
        None,
        Some(provider.as_str()),
        Some(identity(hash, &channel.to_string())),
    )
    .await
}

/// A durable ordinary identity can vouch for its current key and its own promoted aliases.
#[cfg(unix)]
pub(super) async fn owns_completion_key(
    pool: &PgPool,
    hash: &str,
    provider: &ProviderKind,
    channel: u64,
    key: &str,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT session_key = $4 OR EXISTS (
             SELECT 1 FROM session_key_aliases
             WHERE session_id = sessions.id AND session_key = $4
         )
         FROM sessions WHERE identity_kind = 'discord_channel'
             AND provider = $1 AND discord_token_hash = $2 AND channel_id = $3",
    )
    .bind(provider.as_str())
    .bind(hash)
    .bind(channel.to_string())
    .bind(key)
    .fetch_optional(pool)
    .await
}

/// Both wire formats refer to the one stored actual name; all read evidence must converge.
pub async fn candidates(
    pool: Option<&PgPool>,
    hash: &str,
    provider: &ProviderKind,
    name: &str,
    channel: Option<u64>,
) -> Result<[String; 2], String> {
    let raw = adk_session::build_session_key_candidates(hash, provider, name);
    let channel = channel
        .or_else(|| crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(name));
    let Some(pool) = pool else {
        return Ok(raw);
    };
    candidates_pg(pool, hash, provider, raw, channel).await
}

pub(super) fn matches_namespace(
    owner: &SessionIdentity,
    hash: &str,
    provider: &ProviderKind,
) -> bool {
    !owner.namespaced
        || (owner.provider_from_key.as_deref() == Some(provider.as_str())
            && owner.token_hash.as_deref() == Some(hash))
}

pub async fn can_restore(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    key: &str,
) -> bool {
    let hash = shared.token_hash.as_str();
    let owned = |key: &str| {
        SessionIdentity::parse(key).is_some_and(|id| matches_namespace(&id, hash, provider))
    };
    if !owned(key) {
        return false;
    }
    let Some(pool) = shared.pg_pool.as_ref() else {
        return true;
    };
    let alternate = adk_session::legacy_session_key_from_namespaced(key)
        .unwrap_or_else(|| format!("{}/{hash}/{key}", provider.as_str()));
    let raw = [key.to_owned(), alternate];
    candidates_pg(pool, hash, provider, raw, Some(channel))
        .await
        .is_ok_and(|[primary, _]| owned(&primary))
}

pub(super) async fn before_deadline<T>(
    deadline: Option<Instant>,
    operation: impl Future<Output = T>,
) -> Option<T> {
    let Some(limit) = deadline else {
        return Some(operation.await);
    };
    if Instant::now() >= limit {
        return None;
    }
    let result = tokio::time::timeout_at(limit.into(), operation)
        .await
        .ok()?;
    (Instant::now() < limit).then_some(result)
}

pub(super) async fn candidates_pg(
    pool: &PgPool,
    hash: &str,
    provider: &ProviderKind,
    raw: [String; 2],
    channel: Option<u64>,
) -> Result<[String; 2], String> {
    let channel = channel.map(|id| id.to_string());
    let canonical = channel.as_deref().map(|channel| identity(hash, channel));
    let mut found = None;
    for key in &raw {
        if let Some(row) =
            resolve_session_row_pg(pool, Some(key), Some(provider.as_str()), canonical)
                .await
                .map_err(|error| format!("session locator: {error:?}"))?
        {
            if found
                .as_ref()
                .is_some_and(|existing: &(i64, String)| existing != &row)
            {
                return Err("session locator evidence diverged".into());
            }
            found = Some(row);
        }
    }
    let Some((id, primary)) = found else {
        return Ok(raw);
    };
    let owner: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT provider, discord_token_hash, channel_id FROM sessions WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(|error| error.to_string())?;
    if owner
        .0
        .as_deref()
        .is_some_and(|value| value != provider.as_str())
        || owner.1.as_deref().is_some_and(|value| value != hash)
        || channel
            .as_deref()
            .zip(owner.2.as_deref())
            .is_some_and(|(expected, actual)| expected != actual)
    {
        return Err("session locator ownership does not match".into());
    }
    let parsed = SessionIdentity::parse(&primary).ok_or("invalid primary locator")?;
    let legacy = format!("{}:{}", parsed.host, parsed.tmux_name);
    let alternate = if parsed.namespaced {
        legacy
    } else {
        format!("{}/{hash}/{legacy}", provider.as_str())
    };
    if resolve_session_row_pg(pool, Some(&alternate), Some(provider.as_str()), canonical)
        .await
        .map_err(|error| format!("session locator: {error:?}"))?
        .is_some_and(|row| row.0 != id)
    {
        return Err("alternate actual locator belongs to another row".into());
    }
    Ok([primary, alternate])
}

pub fn headless_registration(
    tmux_name: &mut Option<String>,
    session_key: Option<&str>,
    canonical: bool,
) -> bool {
    if !canonical || tmux_name.is_none() {
        return false;
    }
    *tmux_name = session_key.and_then(super::session_identity::tmux_name_from_session_key);
    true
}

pub async fn channel_key(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    preferred: String,
) -> Option<String> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Some(preferred);
    };
    let row = current_row(pool, &shared.token_hash, provider, channel)
        .await
        .ok()?;
    Some(row.map_or(preferred, |(_, key)| key))
}

/// A verified thread may propose a name without a registered channel binding. Its selected
/// locator must still be free or resolve to the current row for this exact channel identity.
pub async fn verified_thread_key(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    preferred: String,
) -> Option<String> {
    let pool = shared.pg_pool.as_ref()?;
    let row = current_row(pool, &shared.token_hash, provider, channel)
        .await
        .ok()?;
    let key = row.as_ref().map_or(preferred, |(_, key)| key.clone());
    let parsed = SessionIdentity::parse(&key)?;
    if !matches_namespace(&parsed, &shared.token_hash, provider) {
        return None;
    }
    let expected = row.filter(|(_, primary)| primary == &key);
    let located = resolve_session_row_pg(pool, Some(&key), None, None)
        .await
        .ok()?;
    (located == expected).then_some(key)
}

pub(super) async fn origin_deferred(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    requested: &str,
) -> bool {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return false;
    };
    match current_row(pool, &shared.token_hash, provider, channel).await {
        Ok(Some((_, primary))) => primary != requested,
        Ok(None) => false,
        Err(_) => true,
    }
}

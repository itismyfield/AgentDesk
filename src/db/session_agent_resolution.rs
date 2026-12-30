use std::collections::BTreeMap;

use sqlx::PgPool;

use crate::db::agents::{
    AgentChannelBindings, load_all_agent_channel_bindings_pg, try_resolve_existing_agent_id_with_pg,
};
use crate::db::dispatched_session_canonical_identity::{
    HookSessionUpsertError, resolve_session_row_pg,
};
use crate::db::normalized_opt;
pub use crate::domain::provider::naming::parse_thread_channel_name;
use crate::domain::session_identity::SessionIdentity;
use crate::domain::session_identity::naming::parse_provider_and_channel_from_tmux_name;

pub(crate) fn parse_channel_name_from_session_key(session_key: &str) -> Option<String> {
    let identity = SessionIdentity::parse(session_key)?;
    parse_provider_and_channel_from_tmux_name(&identity.tmux_name)
        .map(|(_, channel)| channel)
        .or_else(|| identity.provider_from_key.map(|_| identity.tmux_name))
}

pub fn parse_thread_channel_id_from_session_key(session_key: &str) -> Option<String> {
    parse_channel_name_from_session_key(session_key).and_then(|channel_name| {
        parse_thread_channel_name(&channel_name).map(|(_, thread_id)| thread_id.to_string())
    })
}

fn parent_session_key_for_thread(session_key: &str) -> Option<String> {
    parse_thread_channel_id_from_session_key(session_key)?;
    let (parent, _) = session_key.trim().rsplit_once('-')?;
    Some(parent.to_string())
}

pub fn normalize_thread_channel_id(thread_channel_id: Option<&str>) -> Option<String> {
    numeric_channel_id(thread_channel_id).map(str::to_owned)
}

fn numeric_channel_id(thread_channel_id: Option<&str>) -> Option<&str> {
    let trimmed = thread_channel_id?.trim();
    (trimmed.len() >= 15 && trimmed.bytes().all(|b| b.is_ascii_digit())).then_some(trimmed)
}

fn session_channels(name: Option<&str>) -> (Option<&str>, Option<&str>) {
    let name = name.filter(|name| !name.is_empty());
    match name.and_then(parse_thread_channel_name) {
        Some((parent, thread)) => (Some(parent), Some(thread)),
        None => (name, None),
    }
}

fn channel_owner(
    agents: &BTreeMap<String, AgentChannelBindings>,
    name: &str,
) -> Result<Option<String>, ()> {
    let exact = name.bytes().all(|b| b.is_ascii_digit())
        || agents.values().any(|bindings| bindings.binds_channel(name));
    let mut owners = agents.iter().filter(|(_, bindings)| {
        if exact {
            return bindings.binds_channel(name);
        }
        bindings.bound_channel().is_some_and(|bound| {
            if bound.bytes().all(|b| b.is_ascii_digit()) {
                name.split('-').any(|part| part == bound)
            } else {
                name.contains(bound)
            }
        })
    });
    let owner = owners.next();
    if owners.next().is_some() {
        return Err(());
    }
    Ok(owner.map(|(id, _)| id.clone()))
}

fn lookup_error(error: sqlx::Error) -> String {
    crate::utils::redact::redact_known_secrets(&error.to_string())
}

async fn load_session_context_pg(
    pool: &PgPool,
    session_key: &str,
) -> Result<Option<(Option<String>, Option<String>)>, String> {
    let id = match resolve_session_row_pg(pool, Some(session_key), None, None).await {
        Ok(Some((id, _))) => id,
        Ok(None) | Err(HookSessionUpsertError::Conflict(_)) => return Ok(None),
        Err(HookSessionUpsertError::Database(error)) => return Err(error),
    };
    sqlx::query_as("SELECT agent_id, thread_channel_id FROM sessions WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(lookup_error)
}

async fn try_session_row_agent_pg(
    pool: &PgPool,
    session_key: &str,
) -> Result<Option<String>, String> {
    Ok(load_session_context_pg(pool, session_key)
        .await?
        .and_then(|(agent_id, _)| normalized_opt(agent_id.as_deref())))
}

pub async fn session_row_agent_pg(pool: &PgPool, session_key: &str) -> Option<String> {
    try_session_row_agent_pg(pool, session_key)
        .await
        .ok()
        .flatten()
}

#[derive(Clone, Copy, Default)]
pub struct SessionAgentEvidence<'a> {
    pub explicit_agent_id: Option<&'a str>,
    pub session_key: Option<&'a str>,
    pub session_name: Option<&'a str>,
    pub thread_channel_id: Option<&'a str>,
    pub channel_id: Option<&'a str>,
    pub parent_channel_id: Option<&'a str>,
}

pub async fn resolve_session_agent_pg(
    pool: &PgPool,
    evidence: SessionAgentEvidence<'_>,
) -> Option<String> {
    try_resolve_session_agent_pg(pool, evidence)
        .await
        .ok()
        .flatten()
}

pub async fn try_resolve_session_agent_pg(
    pool: &PgPool,
    evidence: SessionAgentEvidence<'_>,
) -> Result<Option<String>, String> {
    let SessionAgentEvidence {
        explicit_agent_id,
        session_key,
        session_name,
        thread_channel_id,
        channel_id,
        parent_channel_id,
    } = evidence;
    if let Some(id) = explicit_agent_id.map(str::trim).filter(|id| !id.is_empty())
        && let Some(agent_id) = try_resolve_existing_agent_id_with_pg(pool, id)
            .await
            .map_err(lookup_error)?
    {
        return Ok(Some(agent_id));
    }

    let mut agents = None;
    if let Some(channel) = numeric_channel_id(channel_id) {
        let bindings = load_all_agent_channel_bindings_pg(pool)
            .await
            .map_err(lookup_error)?;
        match channel_owner(&bindings, channel) {
            Ok(Some(owner)) => return Ok(Some(owner)),
            Err(()) => return Ok(None),
            Ok(None) => {}
        }
        agents = Some(bindings);
    }

    let session_key = session_key.map(str::trim).filter(|key| !key.is_empty());
    let mut stored_thread = None;
    if let Some(key) = session_key
        && let Some((agent_id, thread)) = load_session_context_pg(pool, key).await?
    {
        if let Some(agent_id) = normalized_opt(agent_id.as_deref()) {
            return Ok(Some(agent_id));
        }
        stored_thread = thread;
    }

    let key_name = session_key.and_then(parse_channel_name_from_session_key);
    let (key_channel, key_thread) = session_channels(key_name.as_deref());
    let candidates = [
        session_channels(session_name.map(str::trim)).0,
        key_channel,
        numeric_channel_id(thread_channel_id),
        key_thread,
        numeric_channel_id(stored_thread.as_deref()),
        numeric_channel_id(parent_channel_id),
    ];
    if candidates.iter().all(Option::is_none) {
        return Ok(None);
    }
    let agents = match agents {
        Some(agents) => agents,
        None => load_all_agent_channel_bindings_pg(pool)
            .await
            .map_err(lookup_error)?,
    };
    for channel in candidates.into_iter().flatten() {
        match channel_owner(&agents, channel) {
            Ok(Some(owner)) => return Ok(Some(owner)),
            Err(()) => return Ok(None),
            Ok(None) => {}
        }
    }

    let Some(parent_key) = session_key.and_then(parent_session_key_for_thread) else {
        return Ok(None);
    };
    Ok(try_session_row_agent_pg(pool, &parent_key)
        .await?
        .filter(|parent| agents.contains_key(parent)))
}

#[cfg(test)]
mod tests {
    #[tokio::test(flavor = "current_thread")]
    async fn parent_channel_id_needs_an_exact_binding_pg() {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let seed = crate::db::agents::insert_agent_channels_for_tests;
        let agy_parent = "1489000000000000099";
        let exact_parent = "1489000000000000098";
        seed(&pool, "partial-agent", Some("0000000099"), "claude").await;
        seed(&pool, "exact-agent", Some(exact_parent), "claude").await;
        let resolve = |parent| {
            let evidence = super::SessionAgentEvidence {
                parent_channel_id: Some(parent),
                ..Default::default()
            };
            super::resolve_session_agent_pg(&pool, evidence)
        };
        assert_eq!(resolve(agy_parent).await, None);
        assert_eq!(resolve(exact_parent).await.as_deref(), Some("exact-agent"));
        sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ('agy-agent', 'agy', 'antigravity', $1)")
            .bind(agy_parent)
            .execute(&pool).await.unwrap();
        assert_eq!(resolve(agy_parent).await.as_deref(), Some("agy-agent"));
        let thread = format!("1{agy_parent}");
        let evidence = super::SessionAgentEvidence {
            thread_channel_id: Some(&thread),
            parent_channel_id: Some(exact_parent),
            ..Default::default()
        };
        assert_eq!(
            super::resolve_session_agent_pg(&pool, evidence)
                .await
                .as_deref(),
            Some("exact-agent")
        );
        let shared =
            sqlx::query("UPDATE agents SET discord_channel_id=$1 WHERE id='partial-agent'")
                .bind(agy_parent)
                .execute(&pool)
                .await;
        assert!(
            shared
                .unwrap_err()
                .as_database_error()
                .unwrap()
                .is_unique_violation()
        );
        assert_eq!(resolve(agy_parent).await.as_deref(), Some("agy-agent"));
        pool.close().await;
        db.drop().await;
    }
}

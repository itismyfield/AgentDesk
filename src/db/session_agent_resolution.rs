use sqlx::{PgPool, Row as SqlxRow};

use crate::db::agents::AgentChannelBindings;
use crate::domain::session_identity::SessionIdentity;
use crate::services::provider::parse_provider_and_channel_from_tmux_name;

pub fn parse_thread_channel_name(channel_name: &str) -> Option<(&str, &str)> {
    let (parent, id) = crate::domain::provider::naming::split_thread_name(channel_name)?;
    (parent != "dm" && id.len() >= 15).then_some((parent, id))
}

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
    let trimmed = thread_channel_id?.trim();
    if trimmed.len() < 15 || !trimmed.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(trimmed.to_string())
}

fn normalize_nonempty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

async fn resolve_known_agent_id_pg(pool: &PgPool, agent_id: Option<&str>) -> Option<String> {
    let agent_id = normalize_nonempty(agent_id)?;
    let exists = sqlx::query("SELECT 1 FROM agents WHERE id = $1 LIMIT 1")
        .bind(agent_id.as_str())
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .is_some();
    exists.then_some(agent_id)
}

/// The agent with a channel binding equal to `channel`.
async fn resolve_agent_id_from_exact_channel_pg(pool: &PgPool, channel: &str) -> Option<String> {
    let row = sqlx::query(
        "SELECT id FROM agents
         WHERE discord_channel_id = $1 OR discord_channel_alt = $1
            OR discord_channel_cc = $1 OR discord_channel_cdx = $1
         LIMIT 1",
    )
    .bind(channel)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()?;
    row.try_get("id").ok()
}

async fn resolve_agent_id_from_channel_name_pg(
    pool: &PgPool,
    channel_name: &str,
) -> Option<String> {
    if channel_name.is_empty() {
        return None;
    }

    if let Some(agent_id) = resolve_agent_id_from_exact_channel_pg(pool, channel_name).await {
        return Some(agent_id);
    }

    let rows = sqlx::query(
        "SELECT id, provider, discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx
         FROM agents",
    )
    .fetch_all(pool)
    .await
    .ok()?;

    for row in rows {
        let id: String = row.try_get("id").ok()?;
        let bindings = AgentChannelBindings {
            provider: row.try_get("provider").ok()?,
            discord_channel_id: row.try_get("discord_channel_id").ok()?,
            discord_channel_alt: row.try_get("discord_channel_alt").ok()?,
            discord_channel_cc: row.try_get("discord_channel_cc").ok()?,
            discord_channel_cdx: row.try_get("discord_channel_cdx").ok()?,
        };
        if bindings
            .all_channels()
            .iter()
            .any(|channel| channel_name.contains(channel))
        {
            return Some(id);
        }
    }

    None
}

async fn resolve_agent_id_from_dispatch_id_pg(pool: &PgPool, dispatch_id: &str) -> Option<String> {
    let agent_id = sqlx::query("SELECT to_agent_id FROM task_dispatches WHERE id = $1")
        .bind(dispatch_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .and_then(|row| row.try_get::<Option<String>, _>("to_agent_id").ok())
        .flatten();
    resolve_known_agent_id_pg(pool, agent_id.as_deref()).await
}

async fn resolve_agent_id_from_thread_channel_id_pg(
    pool: &PgPool,
    thread_channel_id: &str,
) -> Option<String> {
    let thread_channel_id = normalize_thread_channel_id(Some(thread_channel_id))?;
    if let Some(agent_id) = resolve_agent_id_from_channel_name_pg(pool, &thread_channel_id).await {
        return Some(agent_id);
    }

    let dispatch_agent_id = sqlx::query(
        "SELECT to_agent_id
         FROM task_dispatches
         WHERE thread_id = $1
           AND NULLIF(TRIM(to_agent_id), '') IS NOT NULL
         ORDER BY created_at DESC
         LIMIT 1",
    )
    .bind(thread_channel_id.as_str())
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .and_then(|row| row.try_get::<Option<String>, _>("to_agent_id").ok())
    .flatten();
    if let Some(agent_id) = resolve_known_agent_id_pg(pool, dispatch_agent_id.as_deref()).await {
        return Some(agent_id);
    }

    let card_agent_id = sqlx::query(
        "SELECT assigned_agent_id
         FROM kanban_cards
         WHERE active_thread_id = $1
           AND NULLIF(TRIM(assigned_agent_id), '') IS NOT NULL
         ORDER BY updated_at DESC
         LIMIT 1",
    )
    .bind(thread_channel_id.as_str())
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .and_then(|row| row.try_get::<Option<String>, _>("assigned_agent_id").ok())
    .flatten();
    resolve_known_agent_id_pg(pool, card_agent_id.as_deref()).await
}

/// Agent of the parent session, found by the parent key through its primary or alias locator.
async fn resolve_agent_id_from_parent_session_pg(
    pool: &PgPool,
    session_key: &str,
) -> Option<String> {
    let parent_key = parent_session_key_for_thread(session_key)?;
    let parent_key =
        crate::db::dispatched_session_canonical_identity::resolve_session_key_pg(pool, &parent_key)
            .await
            .ok()
            .flatten()?;
    let agent_id = sqlx::query_scalar::<_, Option<String>>(
        "SELECT agent_id FROM sessions WHERE session_key = $1",
    )
    .bind(parent_key)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .flatten();
    resolve_known_agent_id_pg(pool, agent_id.as_deref()).await
}

/// Agent of a thread session's parent: the agent bound exactly to the confirmed parent channel,
/// else the agent of the parent session row.
async fn resolve_agent_id_from_thread_parent_pg(
    pool: &PgPool,
    parent_channel_id: Option<&str>,
    session_key: Option<&str>,
) -> Option<String> {
    if let Some(parent_channel_id) = normalize_thread_channel_id(parent_channel_id)
        && let Some(agent_id) =
            resolve_agent_id_from_exact_channel_pg(pool, &parent_channel_id).await
    {
        return Some(agent_id);
    }
    resolve_agent_id_from_parent_session_pg(pool, session_key?).await
}

async fn load_session_context_pg(
    pool: &PgPool,
    session_key: &str,
) -> Option<(Option<String>, Option<String>, Option<String>)> {
    sqlx::query(
        "SELECT agent_id, thread_channel_id, active_dispatch_id
         FROM sessions
         WHERE session_key = $1",
    )
    .bind(session_key)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .and_then(|row| {
        Some((
            row.try_get("agent_id").ok()?,
            row.try_get("thread_channel_id").ok()?,
            row.try_get("active_dispatch_id").ok()?,
        ))
    })
}

/// What a caller knows about which agent owns a session.
#[derive(Clone, Copy, Default)]
pub struct SessionAgentEvidence<'a> {
    pub explicit_agent_id: Option<&'a str>,
    pub session_key: Option<&'a str>,
    pub session_name: Option<&'a str>,
    pub thread_channel_id: Option<&'a str>,
    pub dispatch_id: Option<&'a str>,
    pub channel_id: Option<&'a str>,
    /// Numeric parent channel of a thread session, as the runtime confirmed it.
    pub parent_channel_id: Option<&'a str>,
}

pub async fn resolve_agent_id_for_session_pg(
    pool: &PgPool,
    explicit_agent_id: Option<&str>,
    session_key: Option<&str>,
    session_name: Option<&str>,
    thread_channel_id: Option<&str>,
    dispatch_id: Option<&str>,
    channel_id: Option<&str>,
) -> Option<String> {
    let evidence = SessionAgentEvidence {
        explicit_agent_id,
        session_key,
        session_name,
        thread_channel_id,
        dispatch_id,
        channel_id,
        parent_channel_id: None,
    };
    resolve_session_agent_pg(pool, evidence).await
}

/// Explicit, stored, channel and dispatch evidence decide first; a thread session with none
/// of them belongs to its parent's agent.
pub async fn resolve_session_agent_pg(
    pool: &PgPool,
    evidence: SessionAgentEvidence<'_>,
) -> Option<String> {
    let SessionAgentEvidence {
        explicit_agent_id,
        session_key,
        session_name,
        thread_channel_id,
        dispatch_id,
        channel_id,
        parent_channel_id,
    } = evidence;
    if let Some(agent_id) = resolve_known_agent_id_pg(pool, explicit_agent_id).await {
        return Some(agent_id);
    }

    // Prefer the persisted channel id so hooks bind sessions to the numeric agent channel.
    if let Some(channel_id) = normalize_thread_channel_id(channel_id) {
        if let Some(agent_id) = resolve_agent_id_from_channel_name_pg(pool, &channel_id).await {
            return Some(agent_id);
        }
    }

    let session_key = session_key.map(str::trim).filter(|value| !value.is_empty());
    let session_name = session_name
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let session_key_channel_name = session_key.and_then(parse_channel_name_from_session_key);
    let session_key_thread_channel_id =
        session_key.and_then(parse_thread_channel_id_from_session_key);
    let provided_thread_channel_id = normalize_thread_channel_id(thread_channel_id);

    let (session_agent_id, session_thread_channel_id, session_dispatch_id) =
        if let Some(session_key) = session_key {
            load_session_context_pg(pool, session_key)
                .await
                .unwrap_or((None, None, None))
        } else {
            (None, None, None)
        };
    let session_agent_id = normalize_nonempty(session_agent_id.as_deref());
    let session_thread_channel_id =
        normalize_thread_channel_id(session_thread_channel_id.as_deref());
    let session_dispatch_id = normalize_nonempty(session_dispatch_id.as_deref());

    if let Some(agent_id) = session_agent_id {
        return Some(agent_id);
    }

    for channel_name in [session_name, session_key_channel_name.as_deref()]
        .into_iter()
        .flatten()
    {
        let channel_name = parse_thread_channel_name(channel_name)
            .map(|(parent, _)| parent)
            .unwrap_or(channel_name);
        if let Some(agent_id) = resolve_agent_id_from_channel_name_pg(pool, channel_name).await {
            return Some(agent_id);
        }
    }

    for dispatch_id in [dispatch_id, session_dispatch_id.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some(agent_id) = resolve_agent_id_from_dispatch_id_pg(pool, dispatch_id).await {
            return Some(agent_id);
        }
    }

    for thread_channel_id in [
        provided_thread_channel_id.as_deref(),
        session_key_thread_channel_id.as_deref(),
        session_thread_channel_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(agent_id) =
            resolve_agent_id_from_thread_channel_id_pg(pool, thread_channel_id).await
        {
            return Some(agent_id);
        }
    }

    resolve_agent_id_from_thread_parent_pg(pool, parent_channel_id, session_key).await
}

#[cfg(test)]
mod tests {
    use super::{parse_channel_name_from_session_key, parse_thread_channel_id_from_session_key};

    /// A parent channel id names an agent only through an exact binding, never a partial match.
    #[tokio::test(flavor = "current_thread")]
    async fn parent_channel_id_needs_an_exact_binding_pg() {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        // Synthetic ids; the bound value is a substring of the parent id but not equal to it.
        let seed = crate::db::agents::insert_agent_channels_for_tests;
        seed(&pool, "partial-agent", Some("0000000099"), None).await;
        seed(&pool, "exact-agent", Some("1489000000000000098"), None).await;
        let resolve = |parent| {
            let evidence = super::SessionAgentEvidence {
                parent_channel_id: Some(parent),
                ..Default::default()
            };
            super::resolve_session_agent_pg(&pool, evidence)
        };
        assert_eq!(resolve("1489000000000000099").await, None);
        assert_eq!(
            resolve("1489000000000000098").await.as_deref(),
            Some("exact-agent")
        );
        pool.close().await;
        db.drop().await;
    }

    #[test]
    fn parses_channel_name_from_namespaced_session_key() {
        assert_eq!(
            parse_channel_name_from_session_key(
                "codex/hash123/mac-mini:AgentDesk-codex-adk-cdx-t100000000000000081"
            )
            .as_deref(),
            Some("adk-cdx-t100000000000000081")
        );
    }

    #[test]
    fn parses_thread_channel_id_from_namespaced_session_key() {
        let parsed = parse_thread_channel_id_from_session_key(
            "codex/hash123/mac-mini:AgentDesk-codex-adk-cdx-t100000000000000081",
        );
        assert!(parsed.as_deref() == Some("100000000000000081"));
        let key = "codex/hash123/mac-mini:점박이-100000000000000081";
        assert_eq!(parse_thread_channel_id_from_session_key(key), parsed);
        assert_eq!(
            super::parent_session_key_for_thread(key).as_deref(),
            Some("codex/hash123/mac-mini:점박이")
        );
        assert!(
            parse_thread_channel_id_from_session_key(
                "codex/hash123/mac-mini:dm-100000000000000081"
            )
            .is_none()
        );
    }
}

use sqlx::{PgPool, Postgres, Transaction};

#[path = "hook_update.rs"]
mod hook_update;
#[path = "key_promotion.rs"]
pub mod key_promotion;
#[cfg(all(test, unix))]
#[path = "key_promotion_pg_tests.rs"]
mod key_promotion_pg_tests;

use crate::db::dispatched_sessions::HookSessionUpsert;

const ADVISORY_LOCK_NAMESPACE: i32 = 4913;

stored_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SessionIdentityKind {
        DiscordChannel => "discord_channel",
        ScheduledSnapshot => "scheduled_snapshot",
    }
    pub fn parse;
    pub fn as_str(self) -> &'static str
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanonicalSessionIdentity<'a> {
    pub kind: SessionIdentityKind,
    pub discord_token_hash: &'a str,
    pub channel_id: &'a str,
}

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SessionIdentityConflictKind {
        AmbiguousCanonical => "ambiguous_canonical",
        EvidenceDivergence => "evidence_divergence",
        LocatorNamespace => "locator_namespace",
        OwnershipMismatch => "ownership_mismatch",
    }
    pub const fn as_str(self) -> &'static str
);

#[derive(Debug, PartialEq, Eq)]
pub struct SessionIdentityConflict {
    pub(crate) kind: SessionIdentityConflictKind,
    message: String,
}

impl SessionIdentityConflict {
    pub fn into_message(self) -> String {
        self.message
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum HookSessionUpsertError {
    Conflict(SessionIdentityConflict),
    Database(String),
}

impl HookSessionUpsertError {
    pub fn conflict_kind(&self) -> Option<SessionIdentityConflictKind> {
        match self {
            Self::Conflict(conflict) => Some(conflict.kind),
            Self::Database(_) => None,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn test_conflict(kind: SessionIdentityConflictKind, message: &str) -> Self {
        conflict(kind, message)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct HookSessionUpsertOutcome {
    pub inserted: bool,
    pub session_key: String,
}

#[derive(sqlx::FromRow)]
struct SessionEvidence {
    id: i64,
    session_key: String,
    provider: Option<String>,
    identity_kind: Option<String>,
    discord_token_hash: Option<String>,
    channel_id: Option<String>,
    #[sqlx(default)]
    movable: bool,
}

pub async fn upsert_hook_session_with_identity_pg(
    pool: &PgPool,
    params: HookSessionUpsert<'_>,
    identity: Option<CanonicalSessionIdentity<'_>>,
) -> Result<HookSessionUpsertOutcome, HookSessionUpsertError> {
    upsert_hook_session_pg(pool, params, identity, None).await
}

pub async fn upsert_hook_session_terminal_pg(
    pool: &PgPool,
    params: HookSessionUpsert<'_>,
    identity: Option<CanonicalSessionIdentity<'_>>,
    expected_turn_nonce: &str,
) -> Result<HookSessionUpsertOutcome, HookSessionUpsertError> {
    if expected_turn_nonce.trim().is_empty()
        || params.turn_start_nonce.is_some()
        || !(params.status.eq_ignore_ascii_case("idle")
            || params.status.eq_ignore_ascii_case("awaiting_bg")
            || params.status.eq_ignore_ascii_case("awaiting_user"))
    {
        return Err(conflict(
            SessionIdentityConflictKind::OwnershipMismatch,
            "terminal hook requires an existing actor nonce and a terminal status",
        ));
    }
    upsert_hook_session_pg(pool, params, identity, Some(expected_turn_nonce)).await
}

async fn upsert_hook_session_pg(
    pool: &PgPool,
    params: HookSessionUpsert<'_>,
    identity: Option<CanonicalSessionIdentity<'_>>,
    expected_terminal_nonce: Option<&str>,
) -> Result<HookSessionUpsertOutcome, HookSessionUpsertError> {
    let mut tx = pool.begin().await.map_err(database_error)?;

    let owner = identity.filter(|_| expected_terminal_nonce.is_none());
    let (target, is_alias) =
        lock_target(&mut tx, params.session_key, params.provider, owner).await?;
    let (session_key, inserted) = match target {
        Some(mut target) => {
            validate_target_identity(&target, params.provider, params.channel_id, identity)?;
            if expected_terminal_nonce.is_none()
                && !is_alias
                && matches!(params.status, "turn_active" | "idle")
            {
                key_promotion::move_disconnected(&mut tx, &mut target, params.session_key, false)
                    .await?;
            }
            let alias_nonce = key_promotion::alias_nonce_fence(
                &mut tx,
                &target,
                &params,
                is_alias,
                expected_terminal_nonce,
            )
            .await?;
            hook_update::update_target(&mut tx, target.id, &params, alias_nonce).await?;
            if !is_alias && params.session_key != target.session_key {
                insert_alias(&mut tx, params.session_key, target.id).await?;
            }
            (target.session_key, false)
        }
        None if expected_terminal_nonce.is_some() => {
            return Err(conflict(
                SessionIdentityConflictKind::OwnershipMismatch,
                "terminal hook actor row no longer exists",
            ));
        }
        None => {
            let identity = identity.ok_or_else(|| {
                conflict(
                    SessionIdentityConflictKind::OwnershipMismatch,
                    "a new session requires a canonical identity",
                )
            })?;
            insert_target(&mut tx, &params, identity).await?;
            (params.session_key.to_owned(), true)
        }
    };
    tx.commit().await.map_err(database_error)?;
    Ok(HookSessionUpsertOutcome {
        inserted,
        session_key,
    })
}

pub async fn resolve_session_key_pg(
    pool: &PgPool,
    session_key: &str,
) -> Result<Option<String>, HookSessionUpsertError> {
    resolve_session_key_with_identity_pg(pool, session_key, None, None).await
}

pub(crate) async fn resolve_session_id_for_mutation_pg(
    tx: &mut Transaction<'_, Postgres>,
    session_key: &str,
) -> Result<Option<i64>, HookSessionUpsertError> {
    acquire_locator_lock(tx, session_key).await?;
    let (exact, alias) = load_locator_for_update(tx, session_key).await?;
    resolve_evidence([exact, alias].into_iter().flatten())
        .map(|target| target.map(|evidence| evidence.id))
}

pub async fn resolve_session_key_with_identity_pg(
    pool: &PgPool,
    session_key: &str,
    provider: Option<&str>,
    identity: Option<CanonicalSessionIdentity<'_>>,
) -> Result<Option<String>, HookSessionUpsertError> {
    resolve_session_row_pg(pool, Some(session_key), provider, identity)
        .await
        .map(|row| row.map(|(_, key)| key))
}

pub async fn resolve_session_row_pg(
    pool: &PgPool,
    session_key: Option<&str>,
    provider: Option<&str>,
    identity: Option<CanonicalSessionIdentity<'_>>,
) -> Result<Option<(i64, String)>, HookSessionUpsertError> {
    read_resolved_row(pool, session_key, provider, identity).await
}

pub(super) async fn read_resolved_row<'e>(
    executor: impl sqlx::Executor<'e, Database = Postgres>,
    session_key: Option<&str>,
    provider: Option<&str>,
    identity: Option<CanonicalSessionIdentity<'_>>,
) -> Result<Option<(i64, String)>, HookSessionUpsertError> {
    Ok(read_evidence(executor, session_key, provider, identity)
        .await?
        .map(|target| (target.id, target.session_key)))
}

async fn read_evidence<'e>(
    executor: impl sqlx::Executor<'e, Database = Postgres>,
    session_key: Option<&str>,
    provider: Option<&str>,
    identity: Option<CanonicalSessionIdentity<'_>>,
) -> Result<Option<SessionEvidence>, HookSessionUpsertError> {
    let rows = sqlx::query_as::<_, SessionEvidence>(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id
         FROM sessions WHERE $1::TEXT IS NOT NULL AND session_key = $1
         UNION ALL
         SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id
         FROM sessions
         WHERE $1::TEXT IS NOT NULL AND id = (SELECT session_id FROM session_key_aliases WHERE session_key = $1)
         UNION ALL
         SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id
         FROM sessions
         WHERE $5::TEXT = 'discord_channel' AND provider = $2
           AND discord_token_hash = $3 AND channel_id = $4
           AND identity_kind = 'discord_channel'",
    )
    .bind(session_key)
    .bind(provider)
    .bind(identity.map(|value| value.discord_token_hash))
    .bind(identity.map(|value| value.channel_id))
    .bind(identity.map(|value| value.kind.as_str()))
    .fetch_all(executor)
    .await
    .map_err(database_error)?;
    resolve_evidence(rows)
}

async fn acquire_locator_lock(
    tx: &mut Transaction<'_, Postgres>,
    session_key: &str,
) -> Result<(), HookSessionUpsertError> {
    sqlx::query("SELECT agentdesk_lock_session_locator($1)")
        .bind(session_key)
        .execute(&mut **tx)
        .await
        .map_err(database_error)?;
    Ok(())
}

async fn acquire_identity_lock(
    tx: &mut Transaction<'_, Postgres>,
    provider: &str,
    identity: CanonicalSessionIdentity<'_>,
) -> Result<(), HookSessionUpsertError> {
    let key = format!(
        "identity:{}:{provider}:{}:{}",
        identity.kind.as_str(),
        identity.discord_token_hash,
        identity.channel_id
    );
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2))")
        .bind(ADVISORY_LOCK_NAMESPACE)
        .bind(key)
        .execute(&mut **tx)
        .await
        .map_err(database_error)?;
    Ok(())
}

async fn load_locator_for_update(
    tx: &mut Transaction<'_, Postgres>,
    session_key: &str,
) -> Result<(Option<SessionEvidence>, Option<SessionEvidence>), HookSessionUpsertError> {
    let exact = sqlx::query_as(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id
         FROM sessions WHERE session_key = $1 FOR UPDATE",
    )
    .bind(session_key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(database_error)?;
    let alias = sqlx::query_as(
        "SELECT s.id, s.session_key, s.provider, s.identity_kind,
                s.discord_token_hash, s.channel_id
         FROM session_key_aliases a
         JOIN sessions s ON s.id = a.session_id
         WHERE a.session_key = $1
         FOR UPDATE OF a, s",
    )
    .bind(session_key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(database_error)?;
    Ok((exact, alias))
}

async fn lock_target(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    provider: &str,
    identity: Option<CanonicalSessionIdentity<'_>>,
) -> Result<(Option<SessionEvidence>, bool), HookSessionUpsertError> {
    let channel = identity.filter(|identity| identity.kind == SessionIdentityKind::DiscordChannel);
    if let Some(identity) = channel {
        acquire_identity_lock(tx, provider, identity).await?;
        sqlx::query(
            "SELECT agentdesk_lock_session_locator(locator) FROM (
                SELECT session_key AS locator FROM sessions
                WHERE identity_kind = 'discord_channel' AND provider = $1
                  AND discord_token_hash = $2 AND channel_id = $3
                UNION SELECT $4::text
             ) keys ORDER BY locator",
        )
        .bind(provider)
        .bind(identity.discord_token_hash)
        .bind(identity.channel_id)
        .bind(key)
        .execute(&mut **tx)
        .await
        .map_err(database_error)?;
    } else {
        acquire_locator_lock(tx, key).await?;
    }
    let (exact, alias) = load_locator_for_update(tx, key).await?;
    let owner = match channel {
        Some(identity) => load_canonical_for_update(tx, provider, identity).await?,
        None => None,
    };
    let is_alias = alias.is_some();
    let target = resolve_evidence([exact, alias, owner].into_iter().flatten())?;
    Ok((target, is_alias))
}

async fn load_canonical_for_update(
    tx: &mut Transaction<'_, Postgres>,
    provider: &str,
    identity: CanonicalSessionIdentity<'_>,
) -> Result<Option<SessionEvidence>, HookSessionUpsertError> {
    let rows = sqlx::query_as::<_, SessionEvidence>(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id,
                (lower(status) = 'disconnected' AND hosted_execution IS NULL) IS TRUE AS movable
         FROM sessions
         WHERE identity_kind = 'discord_channel'
           AND provider = $1
           AND discord_token_hash = $2
           AND channel_id = $3
         FOR UPDATE",
    )
    .bind(provider)
    .bind(identity.discord_token_hash)
    .bind(identity.channel_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(database_error)?;

    if rows.len() > 1 {
        return Err(conflict(
            SessionIdentityConflictKind::AmbiguousCanonical,
            "canonical Discord identity is ambiguous",
        ));
    }
    Ok(rows.into_iter().next())
}

fn moved_terminal(old_key: &str, live_key: &str) -> bool {
    let terminals = [old_key, live_key].map(|key| {
        crate::domain::session_identity::SessionIdentity::parse(key).map(|parsed| {
            let host = parsed.host.to_ascii_lowercase();
            (host.trim_end_matches(".local").to_owned(), parsed.tmux_name)
        })
    });
    matches!(&terminals, [Some(old), Some(live)] if old != live)
}

fn resolve_evidence(
    rows: impl IntoIterator<Item = SessionEvidence>,
) -> Result<Option<SessionEvidence>, HookSessionUpsertError> {
    let mut target: Option<SessionEvidence> = None;
    for evidence in rows {
        if let Some(current) = target.as_ref()
            && current.id != evidence.id
        {
            return Err(conflict(
                SessionIdentityConflictKind::EvidenceDivergence,
                "session identity evidence resolves to multiple rows",
            ));
        }
        target = Some(evidence);
    }
    Ok(target)
}

fn validate_target_identity(
    target: &SessionEvidence,
    provider: &str,
    incoming_channel_id: Option<&str>,
    identity: Option<CanonicalSessionIdentity<'_>>,
) -> Result<(), HookSessionUpsertError> {
    let Some(identity) = identity else {
        if target
            .provider
            .as_deref()
            .is_some_and(|owner| owner != provider)
            || match (target.channel_id.as_deref(), incoming_channel_id) {
                (Some(owner), Some(incoming)) => owner != incoming,
                _ => false,
            }
        {
            return Err(conflict(
                SessionIdentityConflictKind::OwnershipMismatch,
                "legacy session locator has conflicting provider or channel ownership",
            ));
        }
        return Ok(());
    };

    let same_identity = target.identity_kind.as_deref() == Some(identity.kind.as_str())
        && target.discord_token_hash.as_deref() == Some(identity.discord_token_hash);
    if same_identity
        && target.provider.as_deref() == Some(provider)
        && target.channel_id.as_deref() == Some(identity.channel_id)
    {
        return Ok(());
    }
    let message = match identity.kind {
        SessionIdentityKind::ScheduledSnapshot
            if target.identity_kind.as_deref()
                == Some(SessionIdentityKind::DiscordChannel.as_str()) =>
        {
            "scheduled snapshot locator belongs to a Discord channel"
        }
        SessionIdentityKind::ScheduledSnapshot => {
            "scheduled snapshot row has conflicting ownership"
        }
        SessionIdentityKind::DiscordChannel => "session row has conflicting Discord ownership",
    };
    Err(conflict(
        SessionIdentityConflictKind::OwnershipMismatch,
        message,
    ))
}

async fn insert_alias(
    tx: &mut Transaction<'_, Postgres>,
    session_key: &str,
    session_id: i64,
) -> Result<(), HookSessionUpsertError> {
    sqlx::query("INSERT INTO session_key_aliases (session_key, session_id) VALUES ($1, $2)")
        .bind(session_key)
        .bind(session_id)
        .execute(&mut **tx)
        .await
        .map_err(classify_write_error)?;
    Ok(())
}

async fn insert_target(
    tx: &mut Transaction<'_, Postgres>,
    params: &HookSessionUpsert<'_>,
    identity: CanonicalSessionIdentity<'_>,
) -> Result<(), HookSessionUpsertError> {
    sqlx::query(
        "INSERT INTO sessions (
            session_key, instance_id, agent_id, provider, status, session_info,
            model, tokens, tokens_updated_at, cwd,
            thread_channel_id, channel_id, identity_kind, discord_token_hash,
            claude_session_id, raw_provider_session_id, active_turn_nonce,
            dispatched_origin_turn_nonce, claude_session_id_recorded_at, last_heartbeat
         ) VALUES (
            $1, $2, $3, $4, $5, $6, $7, COALESCE($8, 0),
            CASE WHEN $8 IS NOT NULL THEN NOW() ELSE NULL END,
            $9, $10, $11, $12, $13, $14, $15, $16,
            CASE WHEN $17 THEN $16 ELSE NULL END,
            CASE WHEN NULLIF(BTRIM($14), '') IS NOT NULL THEN NOW() ELSE NULL END,
            NOW()
         )",
    )
    .bind(params.session_key)
    .bind(params.instance_id)
    .bind(params.agent_id)
    .bind(params.provider)
    .bind(params.status)
    .bind(params.session_info)
    .bind(params.model)
    .bind(params.tokens)
    .bind(params.cwd)
    .bind(params.thread_channel_id)
    .bind(identity.channel_id)
    .bind(identity.kind.as_str())
    .bind(identity.discord_token_hash)
    .bind(params.claude_session_id)
    .bind(params.raw_provider_session_id)
    .bind(params.turn_start_nonce)
    .bind(params.dispatched_origin)
    .execute(&mut **tx)
    .await
    .map_err(classify_write_error)?;
    Ok(())
}

fn conflict(
    kind: SessionIdentityConflictKind,
    message: impl Into<String>,
) -> HookSessionUpsertError {
    HookSessionUpsertError::Conflict(SessionIdentityConflict {
        kind,
        message: message.into(),
    })
}

fn classify_write_error(error: sqlx::Error) -> HookSessionUpsertError {
    let locator_namespace_collision = error
        .as_database_error()
        .and_then(|database_error| database_error.constraint())
        == Some("session_locator_namespace");
    if locator_namespace_collision {
        return conflict(
            SessionIdentityConflictKind::LocatorNamespace,
            "session locator is already owned in the primary/alias namespace",
        );
    }
    database_error(error)
}

fn database_error(error: impl std::fmt::Display) -> HookSessionUpsertError {
    HookSessionUpsertError::Database(crate::utils::redact::redact_known_secrets(
        &error.to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_skipped_registration_leaves_the_key_free_for_resume_pg() {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::raw_sql(
            "INSERT INTO sessions (session_key, provider, status) VALUES ('current', 'codex', 'idle');
             INSERT INTO sessions (id, session_key, provider, status)
                 SELECT id, 'previous', provider, status FROM sessions WHERE session_key = 'current'
                 ON CONFLICT (id) DO NOTHING",
        )
        .execute(&pool)
        .await
        .unwrap();
        let resumed = sqlx::query(
            "INSERT INTO session_key_aliases (session_key, session_id)
             SELECT 'previous', id FROM sessions WHERE session_key = 'current'",
        )
        .execute(&pool)
        .await;
        assert!(resumed.is_ok(), "{resumed:?}");
        assert_eq!(
            resolve_session_key_pg(&pool, "previous")
                .await
                .unwrap()
                .as_deref(),
            Some("current")
        );
        pool.close().await;
        db.drop().await;
    }
}

use sqlx::{PgPool, Postgres, Row, Transaction};

#[path = "key_promotion.rs"]
pub mod key_promotion;
use key_promotion::RegistrationWitness;
#[path = "active_dispatch_fence.rs"]
mod active_dispatch_fence;
#[cfg(all(test, unix))]
#[path = "key_promotion_pg_tests.rs"]
mod key_promotion_pg_tests;
use active_dispatch_fence::SlotDecision;
#[path = "retired_status_fence.rs"]
pub(crate) mod retired_status_fence;
use retired_status_fence::retired_revival_fence;

use crate::db::dispatched_sessions::HookSessionUpsert;

const DISCORD_CHANNEL_KIND: &str = "discord_channel";
const SCHEDULED_SNAPSHOT_KIND: &str = "scheduled_snapshot";
pub const ADVISORY_LOCK_NAMESPACE: i32 = 4913;

/// Test seam: the advisory-lock namespace the identity fence takes.
#[cfg(any(test, feature = "test-support"))]
pub const fn advisory_lock_namespace_for_test() -> i32 {
    ADVISORY_LOCK_NAMESPACE
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionIdentityKind {
    DiscordChannel,
    ScheduledSnapshot,
}

impl SessionIdentityKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            DISCORD_CHANNEL_KIND => Some(Self::DiscordChannel),
            SCHEDULED_SNAPSHOT_KIND => Some(Self::ScheduledSnapshot),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DiscordChannel => DISCORD_CHANNEL_KIND,
            Self::ScheduledSnapshot => SCHEDULED_SNAPSHOT_KIND,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanonicalSessionIdentity<'a> {
    pub kind: SessionIdentityKind,
    pub discord_token_hash: &'a str,
    pub channel_id: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionIdentityConflictKind {
    AmbiguousCanonical,
    AmbiguousLegacy,
    EvidenceDivergence,
    LocatorNamespace,
    OwnershipMismatch,
}

impl SessionIdentityConflictKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AmbiguousCanonical => "ambiguous_canonical",
            Self::AmbiguousLegacy => "ambiguous_legacy",
            Self::EvidenceDivergence => "evidence_divergence",
            Self::LocatorNamespace => "locator_namespace",
            Self::OwnershipMismatch => "ownership_mismatch",
        }
    }
}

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
    /// False when an existing row's update was skipped by its `WHERE` fence (no row change).
    pub applied: bool,
}

/// Durable actor state observed before admitting a new mailbox actor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookSessionActorPin {
    Missing,
    Existing {
        id: i64,
        active_turn_nonce: Option<String>,
        status: Option<String>,
    },
}

impl HookSessionActorPin {
    pub fn active_for_other_actor(&self, actor_nonce: Option<&str>) -> bool {
        matches!(self, Self::Existing { active_turn_nonce, status, .. }
            if status.as_deref().is_some_and(|status| status.eq_ignore_ascii_case("turn_active"))
                && active_turn_nonce.as_deref().zip(actor_nonce)
                    .is_none_or(|(owner, actor)| owner != actor || actor.trim().is_empty()))
    }
}

pub async fn capture_hook_session_actor_pin_pg(
    pool: &PgPool,
    session_key: &str,
) -> Result<HookSessionActorPin, HookSessionUpsertError> {
    let mut tx = pool.begin().await.map_err(database_error)?;
    let pin = match resolve_session_id_for_mutation_pg(&mut tx, session_key).await? {
        Some(id) => {
            let (active_turn_nonce, status) =
                sqlx::query_as("SELECT active_turn_nonce, status FROM sessions WHERE id = $1")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(database_error)?;
            HookSessionActorPin::Existing {
                id,
                active_turn_nonce,
                status,
            }
        }
        None => HookSessionActorPin::Missing,
    };
    tx.commit().await.map_err(database_error)?;
    Ok(pin)
}

pub async fn upsert_hook_session_with_actor_pin_pg(
    pool: &PgPool,
    params: HookSessionUpsert<'_>,
    pin: &HookSessionActorPin,
) -> Result<HookSessionActorPin, HookSessionUpsertError> {
    if params
        .turn_start_nonce
        .is_none_or(|nonce| nonce.trim().is_empty())
    {
        return Err(conflict(
            SessionIdentityConflictKind::OwnershipMismatch,
            "guarded hook session upsert requires a nonempty actor nonce",
        ));
    }
    let active_turn_nonce = params.turn_start_nonce.map(str::to_owned);
    let status = Some(params.status.to_owned());
    let (_, id) = upsert_hook_session_pg(pool, params, None, Some(pin), None, None).await?;
    Ok(HookSessionActorPin::Existing {
        id,
        active_turn_nonce,
        status,
    })
}

#[derive(Clone, Debug)]
struct SessionEvidence {
    id: i64,
    session_key: String,
    provider: Option<String>,
    identity_kind: Option<String>,
    discord_token_hash: Option<String>,
    channel_id: Option<String>,
}

pub async fn upsert_hook_session_with_identity_pg(
    pool: &PgPool,
    params: HookSessionUpsert<'_>,
    identity: Option<CanonicalSessionIdentity<'_>>,
) -> Result<HookSessionUpsertOutcome, HookSessionUpsertError> {
    if identity.is_none() {
        return upsert_legacy_hook_session_pg(pool, params).await;
    }
    upsert_hook_session_pg(pool, params, identity, None, None, None)
        .await
        .map(|(outcome, _)| outcome)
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
    upsert_hook_session_pg(
        pool,
        params,
        identity,
        None,
        Some(expected_turn_nonce),
        None,
    )
    .await
    .map(|(outcome, _)| outcome)
}

async fn upsert_hook_session_pg(
    pool: &PgPool,
    params: HookSessionUpsert<'_>,
    identity: Option<CanonicalSessionIdentity<'_>>,
    actor_pin: Option<&HookSessionActorPin>,
    expected_terminal_nonce: Option<&str>,
    registration: Option<&RegistrationWitness<'_>>,
) -> Result<(HookSessionUpsertOutcome, i64), HookSessionUpsertError> {
    let mut tx = pool.begin().await.map_err(database_error)?;

    key_promotion::lock_locators(&mut tx, params.session_key, registration).await?;
    if let Some(identity) = identity {
        acquire_identity_lock(&mut tx, params.provider, identity).await?;
    }

    let exact = load_exact_key_for_update(&mut tx, params.session_key).await?;
    let alias = load_alias_for_update(&mut tx, params.session_key).await?;
    let canonical = match identity {
        Some(identity) if identity.kind == SessionIdentityKind::DiscordChannel => {
            load_canonical_for_update(&mut tx, params.provider, identity).await?
        }
        _ => None,
    };
    let promotion = match (identity, canonical.as_ref()) {
        (Some(identity), None) if identity.kind == SessionIdentityKind::DiscordChannel => {
            load_unique_legacy_candidate(&mut tx, params.provider, identity, false, true).await?
        }
        _ => None,
    };

    let is_alias = alias.is_some();
    let target = resolve_evidence(exact, alias, canonical, promotion)?;
    if let Some(witness) = registration {
        key_promotion::validate_registration(&mut tx, &params, identity, target.as_ref(), witness)
            .await?;
    }
    let expected_actor = match (actor_pin, target.as_ref()) {
        (None, _) | (Some(HookSessionActorPin::Missing), None) => None,
        (
            Some(HookSessionActorPin::Existing {
                id,
                active_turn_nonce,
                status,
            }),
            Some(target),
        ) if *id == target.id => Some((status.as_deref(), active_turn_nonce.as_deref())),
        _ => {
            return Err(conflict(
                SessionIdentityConflictKind::OwnershipMismatch,
                "hook session actor row changed after observation",
            ));
        }
    };
    let outcome = match target {
        Some(target) => {
            validate_target_identity(&target, params.provider, params.channel_id, identity)?;
            let alias_nonce = key_promotion::alias_nonce_fence(
                &mut tx,
                &target,
                &params,
                is_alias,
                actor_pin.is_some(),
                expected_terminal_nonce,
            )
            .await?;
            let applied = update_target(
                &mut tx,
                target.id,
                &params,
                identity,
                expected_actor,
                alias_nonce,
            )
            .await?;
            let session_key = if let Some(witness) = registration {
                key_promotion::promote_primary(&mut tx, &target, witness).await?
            } else {
                preserve_alias(&mut tx, params.session_key, target.id).await?;
                target.session_key
            };
            (
                HookSessionUpsertOutcome {
                    inserted: false,
                    session_key,
                    applied,
                },
                target.id,
            )
        }
        None if expected_terminal_nonce.is_some() => {
            return Err(conflict(
                SessionIdentityConflictKind::OwnershipMismatch,
                "terminal hook actor row no longer exists",
            ));
        }
        None => insert_target(&mut tx, &params, identity).await?,
    };

    tx.commit().await.map_err(database_error)?;
    Ok(outcome)
}

pub async fn resolve_session_key_pg(
    pool: &PgPool,
    session_key: &str,
) -> Result<Option<String>, HookSessionUpsertError> {
    resolve_session_key_with_identity_pg(pool, session_key, None, None).await
}

/// Resolve and lock an exact primary-or-alias locator inside the caller's
/// mutation transaction. Returning the durable row id keeps the subsequent
/// write pinned even if the primary locator changes after resolution.
pub(crate) async fn resolve_session_id_for_mutation_pg(
    tx: &mut Transaction<'_, Postgres>,
    session_key: &str,
) -> Result<Option<i64>, HookSessionUpsertError> {
    acquire_locator_lock(tx, session_key).await?;
    let exact = load_exact_key_for_update(tx, session_key).await?;
    let alias = load_alias_for_update(tx, session_key).await?;
    resolve_evidence(exact, alias, None, None).map(|target| target.map(|evidence| evidence.id))
}

pub async fn upsert_legacy_hook_session_pg(
    pool: &PgPool,
    params: HookSessionUpsert<'_>,
) -> Result<HookSessionUpsertOutcome, HookSessionUpsertError> {
    upsert_hook_session_pg(pool, params, None, None, None, None)
        .await
        .map(|(outcome, _)| outcome)
}

/// Resolve a runtime locator in compatibility order: exact current key, exact
/// alias, then the supplied ordinary Discord identity. All evidence must
/// converge on one durable row; precedence never permits conflicting evidence
/// to select a destructive target.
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

/// Converge exact locators and the canonical tuple through locked operational
/// promotion; a disconnected owner on another terminal yields to a lone operational row.
pub async fn resolve_session_row_pg(
    pool: &PgPool,
    session_key: Option<&str>,
    provider: Option<&str>,
    identity: Option<CanonicalSessionIdentity<'_>>,
) -> Result<Option<(i64, String)>, HookSessionUpsertError> {
    // Keep transactional resolver futures off callers' stacks.
    Box::pin(async move {
        if provider.is_none()
            || identity.is_none_or(|identity| identity.kind != SessionIdentityKind::DiscordChannel)
        {
            return read_resolved_row(pool, session_key, provider, identity).await;
        }
        let mut tx = pool.begin().await.map_err(database_error)?;
        if let (Some(provider), Some(identity)) = (provider, identity)
            && load_unique_legacy_candidate(&mut tx, provider, identity, true, false)
                .await
                .map_err(canonical_candidate_error)?
                .is_none()
        {
            // Reads without a promotion candidate must not block native row writers.
            let target =
                read_resolved_row(&mut *tx, session_key, Some(provider), Some(identity)).await?;
            tx.commit().await.map_err(database_error)?;
            return Ok(target);
        }
        if let Some(key) = session_key {
            acquire_locator_lock(&mut tx, key).await?;
        }
        if let (Some(provider), Some(identity)) = (provider, identity) {
            acquire_identity_lock(&mut tx, provider, identity).await?;
        }
        let (exact, alias) = match session_key {
            Some(key) => (
                load_exact_key_for_update(&mut tx, key).await?,
                load_alias_for_update(&mut tx, key).await?,
            ),
            None => (None, None),
        };
        let canonical = match (provider, identity) {
            (Some(provider), Some(identity))
                if identity.kind == SessionIdentityKind::DiscordChannel =>
            {
                load_canonical_for_update(&mut tx, provider, identity).await?
            }
            _ => None,
        };
        let target = resolve_evidence(exact, alias, canonical, None)?;
        tx.commit().await.map_err(database_error)?;
        Ok(target.map(|target| (target.id, target.session_key)))
    })
    .await
}

async fn read_resolved_row<'e>(
    executor: impl sqlx::Executor<'e, Database = Postgres>,
    session_key: Option<&str>,
    provider: Option<&str>,
    identity: Option<CanonicalSessionIdentity<'_>>,
) -> Result<Option<(i64, String)>, HookSessionUpsertError> {
    let rows = sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id
         FROM sessions WHERE session_key = $1
            OR id IN (SELECT session_id FROM session_key_aliases WHERE session_key = $1)
            OR ($5::TEXT = 'discord_channel' AND provider = $2
                AND discord_token_hash = $3 AND channel_id = $4
                AND identity_kind = 'discord_channel')",
    )
    .bind(session_key)
    .bind(provider)
    .bind(identity.map(|value| value.discord_token_hash))
    .bind(identity.map(|value| value.channel_id))
    .bind(identity.map(|value| value.kind.as_str()))
    .fetch_all(executor)
    .await
    .map_err(database_error)?;
    let mut target = None;
    for row in rows {
        target = resolve_evidence(target, Some(decode_evidence(row)?), None, None)?;
    }
    Ok(target.map(|target| (target.id, target.session_key)))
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

async fn load_exact_key_for_update(
    tx: &mut Transaction<'_, Postgres>,
    session_key: &str,
) -> Result<Option<SessionEvidence>, HookSessionUpsertError> {
    load_one_for_update(
        tx,
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id
         FROM sessions WHERE session_key = $1 FOR UPDATE",
        session_key,
    )
    .await
}

async fn load_alias_for_update(
    tx: &mut Transaction<'_, Postgres>,
    session_key: &str,
) -> Result<Option<SessionEvidence>, HookSessionUpsertError> {
    load_one_for_update(
        tx,
        "SELECT s.id, s.session_key, s.provider, s.identity_kind,
                s.discord_token_hash, s.channel_id
         FROM session_key_aliases a
         JOIN sessions s ON s.id = a.session_id
         WHERE a.session_key = $1
         FOR UPDATE OF a, s",
        session_key,
    )
    .await
}

async fn load_one_for_update(
    tx: &mut Transaction<'_, Postgres>,
    query: &'static str,
    session_key: &str,
) -> Result<Option<SessionEvidence>, HookSessionUpsertError> {
    sqlx::query(query)
        .bind(session_key)
        .fetch_optional(&mut **tx)
        .await
        .map_err(database_error)?
        .map(decode_evidence)
        .transpose()
}

async fn load_canonical_for_update(
    tx: &mut Transaction<'_, Postgres>,
    provider: &str,
    identity: CanonicalSessionIdentity<'_>,
) -> Result<Option<SessionEvidence>, HookSessionUpsertError> {
    let rows = sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id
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
    let owner = rows.into_iter().next().map(decode_evidence).transpose()?;
    let candidate = load_unique_legacy_candidate(tx, provider, identity, true, true)
        .await
        .map_err(canonical_candidate_error)?;
    let Some(mut candidate) = candidate else {
        return Ok(owner);
    };
    let records_absent: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM sessions
         WHERE id IN ($1, $2) AND hosted_execution IS NOT NULL)",
    )
    .bind(owner.as_ref().map(|owner| owner.id))
    .bind(candidate.id)
    .fetch_one(&mut **tx)
    .await
    .map_err(database_error)?;
    if !records_absent {
        return Err(conflict(
            SessionIdentityConflictKind::EvidenceDivergence,
            "automatic identity convergence requires absent hosted records",
        ));
    }
    if let Some(owner) = owner {
        let disconnected: bool = sqlx::query_scalar(
            "SELECT lower(COALESCE(status, '')) = 'disconnected' FROM sessions WHERE id = $1",
        )
        .bind(owner.id)
        .fetch_one(&mut **tx)
        .await
        .map_err(database_error)?;
        // A different host or, on the same host, a renamed tmux session is a distinct
        // terminal; two spellings of one host:tmux pair are not.
        let terminals = [owner.session_key.as_str(), candidate.session_key.as_str()].map(|key| {
            crate::domain::session_identity::SessionIdentity::parse(key).map(|parsed| {
                let host = parsed.host.to_ascii_lowercase();
                (host.trim_end_matches(".local").to_owned(), parsed.tmux_name)
            })
        });
        let moved = matches!(&terminals, [Some(old), Some(live)] if old != live);
        if !disconnected || !moved {
            return Err(conflict(
                SessionIdentityConflictKind::EvidenceDivergence,
                "canonical and legacy rows lack a disconnected handoff to another terminal",
            ));
        }
        // Release the old tuple before claiming it; both rows stay locked until commit.
        sqlx::query(
            "UPDATE sessions SET identity_kind = NULL, discord_token_hash = NULL WHERE id = $1",
        )
        .bind(owner.id)
        .execute(&mut **tx)
        .await
        .map_err(database_error)?;
    }
    sqlx::query("UPDATE sessions SET identity_kind = $2, discord_token_hash = $3 WHERE id = $1")
        .bind(candidate.id)
        .bind(identity.kind.as_str())
        .bind(identity.discord_token_hash)
        .execute(&mut **tx)
        .await
        .map_err(database_error)?;
    candidate.identity_kind = Some(identity.kind.as_str().to_owned());
    candidate.discord_token_hash = Some(identity.discord_token_hash.to_owned());
    Ok(Some(candidate))
}

fn canonical_candidate_error(error: HookSessionUpsertError) -> HookSessionUpsertError {
    match error.conflict_kind() {
        Some(SessionIdentityConflictKind::AmbiguousLegacy) => conflict(
            SessionIdentityConflictKind::EvidenceDivergence,
            "canonical identity has ambiguous operational legacy candidates",
        ),
        _ => error,
    }
}

async fn load_unique_legacy_candidate(
    tx: &mut Transaction<'_, Postgres>,
    provider: &str,
    identity: CanonicalSessionIdentity<'_>,
    operational_only: bool,
    lock_rows: bool,
) -> Result<Option<SessionEvidence>, HookSessionUpsertError> {
    let mut query = sqlx::QueryBuilder::<Postgres>::new(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id
         FROM sessions
         WHERE identity_kind IS NULL
           AND discord_token_hash IS NULL
           AND provider = $1
           AND channel_id = $2
           AND agentdesk_legacy_discord_locator_is_ordinary(session_key, $1, $3)
           AND (NOT $4 OR (closed_at IS NULL
               AND btrim(COALESCE(status, '')) <> ''
               AND lower(status) NOT IN ('disconnected', 'aborted')))",
    );
    if lock_rows {
        query.push(" FOR UPDATE");
    }
    let rows = query
        .build()
        .bind(provider)
        .bind(identity.channel_id)
        .bind(identity.discord_token_hash)
        .bind(operational_only)
        .fetch_all(&mut **tx)
        .await
        .map_err(database_error)?;

    match rows.len() {
        0 => Ok(None),
        1 => rows.into_iter().next().map(decode_evidence).transpose(),
        _ if operational_only => Err(conflict(
            SessionIdentityConflictKind::AmbiguousLegacy,
            "multiple operational session rows claim the canonical Discord identity",
        )),
        _ => {
            // Host-qualified legacy locators can leave one live row beside one
            // or more disconnected shells after a gateway moves machines. A
            // unique operational row is safe to promote; multiple operational
            // rows (or only disconnected rows) remain deliberately fail-closed.
            let operational_ids: Vec<i64> = sqlx::query_scalar(
                "SELECT id
                 FROM sessions
                 WHERE identity_kind IS NULL
                   AND discord_token_hash IS NULL
                   AND provider = $1
                   AND channel_id = $2
                   AND agentdesk_legacy_discord_locator_is_ordinary(session_key, $1, $3)
                   AND (
                       lower(COALESCE(status, '')) NOT IN ('disconnected', 'aborted')
                       OR active_dispatch_id IS NOT NULL
                       OR raw_provider_session_id IS NOT NULL
                       OR claude_session_id IS NOT NULL
                   )
                 FOR UPDATE",
            )
            .bind(provider)
            .bind(identity.channel_id)
            .bind(identity.discord_token_hash)
            .fetch_all(&mut **tx)
            .await
            .map_err(database_error)?;
            if operational_ids.len() == 1 {
                let survivor_id = operational_ids[0];
                for row in rows {
                    let evidence = decode_evidence(row)?;
                    if evidence.id == survivor_id {
                        return Ok(Some(evidence));
                    }
                }
                return Err(database_error(sqlx::Error::RowNotFound));
            }
            Err(conflict(
                SessionIdentityConflictKind::AmbiguousLegacy,
                "multiple legacy session rows claim the canonical Discord identity",
            ))
        }
    }
}

fn decode_evidence(row: sqlx::postgres::PgRow) -> Result<SessionEvidence, HookSessionUpsertError> {
    Ok(SessionEvidence {
        id: row.try_get("id").map_err(database_error)?,
        session_key: row.try_get("session_key").map_err(database_error)?,
        provider: row.try_get("provider").map_err(database_error)?,
        identity_kind: row.try_get("identity_kind").map_err(database_error)?,
        discord_token_hash: row.try_get("discord_token_hash").map_err(database_error)?,
        channel_id: row.try_get("channel_id").map_err(database_error)?,
    })
}

fn resolve_evidence(
    exact: Option<SessionEvidence>,
    alias: Option<SessionEvidence>,
    canonical: Option<SessionEvidence>,
    promotion: Option<SessionEvidence>,
) -> Result<Option<SessionEvidence>, HookSessionUpsertError> {
    let mut target: Option<SessionEvidence> = None;
    for evidence in [exact, alias, canonical, promotion].into_iter().flatten() {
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

    if identity.kind == SessionIdentityKind::ScheduledSnapshot {
        if target.identity_kind.as_deref() == Some(DISCORD_CHANNEL_KIND) {
            return Err(conflict(
                SessionIdentityConflictKind::OwnershipMismatch,
                "scheduled snapshot locator belongs to a Discord channel",
            ));
        }
        if target.identity_kind.as_deref() == Some(SCHEDULED_SNAPSHOT_KIND) {
            let matches = target.provider.as_deref() == Some(provider)
                && target.discord_token_hash.as_deref() == Some(identity.discord_token_hash)
                && target.channel_id.as_deref() == Some(identity.channel_id);
            return if matches {
                Ok(())
            } else {
                Err(conflict(
                    SessionIdentityConflictKind::OwnershipMismatch,
                    "scheduled snapshot row has conflicting ownership",
                ))
            };
        }
        let legacy_matches = target.identity_kind.is_none()
            && target.discord_token_hash.is_none()
            && target.provider.as_deref() == Some(provider)
            && target.channel_id.as_deref() == Some(identity.channel_id);
        return if legacy_matches {
            Ok(())
        } else {
            Err(conflict(
                SessionIdentityConflictKind::OwnershipMismatch,
                "scheduled snapshot row has conflicting ownership",
            ))
        };
    }

    let legacy_owner_matches = target.identity_kind.is_none()
        && target.discord_token_hash.is_none()
        && target.provider.as_deref() == Some(provider)
        && target.channel_id.as_deref() == Some(identity.channel_id);
    if legacy_owner_matches {
        return Ok(());
    }

    let matches = target.provider.as_deref() == Some(provider)
        && target.identity_kind.as_deref() == Some(identity.kind.as_str())
        && target.discord_token_hash.as_deref() == Some(identity.discord_token_hash)
        && target.channel_id.as_deref() == Some(identity.channel_id);
    if matches {
        Ok(())
    } else {
        Err(conflict(
            SessionIdentityConflictKind::OwnershipMismatch,
            "legacy session row has conflicting Discord ownership",
        ))
    }
}

async fn preserve_alias(
    tx: &mut Transaction<'_, Postgres>,
    session_key: &str,
    session_id: i64,
) -> Result<(), HookSessionUpsertError> {
    let primary_id = sqlx::query_scalar::<_, i64>("SELECT id FROM sessions WHERE session_key = $1")
        .bind(session_key)
        .fetch_optional(&mut **tx)
        .await
        .map_err(database_error)?;
    if let Some(primary_id) = primary_id {
        if primary_id != session_id {
            return Err(conflict(
                SessionIdentityConflictKind::OwnershipMismatch,
                "session locator is owned by another row",
            ));
        }
        return Ok(());
    }

    let alias_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO session_key_aliases (session_key, session_id)
         VALUES ($1, $2)
         ON CONFLICT (session_key) DO UPDATE
         SET session_id = session_key_aliases.session_id
         RETURNING session_id",
    )
    .bind(session_key)
    .bind(session_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(classify_write_error)?;
    if alias_id != session_id {
        return Err(conflict(
            SessionIdentityConflictKind::OwnershipMismatch,
            "session alias is owned by another row",
        ));
    }
    Ok(())
}

async fn update_target(
    tx: &mut Transaction<'_, Postgres>,
    session_id: i64,
    params: &HookSessionUpsert<'_>,
    identity: Option<CanonicalSessionIdentity<'_>>,
    expected_actor: Option<(Option<&str>, Option<&str>)>,
    expected_terminal_nonce: Option<&str>,
) -> Result<bool, HookSessionUpsertError> {
    // Recheck background occupancy under the parent lock so a late terminal
    // publication cannot restore awaiting_bg after the last child closed.
    let terminal_actor_fenced = expected_terminal_nonce.is_some();
    let fenced = expected_actor.is_some() || terminal_actor_fenced;
    let (status, reported) = (params.status, params.active_dispatch_id);
    let active_dispatch_id = match active_dispatch_fence::screen_reported_dispatch(
        tx, session_id, status, reported, fenced,
    )
    .await?
    {
        SlotDecision::Write(dispatch_id) => dispatch_id,
        SlotDecision::SkipRow => {
            // A fenced write the row no longer matches stays a 409 even when its slot also lost.
            if fenced
                && !active_dispatch_fence::fence_still_matches(
                    tx,
                    session_id,
                    status,
                    params.turn_start_nonce,
                    expected_actor,
                    expected_terminal_nonce,
                )
                .await?
            {
                return Err(actor_state_changed());
            }
            return Ok(false);
        }
    };
    let updated = sqlx::query(concat!(
        "UPDATE sessions SET
            status = CASE
              WHEN lower($2) = 'awaiting_bg'
               AND COALESCE(active_children, 0) = 0
               AND NOT EXISTS (
                   SELECT 1 FROM sessions child
                    WHERE child.parent_session_id = sessions.id
                      AND child.closed_at IS NULL
               )
              THEN 'idle'
              ELSE $2
            END,
            instance_id = COALESCE(NULLIF(BTRIM($3), ''), instance_id),
            provider = $4,
            session_info = COALESCE($5, session_info),
            model = COALESCE($6, model),
            tokens = CASE WHEN $7 IS NOT NULL THEN $7 ELSE tokens END,
            tokens_updated_at = CASE WHEN $7 IS NOT NULL THEN NOW() ELSE tokens_updated_at END,
            cwd = COALESCE($8, cwd),
            active_dispatch_id = CASE
              WHEN lower($2) IN ('disconnected', 'aborted') THEN NULL
              WHEN $9 IS NOT NULL THEN $9
              ELSE active_dispatch_id
            END,
            agent_id = COALESCE(NULLIF(BTRIM($10), ''), NULLIF(BTRIM(agent_id), '')),
            thread_channel_id = COALESCE($11, thread_channel_id),
            channel_id = COALESCE($12, channel_id),
            identity_kind = COALESCE($13, identity_kind),
            discord_token_hash = COALESCE($14, discord_token_hash),
            claude_session_id = COALESCE($15, claude_session_id),
            claude_session_id_recorded_at = CASE
              WHEN $15 IS NULL THEN claude_session_id_recorded_at
              WHEN claude_session_id IS DISTINCT FROM $15 THEN NOW()
              ELSE COALESCE(claude_session_id_recorded_at, NOW())
            END,
            raw_provider_session_id = COALESCE($16, raw_provider_session_id),
            active_turn_nonce = COALESCE($17, active_turn_nonce),
            dispatched_origin_turn_nonce = CASE
              WHEN $17 IS NULL THEN dispatched_origin_turn_nonce
              WHEN $18 THEN $17
              ELSE NULL
            END,
            last_heartbeat = NOW()
         WHERE id = $1 AND (NOT $19 OR (
             active_turn_nonce IS NOT DISTINCT FROM $20 AND status IS NOT DISTINCT FROM $21))
           AND (NOT $22 OR active_turn_nonce IS NOT DISTINCT FROM $23)
           AND ",
        retired_revival_fence!()
    ))
    .bind(session_id)
    .bind(params.status)
    .bind(params.instance_id)
    .bind(params.provider)
    .bind(params.session_info)
    .bind(params.model)
    .bind(params.tokens)
    .bind(params.cwd)
    .bind(active_dispatch_id)
    .bind(params.agent_id)
    .bind(params.thread_channel_id)
    .bind(params.channel_id)
    .bind(identity.map(|value| value.kind.as_str()))
    .bind(identity.map(|value| value.discord_token_hash))
    .bind(params.claude_session_id)
    .bind(params.raw_provider_session_id)
    .bind(params.turn_start_nonce)
    .bind(params.dispatched_origin)
    .bind(expected_actor.is_some())
    .bind(expected_actor.and_then(|(_, nonce)| nonce))
    .bind(expected_actor.and_then(|(status, _)| status))
    .bind(terminal_actor_fenced)
    .bind(expected_terminal_nonce)
    .execute(&mut **tx)
    .await
    .map_err(database_error)?;
    if fenced && updated.rows_affected() != 1 {
        return Err(actor_state_changed());
    }
    Ok(updated.rows_affected() == 1)
}

fn actor_state_changed() -> HookSessionUpsertError {
    conflict(
        SessionIdentityConflictKind::OwnershipMismatch,
        "hook session actor state changed after observation",
    )
}

async fn insert_target(
    tx: &mut Transaction<'_, Postgres>,
    params: &HookSessionUpsert<'_>,
    identity: Option<CanonicalSessionIdentity<'_>>,
) -> Result<(HookSessionUpsertOutcome, i64), HookSessionUpsertError> {
    let inserted = sqlx::query_scalar::<_, i64>(
        "INSERT INTO sessions (
            session_key, instance_id, agent_id, provider, status, session_info,
            model, tokens, tokens_updated_at, cwd, active_dispatch_id,
            thread_channel_id, channel_id, identity_kind, discord_token_hash,
            claude_session_id, raw_provider_session_id, active_turn_nonce,
            dispatched_origin_turn_nonce, claude_session_id_recorded_at, last_heartbeat
         ) VALUES (
            $1, $2, $3, $4, $5, $6, $7, COALESCE($8, 0),
            CASE WHEN $8 IS NOT NULL THEN NOW() ELSE NULL END,
            $9, $10, $11, $12, $13, $14, $15, $16, $17,
            CASE WHEN $18 THEN $17 ELSE NULL END,
            CASE WHEN NULLIF(BTRIM($15), '') IS NOT NULL THEN NOW() ELSE NULL END,
            NOW()
         )
         RETURNING id",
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
    // A release names its dispatch only to be screened; a new row never records it.
    .bind(
        params
            .active_dispatch_id
            .filter(|_| crate::db::session_status::is_live_status(params.status)),
    )
    .bind(params.thread_channel_id)
    .bind(params.channel_id)
    .bind(identity.map(|value| value.kind.as_str()))
    .bind(identity.map(|value| value.discord_token_hash))
    .bind(params.claude_session_id)
    .bind(params.raw_provider_session_id)
    .bind(params.turn_start_nonce)
    .bind(params.dispatched_origin)
    .fetch_one(&mut **tx)
    .await
    .map_err(classify_write_error)?;

    preserve_alias(tx, params.session_key, inserted).await?;
    Ok((
        HookSessionUpsertOutcome {
            inserted: true,
            session_key: params.session_key.to_string(),
            applied: true,
        },
        inserted,
    ))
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
    use super::{
        HookSessionUpsertError, SessionEvidence, SessionIdentityKind, resolve_evidence,
        validate_target_identity,
    };

    fn evidence(id: i64, key: &str) -> SessionEvidence {
        SessionEvidence {
            id,
            session_key: key.to_string(),
            provider: None,
            identity_kind: None,
            discord_token_hash: None,
            channel_id: None,
        }
    }

    #[test]
    fn resolver_order_accepts_matching_exact_alias_and_canonical_evidence() {
        let resolved = resolve_evidence(
            Some(evidence(7, "current")),
            Some(evidence(7, "current")),
            Some(evidence(7, "current")),
            None,
        );
        assert!(matches!(resolved, Ok(Some(row)) if row.id == 7));
    }

    #[test]
    fn resolver_fails_closed_when_evidence_disagrees() {
        let error = resolve_evidence(
            Some(evidence(7, "current")),
            Some(evidence(8, "other")),
            None,
            None,
        );
        assert!(matches!(error, Err(HookSessionUpsertError::Conflict(_))));
    }

    #[test]
    fn old_body_cannot_reassign_an_existing_locator() {
        let mut target = evidence(7, "legacy");
        target.provider = Some("claude".to_string());
        target.channel_id = Some("123".to_string());

        assert!(validate_target_identity(&target, "claude", Some("123"), None).is_ok());
        assert!(matches!(
            validate_target_identity(&target, "codex", Some("123"), None),
            Err(HookSessionUpsertError::Conflict(_))
        ));
        assert!(matches!(
            validate_target_identity(&target, "claude", Some("999"), None),
            Err(HookSessionUpsertError::Conflict(_))
        ));
    }

    #[test]
    fn safe_legacy_promotion_requires_empty_identity_evidence() {
        let mut target = evidence(7, "legacy");
        target.provider = Some("claude".to_string());
        target.channel_id = Some("123".to_string());
        let identity = super::CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: "discord_0123456789abcdef",
            channel_id: "123",
        };
        assert!(validate_target_identity(&target, "claude", Some("123"), Some(identity)).is_ok());

        let mut conflicting = target;
        conflicting.channel_id = Some("999".to_string());
        assert!(matches!(
            validate_target_identity(&conflicting, "claude", Some("123"), Some(identity)),
            Err(HookSessionUpsertError::Conflict(_))
        ));
    }
}

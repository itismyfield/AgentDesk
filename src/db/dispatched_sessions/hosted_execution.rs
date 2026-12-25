//! Session-lifetime hosted execution record in `sessions.hosted_execution`; writes CAS the
//! exact value last read. Ordinary cleanup deletes a row only through [`CleanupRow::record_deletable`].
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashMap;

use serde_json::Value;
use sqlx::postgres::{PgArguments, PgRow};
use sqlx::query::Query;
use sqlx::{PgPool, Postgres, Row, Transaction};

use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityConflictKind, SessionIdentityKind, moved_terminal,
    open_operational_row, ordinary_legacy_row, resolve_session_row_pg,
};

#[path = "hosted_execution/derive.rs"]
pub mod derive;
#[path = "hosted_execution/external.rs"]
pub mod external;
#[path = "hosted_execution/http_force.rs"]
pub mod http_force;
#[path = "hosted_execution/record.rs"]
pub mod record;
#[path = "hosted_execution/resume_plan.rs"]
pub mod resume_plan;
pub use record::*;

pub(super) const UNOCCUPIED: &str = "s.status IN ('idle', 'disconnected', 'aborted')
    AND COALESCE(s.active_children, 0) = 0
    AND NOT EXISTS (SELECT 1 FROM sessions child WHERE child.parent_session_id = s.id AND child.closed_at IS NULL)";

pub(super) const ROUTINE_THREAD_PROVENANCE: &str = "(
    s.hosted_execution->'owner'->>'channel_id' = s.channel_id
    AND s.thread_channel_id = s.channel_id
    AND SUBSTRING(BTRIM(s.session_key) FROM '-t([0-9]{15,})(?:-dev)?$') = s.channel_id
    AND EXISTS (
        SELECT 1 FROM routines routine
        JOIN routine_runs run ON run.routine_id = routine.id
        WHERE routine.agent_id = s.agent_id
          AND run.status = 'succeeded' AND run.action = 'agent'
          AND run.result_json->>'reason' = 'input_enqueued'
          AND run.result_json->>'agent_id' = s.agent_id
          AND run.result_json->>'provider' = s.provider
          AND run.result_json->>'input_thread_id' = s.channel_id
    )
)";

pub fn idle_cleanup_minutes_sql() -> String {
    format!("CASE WHEN {ROUTINE_THREAD_PROVENANCE} THEN 60 ELSE $1::text::numeric END")
}

/// One row's record as read; the raw value is the CAS expectation for the next write.
#[derive(Debug, Clone)]
pub struct HostedObservation {
    session_id: i64,
    session_key: Option<String>,
    raw: Option<Value>,
    pub record: HostedRecord,
    /// The row's `status` from the same read; equality sees only [`Self::legacy_disconnected`].
    status: Option<String>,
}

impl PartialEq for HostedObservation {
    fn eq(&self, other: &Self) -> bool {
        fn key(o: &HostedObservation) -> (i64, &Option<Value>, &HostedRecord, bool) {
            (o.session_id, &o.raw, &o.record, o.legacy_disconnected())
        }
        key(self) == key(other)
    }
}

impl HostedObservation {
    pub fn session_id(&self) -> i64 {
        self.session_id
    }

    pub fn session_key(&self) -> Option<&str> {
        self.session_key.as_deref()
    }

    /// A pre-hosting row whose session was last reported disconnected.
    pub fn legacy_disconnected(&self) -> bool {
        self.record == HostedRecord::Legacy && self.status.as_deref() == Some("disconnected")
    }

    pub async fn reread_live_pg(
        &self,
        pool: &PgPool,
        owner: &HostedOwner,
        execution_nonce: &str,
    ) -> Option<Self> {
        let HostedLookup::Found(fresh) =
            load_hosted_row_pg(pool, self.session_id, None, None).await
        else {
            return None;
        };
        same_execution(&fresh.record, owner, execution_nonce)
            .is_ok_and(|current| current.state != HostedState::Retired)
            .then_some(fresh)
    }

    pub async fn provider_session_ids(
        &self,
        pool: &PgPool,
    ) -> Result<Option<super::ProviderSessionIds>, String> {
        let (Some(raw), HostedRecord::Known(record)) = (&self.raw, &self.record) else {
            return Ok(None);
        };
        super::provider_session_selector::load_for_hosted_execution_pg(
            pool,
            self.session_id,
            raw,
            &record.owner,
        )
        .await
    }

    pub async fn turn_nonce(&self, pool: &PgPool) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT active_turn_nonce FROM sessions WHERE id = $1 AND hosted_execution = $2",
        )
        .bind(self.session_id)
        .bind(&self.raw)
        .fetch_one(pool)
        .await
    }

    /// Test seam: an observation as a row read would produce it, CAS value included.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(session_id: i64, raw: Option<Value>) -> Self {
        let record = HostedRecord::decode(raw.as_ref());
        Self {
            session_id,
            session_key: None,
            raw,
            record,
            status: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum HostedLookupKey<'a> {
    /// Full primary or alias session key.
    SessionKey(&'a str),
    /// The same row and owner already resolved by the session output route.
    OutputRow {
        id: i64,
        session_key: &'a str,
        instance_id: Option<&'a str>,
    },
    Canonical {
        provider: &'a str,
        identity: CanonicalSessionIdentity<'a>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum HostedLookup {
    Found(HostedObservation),
    Missing,
    /// Incomplete key or database failure; never a legacy answer.
    Unknown(String),
    Conflict(SessionIdentityConflictKind),
}

/// Resolve exactly one sessions row by full key or exact canonical tuple, then read its record.
pub async fn load_hosted_execution_pg(pool: &PgPool, key: HostedLookupKey<'_>) -> HostedLookup {
    let resolved = match key {
        HostedLookupKey::OutputRow {
            id,
            session_key,
            instance_id,
        } => return load_hosted_row_pg(pool, id, Some(session_key), instance_id).await,
        HostedLookupKey::SessionKey(session_key) if filled(&[session_key]) => {
            resolve_session_row_pg(pool, Some(session_key), None, None).await
        }
        HostedLookupKey::Canonical { provider, identity }
            if identity.kind == SessionIdentityKind::DiscordChannel
                && filled(&[provider, identity.discord_token_hash, identity.channel_id]) =>
        {
            resolve_session_row_pg(pool, None, Some(provider), Some(identity)).await
        }
        _ => return HostedLookup::Unknown("incomplete hosted execution lookup key".to_string()),
    };
    let session_id = match resolved {
        Ok(Some((id, _))) => id,
        Ok(None) => return HostedLookup::Missing,
        Err(error) => {
            return error.conflict_kind().map_or_else(
                || HostedLookup::Unknown(format!("{error:?}")),
                HostedLookup::Conflict,
            );
        }
    };
    load_hosted_row_pg(pool, session_id, None, None).await
}

pub async fn load_channel_hosted_executions_pg(
    pool: &PgPool,
    provider: &str,
    token_hash: &str,
    channels: &[u64],
) -> HashMap<u64, HostedLookup> {
    if channels.is_empty() {
        return HashMap::new();
    }
    let all_unknown = |detail: String| {
        let unknown = |channel: &u64| (*channel, HostedLookup::Unknown(detail.clone()));
        channels.iter().map(unknown).collect()
    };
    if !filled(&[provider, token_hash]) {
        return all_unknown("incomplete hosted execution lookup key".to_string());
    }
    let keys: Vec<String> = channels.iter().map(u64::to_string).collect();
    let rows = sqlx::query(concat!(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id,
                hosted_execution, status, FALSE AS legacy
         FROM sessions
         WHERE identity_kind = 'discord_channel' AND provider = $1
           AND discord_token_hash = $3 AND channel_id = ANY($2)
         UNION ALL
         SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id,
                hosted_execution, status, TRUE AS legacy
         FROM sessions
         WHERE channel_id = ANY($2) AND ",
        ordinary_legacy_row!(),
        " AND ",
        open_operational_row!(),
    ))
    .bind(provider)
    .bind(&keys)
    .bind(token_hash)
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return all_unknown(format!("load channel hosted executions: {error}")),
    };
    let mut claims: HashMap<String, Vec<PgRow>> = HashMap::new();
    for row in rows {
        match row.try_get("channel_id") {
            Ok(key) => claims.entry(key).or_default().push(row),
            Err(error) => return all_unknown(format!("decode hosted execution: {error}")),
        }
    }
    let verdict = |(channel, key): (&u64, &String)| {
        let rows = claims.get(key).map(Vec::as_slice).unwrap_or_default();
        let lookup = HostedLookup::from_channel_rows(rows).unwrap_or_else(|error| {
            HostedLookup::Unknown(format!("decode hosted execution: {error}"))
        });
        (*channel, lookup)
    };
    channels.iter().zip(&keys).map(verdict).collect()
}

async fn load_hosted_row_pg(
    pool: &PgPool,
    session_id: i64,
    session_key: Option<&str>,
    instance_id: Option<&str>,
) -> HostedLookup {
    let row = sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id, hosted_execution, status
         FROM sessions WHERE id = $1
           AND ($2::text IS NULL OR (session_key = $2 AND instance_id IS NOT DISTINCT FROM $3))",
    )
    .bind(session_id)
    .bind(session_key)
    .bind(instance_id)
    .fetch_optional(pool)
    .await;
    let row = match row {
        Ok(Some(row)) => row,
        Ok(None) => return HostedLookup::Missing,
        Err(error) => return HostedLookup::Unknown(format!("load hosted execution: {error}")),
    };
    HostedLookup::from_session_row(&row)
}

impl HostedLookup {
    pub fn from_session_row(row: &PgRow) -> Self {
        Self::decode_session_row(row)
            .unwrap_or_else(|error| Self::Unknown(format!("decode hosted execution: {error}")))
    }

    fn from_channel_rows(rows: &[PgRow]) -> Result<Self, sqlx::Error> {
        const DIVERGENT: HostedLookup =
            HostedLookup::Conflict(SessionIdentityConflictKind::EvidenceDivergence);
        let (mut owner, mut legacy) = (None, None);
        for row in rows {
            let claim = if row.try_get("legacy")? {
                &mut legacy
            } else {
                &mut owner
            };
            if claim.replace(row).is_some() {
                return Ok(DIVERGENT);
            }
        }
        let Some(live) = legacy else {
            return owner.map_or(Ok(Self::Missing), Self::decode_session_row);
        };
        for row in rows {
            if row
                .try_get::<Option<Value>, _>("hosted_execution")?
                .is_some()
            {
                return Ok(DIVERGENT);
            }
        }
        if let Some(owner) = owner {
            let status: Option<String> = owner.try_get("status")?;
            let disconnected = status.is_some_and(|s| s.eq_ignore_ascii_case("disconnected"));
            if !disconnected
                || !moved_terminal(owner.try_get("session_key")?, live.try_get("session_key")?)
            {
                return Ok(DIVERGENT);
            }
        }
        Self::decode_session_row(live)
    }

    fn decode_session_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        let identity: [Option<String>; 4] = [
            row.try_get("provider")?,
            row.try_get("identity_kind")?,
            row.try_get("discord_token_hash")?,
            row.try_get("channel_id")?,
        ];
        let raw: Option<Value> = row.try_get("hosted_execution")?;
        let record = HostedRecord::decode(raw.as_ref());
        if let HostedRecord::Known(known) = &record
            && !owner_matches_row(&known.owner, &identity)
        {
            return Ok(Self::Conflict(
                SessionIdentityConflictKind::OwnershipMismatch,
            ));
        }
        Ok(Self::Found(HostedObservation {
            session_id: row.try_get("id")?,
            session_key: row.try_get("session_key")?,
            raw,
            record,
            status: row.try_get("status")?,
        }))
    }
}

/// The record states of a live execution.
pub const LIVE: &[&str] = &["pending", "bound"];

pub async fn list_local_rows_pg(
    pool: &PgPool,
    node: &str,
    hosts: &[&str],
    states: &[&str],
) -> Result<Vec<HostedObservation>, String> {
    let rows = sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id, hosted_execution
         FROM sessions
         WHERE hosted_execution->'location'->>'host' = ANY($1)
           AND hosted_execution->'location'->>'execution_node' = $2
           AND hosted_execution->>'state' = ANY($3)
         ORDER BY id",
    )
    .bind(hosts)
    .bind(node)
    .bind(states)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("list hosted rows: {error}"))?;
    let listed = rows.iter().map(observe_listed).collect::<Result<_, _>>();
    listed.map_err(|error| format!("decode hosted rows: {error}"))
}

/// Every Pending row owned by `node` whose launch recorded no pane yet.
pub async fn list_local_unplaced_pending_pg(
    pool: &PgPool,
    node: &str,
) -> Result<Vec<HostedObservation>, String> {
    let rows = sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id, hosted_execution
         FROM sessions
         WHERE hosted_execution->>'state' = 'pending'
           AND jsonb_typeof(hosted_execution->'location') = 'null'
           AND hosted_execution->'owner'->>'owner_node' = $1
         ORDER BY id",
    )
    .bind(node)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("list unplaced herdr rows: {error}"))?;
    let listed = rows.iter().map(observe_listed).collect::<Result<_, _>>();
    listed.map_err(|error| format!("decode unplaced herdr rows: {error}"))
}

#[cfg(unix)]
pub async fn lock_idle_workspace_channel(
    connection: &mut sqlx::PgConnection,
    channel: &str,
) -> Result<(Vec<(HostedRecord, bool)>, bool), sqlx::Error> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id, hosted_execution,
                {ROUTINE_THREAD_PROVENANCE} IS TRUE AS routine,
                ({UNOCCUPIED}) IS TRUE AS unoccupied
         FROM sessions s WHERE channel_id = $1 OR thread_channel_id = $1
         ORDER BY id FOR UPDATE OF s NOWAIT"
    )))
    .bind(channel)
    .fetch_all(connection)
    .await?;
    let mut busy = false;
    let mut records = Vec::new();
    for row in &rows {
        let routine = row.try_get("routine")?;
        busy |= routine && !row.try_get::<bool, _>("unoccupied")?;
        records.push((observe_listed(row)?.record, routine));
    }
    Ok((records, busy))
}

/// A listed row's record; one naming another owner than its row reads as Unknown.
fn observe_listed(row: &PgRow) -> Result<HostedObservation, sqlx::Error> {
    let identity: [Option<String>; 4] = [
        row.try_get("provider")?,
        row.try_get("identity_kind")?,
        row.try_get("discord_token_hash")?,
        row.try_get("channel_id")?,
    ];
    let raw: Option<Value> = row.try_get("hosted_execution")?;
    let record = match HostedRecord::decode(raw.as_ref()) {
        HostedRecord::Known(known) if !owner_matches_row(&known.owner, &identity) => {
            HostedRecord::Unknown(raw.clone().unwrap_or_default())
        }
        record => record,
    };
    Ok(HostedObservation {
        session_id: row.try_get("id")?,
        session_key: row.try_get("session_key")?,
        raw,
        record,
        status: None,
    })
}

fn owner_matches_row(owner: &HostedOwner, identity: &[Option<String>; 4]) -> bool {
    let expected = [
        owner.provider.as_str(),
        SessionIdentityKind::DiscordChannel.as_str(),
        owner.discord_token_hash.as_str(),
        owner.channel_id.as_str(),
    ];
    identity
        .iter()
        .zip(expected)
        .all(|(column, value)| column.as_deref() == Some(value))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostedCasOutcome {
    Written,
    /// The row, its canonical identity or its record changed since the observation.
    Stale,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HostedTransitionError {
    UnknownRecord,
    NotAllowed(Option<HostedState>),
    NonceMismatch,
    OwnerMismatch,
    /// Stored location or expected execution differs from the value offered.
    ExpectedOverwrite,
    ExternalOwned,
    Incomplete,
    Database(String),
}

/// Install a new incarnation's Pending record over a legacy row or a retired older nonce.
pub async fn install_pending_pg(
    pool: &PgPool,
    observed: &HostedObservation,
    next: HostedExecution,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    let next = plan_install(&observed.record, next)?;
    compare_and_set_pg(pool, observed, &next, None).await
}

/// Fill the pane location the create call answered with, only for the same Pending nonce.
pub(crate) async fn record_pane_location_pg(
    pool: &PgPool,
    observed: &HostedObservation,
    owner: &HostedOwner,
    execution_nonce: &str,
    location: HostedLocation,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    let next = plan_fill(&observed.record, owner, execution_nonce, location, None)?;
    compare_and_set_pg(pool, observed, &next, None).await
}

/// Fill the pane location and launch evidence once, only for the same Pending nonce.
pub async fn record_launch_evidence_pg(
    pool: &PgPool,
    observed: &HostedObservation,
    owner: &HostedOwner,
    execution_nonce: &str,
    location: HostedLocation,
    expected: ExpectedExecution,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    let next = plan_fill(
        &observed.record,
        owner,
        execution_nonce,
        location,
        Some(expected),
    )?;
    compare_and_set_pg(pool, observed, &next, None).await
}

/// Pending with complete launch evidence becomes Bound for the same nonce.
pub async fn bind_pg(
    pool: &PgPool,
    observed: &HostedObservation,
    owner: &HostedOwner,
    execution_nonce: &str,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    bind_published_source_pg(pool, observed, owner, execution_nonce, None).await
}

pub type BoundSource<'a> = (&'a str, &'a std::path::Path, (u64, u64));

pub(super) async fn set_selector(
    executor: impl sqlx::PgExecutor<'_>,
    session_row_id: i64,
    session: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE sessions
         SET claude_session_id = $2, raw_provider_session_id = $2,
             claude_session_id_recorded_at = NOW()
         WHERE id = $1
           AND (claude_session_id, raw_provider_session_id) IS DISTINCT FROM ($2, $2)
           AND NOT COALESCE(provider_resume_fence->>'execution_nonce'
                            = hosted_execution->>'execution_nonce', FALSE)",
    )
    .bind(session_row_id)
    .bind(session)
    .execute(executor)
    .await
    .map(drop)
}

pub async fn bind_published_source_pg(
    pool: &PgPool,
    observed: &HostedObservation,
    owner: &HostedOwner,
    execution_nonce: &str,
    source: Option<BoundSource<'_>>,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    let next = plan_state_change(&observed.record, owner, execution_nonce, HostedState::Bound)?;
    let (mut tx, clear) =
        crate::db::session_transcripts::channel_clear_fence_tx(pool, &owner.channel_id)
            .await
            .map_err(|error| HostedTransitionError::Database(error.to_string()))?;
    let database = |error: sqlx::Error| HostedTransitionError::Database(error.to_string());
    if compare_and_set_pg(&mut *tx, observed, &next, None).await? != HostedCasOutcome::Written
        || !resume_plan::complete_operator_bind_pg(
            &mut tx,
            observed.session_id,
            execution_nonce,
            clear.generation,
            source,
        )
        .await
        .map_err(database)?
    {
        return Ok(HostedCasOutcome::Stale);
    }
    if let Some((session, ..)) = source {
        set_selector(&mut *tx, observed.session_id, session)
            .await
            .map_err(database)?;
    }
    tx.commit().await.map_err(database)?;
    Ok(HostedCasOutcome::Written)
}

/// Retire the confirmed-ended execution of this nonce; any other nonce is refused.
pub async fn retire_pg<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    observed: &HostedObservation,
    owner: &HostedOwner,
    execution_nonce: &str,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    retire_turn_pg(executor, observed, owner, execution_nonce, None).await
}

pub async fn retire_turn_pg<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    observed: &HostedObservation,
    owner: &HostedOwner,
    execution_nonce: &str,
    ended_dispatch: Option<Option<&str>>,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    let next = plan_state_change(
        &observed.record,
        owner,
        execution_nonce,
        HostedState::Retired,
    )?;
    compare_and_set_pg(executor, observed, &next, ended_dispatch).await
}

fn plan_install(
    current: &HostedRecord,
    next: HostedExecution,
) -> Result<HostedExecution, HostedTransitionError> {
    match current {
        HostedRecord::Unknown(_) => return Err(HostedTransitionError::UnknownRecord),
        HostedRecord::Known(old) if old.external().is_some() => {
            return Err(HostedTransitionError::ExternalOwned);
        }
        HostedRecord::Known(old) if old.state != HostedState::Retired => {
            return Err(HostedTransitionError::NotAllowed(Some(old.state)));
        }
        HostedRecord::Known(old) if old.execution_nonce == next.execution_nonce => {
            return Err(HostedTransitionError::NonceMismatch);
        }
        HostedRecord::Known(_) | HostedRecord::Legacy => {}
    }
    let fresh =
        next.state == HostedState::Pending && next.location.is_none() && next.expected.is_none();
    if !fresh || !next.is_consistent() {
        return Err(HostedTransitionError::Incomplete);
    }
    Ok(next)
}

fn same_execution<'a>(
    current: &'a HostedRecord,
    owner: &HostedOwner,
    execution_nonce: &str,
) -> Result<&'a HostedExecution, HostedTransitionError> {
    let current = match current {
        HostedRecord::Known(current) => current,
        HostedRecord::Legacy => return Err(HostedTransitionError::NotAllowed(None)),
        HostedRecord::Unknown(_) => return Err(HostedTransitionError::UnknownRecord),
    };
    if current.owner != *owner {
        return Err(HostedTransitionError::OwnerMismatch);
    }
    if current.execution_nonce != execution_nonce {
        return Err(HostedTransitionError::NonceMismatch);
    }
    Ok(current)
}

fn plan_fill(
    current: &HostedRecord,
    owner: &HostedOwner,
    execution_nonce: &str,
    location: HostedLocation,
    expected: Option<ExpectedExecution>,
) -> Result<HostedExecution, HostedTransitionError> {
    let current = same_execution(current, owner, execution_nonce)?;
    if current.state != HostedState::Pending {
        return Err(HostedTransitionError::NotAllowed(Some(current.state)));
    }
    let mut next = current.clone();
    fill_once(&mut next.location, location)?;
    if let Some(expected) = expected {
        fill_once(&mut next.expected, expected)?;
    }
    Ok(next)
}

fn fill_once<T: PartialEq>(slot: &mut Option<T>, value: T) -> Result<(), HostedTransitionError> {
    match slot {
        Some(stored) if *stored != value => Err(HostedTransitionError::ExpectedOverwrite),
        Some(_) => Ok(()),
        None => {
            *slot = Some(value);
            Ok(())
        }
    }
}

fn plan_state_change(
    current: &HostedRecord,
    owner: &HostedOwner,
    execution_nonce: &str,
    target: HostedState,
) -> Result<HostedExecution, HostedTransitionError> {
    let current = same_execution(current, owner, execution_nonce)?;
    if current.external().is_some() {
        return Err(HostedTransitionError::ExternalOwned);
    }
    let allowed = match target {
        HostedState::Bound => current.state == HostedState::Pending,
        HostedState::Retired => current.state != HostedState::Retired,
        HostedState::Pending => false,
    };
    if !allowed {
        return Err(HostedTransitionError::NotAllowed(Some(current.state)));
    }
    let next = HostedExecution {
        state: target,
        ..current.clone()
    };
    if !next.is_consistent() {
        return Err(HostedTransitionError::Incomplete);
    }
    Ok(next)
}

/// Single-statement CAS on row id, canonical identity and the observed value's jsonb text,
/// so a numerically equal respelling the decoder reads differently counts as a change.
async fn compare_and_set_pg<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    observed: &HostedObservation,
    next: &HostedExecution,
    ended_dispatch: Option<Option<&str>>,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    // A write that would decode as Unknown would strand the row, so it never lands.
    if !next.is_consistent() {
        return Err(HostedTransitionError::Incomplete);
    }
    let payload = serde_json::to_value(next).map_err(|error| {
        HostedTransitionError::Database(format!("encode hosted execution: {error}"))
    })?;
    let updated = sqlx::query(
        "UPDATE sessions SET hosted_execution = $2, (status, active_dispatch_id) = (
            SELECT CASE WHEN terminal THEN 'disconnected' ELSE sessions.status END,
                   CASE WHEN terminal THEN NULL ELSE sessions.active_dispatch_id END
            FROM (SELECT $7::BOOLEAN AND (active_dispatch_id IS NULL OR active_dispatch_id = $8::TEXT)
                AND NOT replay_session_held(current_replay_receipt_id, active_dispatch_id)
                AS terminal) AS ended_actor
         ) WHERE id = $1
           AND hosted_execution::TEXT IS NOT DISTINCT FROM $3::JSONB::TEXT
           AND identity_kind = 'discord_channel'
           AND provider = $4
           AND discord_token_hash = $5
           AND channel_id = $6",
    )
    .bind(observed.session_id)
    .bind(payload)
    .bind(observed.raw.clone())
    .bind(&next.owner.provider)
    .bind(&next.owner.discord_token_hash)
    .bind(&next.owner.channel_id)
    .bind(ended_dispatch.is_some())
    .bind(ended_dispatch.flatten())
    .execute(executor)
    .await
    .map_err(|error| HostedTransitionError::Database(format!("write hosted execution: {error}")))?;
    Ok(if updated.rows_affected() == 1 {
        HostedCasOutcome::Written
    } else {
        HostedCasOutcome::Stale
    })
}

/// One sessions row as ordinary cleanup reads it before deleting it.
#[derive(Debug, PartialEq)]
pub struct CleanupRow {
    pub id: i64,
    pub session_key: Option<String>,
    /// provider, identity_kind, discord_token_hash, channel_id as read.
    identity: [Option<String>; 4],
    raw: Option<Value>,
    aliases: Vec<String>,
}

impl CleanupRow {
    /// Reads the columns every cleanup SELECT returns, `aliases` being the row's alias keys.
    pub(crate) fn read(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            session_key: row.try_get("session_key")?,
            identity: [
                row.try_get("provider")?,
                row.try_get("identity_kind")?,
                row.try_get("discord_token_hash")?,
                row.try_get("channel_id")?,
            ],
            raw: row.try_get("hosted_execution")?,
            aliases: row.try_get("aliases")?,
        })
    }

    pub(crate) fn hosted_record(&self) -> Result<HostedRecord, SessionIdentityConflictKind> {
        let record = HostedRecord::decode(self.raw.as_ref());
        if let HostedRecord::Known(known) = &record
            && !owner_matches_row(&known.owner, &self.identity)
        {
            return Err(SessionIdentityConflictKind::OwnershipMismatch);
        }
        Ok(record)
    }

    pub fn record_deletable(&self) -> bool {
        !self.is_legacy() && self.hosted_record().is_ok_and(|record| record.deletable())
    }

    pub fn is_legacy(&self) -> bool {
        self.raw.is_none()
    }

    pub(crate) fn locator_keys(&self) -> impl Iterator<Item = &str> {
        self.session_key
            .iter()
            .chain(&self.aliases)
            .map(String::as_str)
    }

    /// Binds `$2..$7` of a DELETE that re-checks the record, identity and key read here.
    pub(crate) fn bind_recheck<'q>(
        &self,
        query: Query<'q, Postgres, PgArguments>,
    ) -> Query<'q, Postgres, PgArguments> {
        let [provider, kind, token, channel] = self.identity.clone();
        query
            .bind(self.raw.clone())
            .bind(provider)
            .bind(kind)
            .bind(token)
            .bind(channel)
            .bind(self.session_key.clone())
    }
}

/// Reads one row as cleanup judges it; alias keys are ordered so two reads compare equal.
pub async fn load_cleanup_row_pg<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    session_id: i64,
) -> Result<Option<CleanupRow>, String> {
    let row = sqlx::query(
        "SELECT s.id, s.session_key, s.provider, s.identity_kind, s.discord_token_hash,
                s.channel_id, s.hosted_execution,
                ARRAY(SELECT a.session_key FROM session_key_aliases a
                      WHERE a.session_id = s.id ORDER BY a.session_key) AS aliases
         FROM sessions s WHERE s.id = $1",
    )
    .bind(session_id)
    .fetch_optional(executor)
    .await
    .map_err(|error| format!("load session hosted execution: {error}"))?;
    row.as_ref()
        .map(CleanupRow::read)
        .transpose()
        .map_err(|error| format!("decode session hosted execution: {error}"))
}

pub async fn load_idle_cleanup_rows_pg(
    pool: &PgPool,
    keys: &[String],
) -> Result<Vec<(CleanupRow, Option<String>)>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT s.id, s.session_key, s.provider, s.identity_kind, s.discord_token_hash,
                s.channel_id, s.hosted_execution, s.instance_id AS owner,
                ARRAY(SELECT a.session_key FROM session_key_aliases a
                      WHERE a.session_id = s.id ORDER BY a.session_key) AS aliases
         FROM sessions s WHERE s.session_key = ANY($1)
           AND NOT EXISTS (SELECT 1 FROM session_key_aliases a
                           WHERE a.session_key = s.session_key AND a.session_id <> s.id)",
    )
    .bind(keys)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|row| Ok((CleanupRow::read(row)?, row.try_get("owner")?)))
        .collect()
}

/// Resolve an explicit delete locator without taking its mutation lock.
pub async fn load_session_delete_candidate_pg(
    pool: &PgPool,
    session_key: &str,
) -> Result<Option<CleanupRow>, String> {
    let resolved = resolve_session_row_pg(pool, Some(session_key), None, None)
        .await
        .map_err(|error| format!("resolve session delete locator: {error:?}"))?;
    let Some((session_id, _)) = resolved else {
        return Ok(None);
    };
    load_cleanup_row_pg(pool, session_id).await
}

pub fn changed_after_check(session_id: i64) -> String {
    format!("session {session_id} changed after its hosted execution check; retry the delete")
}

/// Takes the delete's row lock and drops it at once: the wait for any holder ends here.
pub async fn wait_out_row_lock_pg(pool: &PgPool, session_key: &str) -> Result<(), String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| format!("begin session delete lock wait: {error}"))?;
    crate::db::dispatched_session_canonical_identity::resolve_session_id_for_mutation_pg(
        &mut tx,
        session_key,
    )
    .await
    .map_err(|error| format!("resolve session delete locator: {error:?}"))?;
    tx.rollback()
        .await
        .map_err(|error| format!("end session delete lock wait: {error}"))
}

/// Deletes a row the caller has locked only if it still reads exactly as judged.
pub(crate) async fn delete_locked_session_pg(
    tx: &mut Transaction<'_, Postgres>,
    session_id: i64,
    judged: Option<&CleanupRow>,
) -> Result<u64, String> {
    let Some(current) = load_cleanup_row_pg(&mut **tx, session_id).await? else {
        return Ok(0);
    };
    if judged != Some(&current) {
        return Err(changed_after_check(session_id));
    }
    sqlx::query(
        "DELETE FROM sessions
         WHERE id = $1 AND agentdesk_hosted_execution_deletable(hosted_execution)",
    )
    .bind(session_id)
    .execute(&mut **tx)
    .await
    .map(|result| result.rows_affected())
    .map_err(|error| format!("delete postgres session: {error}"))
}

#[cfg(any(test, feature = "test-support"))]
#[path = "hosted_execution/test_support.rs"]
pub mod test_support;

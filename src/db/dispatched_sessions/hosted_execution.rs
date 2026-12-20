//! Session-lifetime hosted execution record in `sessions.hosted_execution`; writes CAS the
//! exact value last read. Ordinary cleanup deletes a row only through [`CleanupRow::record_deletable`].
#![cfg_attr(not(test), allow(dead_code))]

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sqlx::postgres::{PgArguments, PgRow};
use sqlx::query::Query;
use sqlx::{PgPool, Postgres, Row, Transaction};

use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityConflictKind, SessionIdentityKind,
    resolve_session_row_pg,
};

#[path = "hosted_execution/derive.rs"]
pub mod derive;
#[path = "hosted_execution/http_force.rs"]
pub mod http_force;
#[path = "hosted_execution/resume_plan.rs"]
pub mod resume_plan;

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

pub fn idle_cleanup_channel_scope() -> String {
    format!(
        "(
        (s.thread_channel_id IS NULL AND BTRIM(s.session_key) !~ '-t[0-9]{{15,}}(-dev)?$')
        OR (s.hosted_execution->>'state' = 'bound' AND {ROUTINE_THREAD_PROVENANCE})
    )"
    )
}

pub const HOSTED_EXECUTION_SCHEMA: u32 = 1;
const HERDR_HOST: &str = "herdr";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostedState {
    Pending,
    Bound,
    Retired,
}

/// Canonical owner; provider, token hash and channel must equal the row's identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedOwner {
    pub provider: String,
    pub discord_token_hash: String,
    pub channel_id: String,
    pub logical_key: String,
    pub owner_node: String,
    pub runtime_root: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedLocation {
    pub host: String,
    pub execution_node: String,
    pub endpoint_config_key: String,
    pub socket_addr: String,
    pub named_session: String,
    pub pane_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessStamp {
    pub pid: u32,
    pub start: String,
}

/// Execution evidence recorded by the launch that created the pane; later
/// observations are compared against it and never replace it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedExecution {
    pub binding_provider: String,
    pub binding_nonce: String,
    pub root: ProcessStamp,
    pub provider_process: ProcessStamp,
    pub provenance: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    pub runtime_root: String,
    pub channel: String,
    pub provider: String,
    pub logical_key: String,
    pub execution_nonce: String,
    #[serde(deserialize_with = "present")]
    pub initial_source: Option<String>,
    #[serde(deserialize_with = "present")]
    pub baseline_event_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedExecution {
    pub schema: u32,
    pub state: HostedState,
    pub execution_nonce: String,
    pub owner: HostedOwner,
    #[serde(deserialize_with = "present")]
    pub location: Option<HostedLocation>,
    #[serde(deserialize_with = "present")]
    pub expected: Option<ExpectedExecution>,
    pub source_ref: SourceRef,
}

/// Optional fields must still be written as `null`; a missing key is field loss.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(de: D) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(de)
}

fn filled(values: &[&str]) -> bool {
    values.iter().all(|value| !value.trim().is_empty())
}

impl HostedExecution {
    /// A new incarnation's first record: no pane or process evidence yet.
    pub fn pending(owner: HostedOwner, execution_nonce: String, source_ref: SourceRef) -> Self {
        Self {
            schema: HOSTED_EXECUTION_SCHEMA,
            state: HostedState::Pending,
            execution_nonce,
            owner,
            location: None,
            expected: None,
            source_ref,
        }
    }

    fn is_consistent(&self) -> bool {
        let owner = &self.owner;
        let source = &self.source_ref;
        let location_ok = self.location.as_ref().is_none_or(|l| {
            l.host == HERDR_HOST
                && filled(&[&l.execution_node, &l.endpoint_config_key, &l.socket_addr])
                && filled(&[&l.named_session, &l.pane_id])
        });
        let expected_ok = self.expected.as_ref().is_none_or(|e| {
            e.binding_provider == owner.provider
                && e.binding_nonce == self.execution_nonce
                && e.root.pid > 0
                && e.provider_process.pid > 0
                && filled(&[&e.root.start, &e.provider_process.start, &e.provenance])
        });
        let bound_ok = self.state != HostedState::Bound
            || (self.location.is_some() && self.expected.is_some());
        self.schema == HOSTED_EXECUTION_SCHEMA
            && filled(&[
                &self.execution_nonce,
                &owner.provider,
                &owner.discord_token_hash,
            ])
            && filled(&[&owner.channel_id, &owner.logical_key, &owner.owner_node])
            && filled(&[&owner.runtime_root])
            && source.execution_nonce == self.execution_nonce
            && source.provider == owner.provider
            && source.channel == owner.channel_id
            && source.logical_key == owner.logical_key
            && source.runtime_root == owner.runtime_root
            && source
                .initial_source
                .as_deref()
                .is_none_or(|s| filled(&[s]))
            && location_ok
            && expected_ok
            && bound_ok
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum HostedRecord {
    /// SQL NULL: the row predates hosted execution and keeps its legacy meaning.
    Legacy,
    Known(HostedExecution),
    /// Future schema, lost or extra field, or inconsistent content, kept verbatim.
    Unknown(Value),
}

impl HostedRecord {
    pub fn decode(raw: Option<&Value>) -> Self {
        let Some(raw) = raw else {
            return Self::Legacy;
        };
        // serde reads a positional array into a struct; only an object can be a record.
        let known = raw
            .is_object()
            .then(|| serde_json::from_value::<HostedExecution>(raw.clone()).ok())
            .flatten()
            .filter(HostedExecution::is_consistent);
        known.map_or_else(|| Self::Unknown(raw.clone()), Self::Known)
    }

    /// Payload-only gate; the row must also pass [`CleanupRow::record_deletable`].
    pub(crate) fn deletable(&self) -> bool {
        match self {
            Self::Legacy => true,
            Self::Known(record) => record.state == HostedState::Retired,
            Self::Unknown(_) => false,
        }
    }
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
    // Launch evidence from the single-row read, independent of the hosted execution CAS.
    has_tmux_selector: Option<bool>,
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

    pub fn has_tmux_selector(&self) -> Option<bool> {
        self.has_tmux_selector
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
            has_tmux_selector: None,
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

async fn load_hosted_row_pg(
    pool: &PgPool,
    session_id: i64,
    session_key: Option<&str>,
    instance_id: Option<&str>,
) -> HostedLookup {
    let row = sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id, hosted_execution, status,
                claude_session_id, raw_provider_session_id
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
            has_tmux_selector: Some(
                [
                    row.try_get::<Option<&str>, _>("claude_session_id")?,
                    row.try_get::<Option<&str>, _>("raw_provider_session_id")?,
                ]
                .into_iter()
                .flatten()
                .any(|id| !id.trim().is_empty()),
            ),
        }))
    }
}

/// The record states of a live execution.
pub const LIVE: &[&str] = &["pending", "bound"];

/// Every row whose record places a Herdr execution in one of `states` on `node`; a record that does
/// not decode, or names another owner than its row, comes back Unknown.
pub async fn list_local_herdr_rows_pg(
    pool: &PgPool,
    node: &str,
    states: &[&str],
) -> Result<Vec<HostedObservation>, String> {
    let rows = sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id, hosted_execution
         FROM sessions
         WHERE hosted_execution->'location'->>'host' = $1
           AND hosted_execution->'location'->>'execution_node' = $2
           AND hosted_execution->>'state' = ANY($3)
         ORDER BY id",
    )
    .bind(HERDR_HOST)
    .bind(node)
    .bind(states)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("list herdr rows: {error}"))?;
    let listed = rows.iter().map(observe_listed).collect::<Result<_, _>>();
    listed.map_err(|error| format!("decode herdr rows: {error}"))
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

/// Locks a channel's current records and dispatch markers for an idle workspace close.
#[cfg(unix)]
pub async fn lock_idle_workspace_channel(
    connection: &mut sqlx::PgConnection,
    channel: &str,
) -> Result<(Vec<HostedRecord>, bool), sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id, hosted_execution,
                active_dispatch_id IS NOT NULL AS dispatch_in_flight
         FROM sessions WHERE channel_id = $1 OR thread_channel_id = $1
         ORDER BY id FOR UPDATE NOWAIT",
    )
    .bind(channel)
    .fetch_all(connection)
    .await?;
    let mut dispatch_in_flight = false;
    let mut records = Vec::new();
    for row in &rows {
        dispatch_in_flight |= row.try_get::<bool, _>("dispatch_in_flight")?;
        records.push(observe_listed(row)?.record);
    }
    Ok((records, dispatch_in_flight))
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
        has_tmux_selector: None,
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

    /// Payload and canonical row ownership only; the service judges Legacy markers.
    pub fn record_deletable(&self) -> bool {
        self.hosted_record().is_ok_and(|record| record.deletable())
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

/// Candidate snapshots in the same order used by bulk cleanup.
pub async fn load_disconnected_cleanup_rows_pg(pool: &PgPool) -> Result<Vec<CleanupRow>, String> {
    let rows = sqlx::query(
        "SELECT s.id, s.session_key, s.provider, s.identity_kind, s.discord_token_hash,
                s.channel_id, s.hosted_execution,
                ARRAY(SELECT a.session_key FROM session_key_aliases a
                      WHERE a.session_id = s.id) AS aliases
         FROM sessions s WHERE s.status = 'disconnected' ORDER BY s.id",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| format!("{error}"))?;
    rows.iter()
        .map(CleanupRow::read)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("{error}"))
}

/// Applies the service's judged snapshots in one transaction with the original predicates.
pub async fn delete_disconnected_sessions_pg(
    pool: &PgPool,
    judged: &[CleanupRow],
) -> Result<u64, String> {
    let mut tx = pool.begin().await.map_err(|error| format!("{error}"))?;
    let mut deleted = 0;
    for row in judged {
        let delete = sqlx::query(
            "DELETE FROM sessions
             WHERE id = $1 AND status = 'disconnected'
               AND hosted_execution::TEXT IS NOT DISTINCT FROM $2::JSONB::TEXT
               AND provider IS NOT DISTINCT FROM $3 AND identity_kind IS NOT DISTINCT FROM $4
               AND discord_token_hash IS NOT DISTINCT FROM $5
               AND channel_id IS NOT DISTINCT FROM $6 AND session_key IS NOT DISTINCT FROM $7
               AND agentdesk_hosted_execution_deletable(hosted_execution)",
        )
        .bind(row.id);
        deleted += row
            .bind_recheck(delete)
            .execute(&mut *tx)
            .await
            .map_err(|error| format!("{error}"))?
            .rows_affected();
    }
    tx.commit().await.map_err(|error| format!("{error}"))?;
    Ok(deleted)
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

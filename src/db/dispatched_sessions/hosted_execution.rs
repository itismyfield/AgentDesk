#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashMap;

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

pub async fn thread_unoccupied<'e>(
    pool: impl sqlx::PgExecutor<'e>,
    thread: u64,
    provider: &str,
    agent: Option<&str>,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT NOT EXISTS (SELECT 1 FROM sessions s
         WHERE COALESCE(NULLIF(s.thread_channel_id, ''), s.channel_id) = $1
           AND s.provider = $2 AND (s.agent_id IS NULL OR s.agent_id = $3)
           AND s.closed_at IS NULL AND ({UNOCCUPIED}) IS NOT TRUE)"
    )))
    .bind(thread.to_string())
    .bind(provider)
    .bind(agent)
    .fetch_one(pool)
    .await
}

pub(super) const ROUTINE_THREAD_RUN: &str = "SELECT run.id, run.turn_id
    FROM routines routine JOIN routine_runs run ON run.routine_id = routine.id
    WHERE s.hosted_execution->'owner'->>'channel_id' = s.channel_id
    AND s.thread_channel_id = s.channel_id
    AND SUBSTRING(BTRIM(s.session_key) FROM '-t([0-9]{15,})(?:-dev)?$') = s.channel_id
    AND routine.agent_id = s.agent_id
    AND run.status = 'succeeded' AND run.action = 'agent'
    AND run.result_json->>'reason' = 'input_enqueued'
    AND run.result_json->>'agent_id' = s.agent_id
    AND run.result_json->>'provider' = s.provider
    AND run.result_json->>'input_thread_id' = s.channel_id";

pub fn idle_cleanup_policy_sql() -> String {
    format!(
        "LEFT JOIN LATERAL ({ROUTINE_THREAD_RUN} LIMIT 1) routine ON TRUE
         CROSS JOIN LATERAL (
             SELECT COALESCE(s.last_heartbeat, s.created_at) AS seen,
                    CASE WHEN routine.id IS NULL THEN $1::text::numeric
                         WHEN NULLIF(BTRIM(s.raw_provider_session_id), '') IS NOT NULL
                          AND EXISTS (SELECT 1 FROM turns t WHERE t.turn_id = routine.turn_id
                              AND t.thread_id = s.channel_id AND t.session_key = s.session_key
                              AND t.provider = s.provider AND t.terminal_outcome IS NOT NULL)
                          AND NOT EXISTS (SELECT 1 FROM turns t WHERE t.thread_id = s.channel_id
                              AND t.turn_id <> routine.turn_id)
                         THEN 0 ELSE 60 END AS minutes
             WHERE routine.id IS NULL OR ({UNOCCUPIED})
         ) latest"
    )
}

#[derive(Debug, Clone)]
pub struct HostedObservation {
    session_id: i64,
    session_key: Option<String>,
    raw: Option<Value>,
    pub record: HostedRecord,
    status: Option<String>,
}

impl PartialEq for HostedObservation {
    fn eq(&self, other: &Self) -> bool {
        fn key(o: &HostedObservation) -> (i64, &Option<Value>, &HostedRecord, bool) {
            (
                o.session_id,
                &o.raw,
                &o.record,
                o.legacy_disconnected() || o.disconnected_retired().is_some(),
            )
        }
        key(self) == key(other)
    }
}

impl HostedObservation {
    fn execution(&self) -> Option<(&HostedExecution, &Value)> {
        let HostedRecord::Known(record) = &self.record else {
            return None;
        };
        Some((record, self.raw.as_ref()?))
    }

    pub async fn retired_pg(pool: &PgPool, id: i64, expected: &HostedExecution) -> Option<Self> {
        let HostedLookup::Found(row) = load_hosted_row_pg(pool, id).await else {
            return None;
        };
        let (record, _) = row.execution()?;
        let mut retired = expected.clone();
        retired.state = HostedState::Retired;
        (record == &retired).then_some(row)
    }

    pub fn session_id(&self) -> i64 {
        self.session_id
    }

    pub fn session_key(&self) -> Option<&str> {
        self.session_key.as_deref()
    }

    pub fn legacy_disconnected(&self) -> bool {
        self.record == HostedRecord::Legacy && self.disconnected()
    }

    fn disconnected(&self) -> bool {
        self.status.as_deref() == Some("disconnected")
    }

    pub fn disconnected_retired(&self) -> Option<&HostedExecution> {
        let (record, raw) = self.execution()?;
        (self.disconnected() && record.state == HostedState::Retired && raw["state"] == "retired")
            .then_some(record)
    }

    pub fn disconnected_managed(&self) -> Option<&HostedExecution> {
        self.disconnected_retired().filter(|record| {
            record.external().is_none()
                && (record.direct || record.location.is_some() || record.expected.is_none())
        })
    }

    pub async fn reread_live_pg(
        &self,
        pool: &PgPool,
        owner: &HostedOwner,
        execution_nonce: &str,
    ) -> Option<Self> {
        let HostedLookup::Found(fresh) = load_hosted_row_pg(pool, self.session_id).await else {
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
        let Some((record, raw)) = self.execution() else {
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
            "SELECT active_turn_nonce FROM sessions WHERE id = $1 AND hosted_execution IS NOT DISTINCT FROM $2",
        )
        .bind(self.session_id)
        .bind(&self.raw)
        .fetch_one(pool)
        .await
    }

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
    SessionKey(&'a str),
    Canonical {
        provider: &'a str,
        identity: CanonicalSessionIdentity<'a>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum HostedLookup {
    Found(HostedObservation),
    Missing,
    Unknown(String),
    Conflict(SessionIdentityConflictKind),
}

pub async fn load_hosted_execution_pg(pool: &PgPool, key: HostedLookupKey<'_>) -> HostedLookup {
    let resolved = match key {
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
    load_hosted_row_pg(pool, session_id).await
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
    let mut result: HashMap<_, _> = channels
        .iter()
        .map(|id| (*id, HostedLookup::Missing))
        .collect();
    match load_mailbox_executions_pg(pool, provider, token_hash, channels).await {
        Ok(rows) => result.extend(
            rows.into_iter()
                .map(|(channel, (lookup, _))| (channel, lookup)),
        ),
        Err(error) => result
            .values_mut()
            .for_each(|value| *value = HostedLookup::Unknown(error.clone())),
    }
    result
}

pub async fn load_mailbox_executions_pg(
    pool: &PgPool,
    provider: &str,
    token_hash: &str,
    channels: &[u64],
) -> Result<HashMap<u64, (HostedLookup, String)>, String> {
    if !filled(&[provider, token_hash]) {
        return Err("incomplete hosted execution lookup key".to_string());
    }
    let keys: Vec<String> = channels.iter().map(u64::to_string).collect();
    let rows = sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id,
                hosted_execution, status, id::text || '/' || xmin::text AS revision
         FROM sessions
         WHERE identity_kind = 'discord_channel' AND provider = $1
           AND discord_token_hash = $3 AND channel_id = ANY($2)",
    )
    .bind(provider)
    .bind(&keys)
    .bind(token_hash)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("load channel hosted executions: {error}"))?;
    let mut result = HashMap::new();
    for row in rows {
        let (channel, revision): (String, String) = row
            .try_get("channel_id")
            .and_then(|id| Ok((id, row.try_get("revision")?)))
            .map_err(|error| format!("decode hosted execution: {error}"))?;
        if let Ok(id) = channel.parse::<u64>() {
            result.insert(id, (HostedLookup::from_session_row(&row), revision));
        }
    }
    Ok(result)
}

async fn load_hosted_row_pg(pool: &PgPool, session_id: i64) -> HostedLookup {
    let row = sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id, hosted_execution, status
         FROM sessions WHERE id = $1",
    )
    .bind(session_id)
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
        let source = CleanupRow::read_base(row)?;
        Ok(match source.hosted_record() {
            Ok(record) => Self::Found(source.observed(record, row.try_get("status")?)),
            Err(conflict) => Self::Conflict(conflict),
        })
    }
}

pub const LIVE: &[&str] = &["pending", "bound"];

pub async fn record_model_switch_pg(
    pool: &PgPool,
    record: &HostedExecution,
    model: &str,
) -> Result<(), String> {
    let updated = sqlx::query(
        "UPDATE sessions SET model = $1
         WHERE provider = $2 AND discord_token_hash = $3 AND channel_id = $4
           AND closed_at IS NULL
           AND hosted_execution->>'state' = 'bound'
           AND hosted_execution->>'execution_nonce' = $5",
    )
    .bind(model)
    .bind(&record.owner.provider)
    .bind(&record.owner.discord_token_hash)
    .bind(&record.owner.channel_id)
    .bind(&record.execution_nonce)
    .execute(pool)
    .await
    .map_err(|error| format!("record model switch: {error}"))?;
    if updated.rows_affected() != 1 {
        return Err("session changed during model switch".into());
    }
    Ok(())
}

pub async fn list_local_rows_pg(
    pool: &PgPool,
    node: &str,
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
    .bind(crate::domain::host_observation::supported_session_host_names())
    .bind(node)
    .bind(states)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("list hosted rows: {error}"))?;
    let listed = rows.iter().map(observe_listed).collect::<Result<_, _>>();
    listed.map_err(|error| format!("decode hosted rows: {error}"))
}

pub async fn list_local_unplaced_pg(
    pool: &PgPool,
    node: &str,
    state: &str,
) -> Result<Vec<HostedObservation>, String> {
    let rows = sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id, hosted_execution
         FROM sessions
         WHERE hosted_execution->>'state' = $2
           AND jsonb_typeof(hosted_execution->'location') = 'null'
           AND hosted_execution->'owner'->>'owner_node' = $1
         ORDER BY id",
    )
    .bind(node)
    .bind(state)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("list unplaced hosted rows: {error}"))?;
    let listed = rows.iter().map(observe_listed).collect::<Result<_, _>>();
    listed.map_err(|error| format!("decode unplaced hosted rows: {error}"))
}

fn observe_listed(row: &PgRow) -> Result<HostedObservation, sqlx::Error> {
    let source = CleanupRow::read_base(row)?;
    let record = source
        .hosted_record()
        .unwrap_or_else(|_| HostedRecord::Unknown(source.raw.clone().unwrap_or_default()));
    Ok(source.observed(record, None))
}

pub(super) fn owner_matches_row(owner: &HostedOwner, identity: &[Option<String>; 4]) -> bool {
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
    Stale,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HostedTransitionError {
    UnknownRecord,
    NotAllowed(Option<HostedState>),
    NonceMismatch,
    OwnerMismatch,
    ExpectedOverwrite,
    ExternalOwned,
    Incomplete,
    Database(String),
}

pub async fn install_pending_pg(
    pool: &PgPool,
    observed: &HostedObservation,
    next: HostedExecution,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    let next = plan_install(&observed.record, next)?;
    compare_and_set_pg(pool, observed, &next, None, false).await
}

pub async fn record_launch_evidence_pg(
    pool: &PgPool,
    observed: &HostedObservation,
    owner: &HostedOwner,
    execution_nonce: &str,
    location: impl Into<Option<HostedLocation>>,
    expected: ExpectedExecution,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    let location = location.into();
    let current = same_execution(&observed.record, owner, execution_nonce)?;
    if current.state != HostedState::Pending {
        return Err(HostedTransitionError::NotAllowed(Some(current.state)));
    }
    let mut next = current.clone();
    if let Some(location) = location {
        fill_once(&mut next.location, location)?;
    }
    fill_once(&mut next.expected, expected)?;
    compare_and_set_pg(pool, observed, &next, None, false).await
}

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
    turn_started: Option<chrono::DateTime<chrono::Utc>>,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE sessions
         SET claude_session_id = $2, raw_provider_session_id = $2,
             claude_session_id_recorded_at = NOW()
         WHERE id = $1
           AND (claude_session_id, raw_provider_session_id) IS DISTINCT FROM ($2, $2)
           AND (NOT COALESCE(provider_resume_fence->>'execution_nonce'
                             = hosted_execution->>'execution_nonce', FALSE)
                OR (provider = 'codex' AND $3 > (provider_resume_fence->>'set_at')::timestamptz))",
    )
    .bind(session_row_id)
    .bind(session)
    .bind(turn_started)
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
    if compare_and_set_pg(&mut *tx, observed, &next, None, false).await?
        != HostedCasOutcome::Written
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
        set_selector(&mut *tx, observed.session_id, session, None)
            .await
            .map_err(database)?;
    }
    tx.commit().await.map_err(database)?;
    Ok(HostedCasOutcome::Written)
}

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
    compare_and_set_pg(executor, observed, &next, ended_dispatch, false).await
}

pub async fn retire_before_disconnect_pg(
    pool: &PgPool,
    observed: &HostedObservation,
    owner: &HostedOwner,
    execution_nonce: &str,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    let next = plan_state_change(
        &observed.record,
        owner,
        execution_nonce,
        HostedState::Retired,
    )?;
    compare_and_set_pg(pool, observed, &next, None, true).await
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

async fn compare_and_set_pg<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    observed: &HostedObservation,
    next: &HostedExecution,
    ended_dispatch: Option<Option<&str>>,
    defer_disconnect: bool,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    if !next.is_consistent() {
        return Err(HostedTransitionError::Incomplete);
    }
    let payload = serde_json::to_value(next).map_err(|error| {
        HostedTransitionError::Database(format!("encode hosted execution: {error}"))
    })?;
    let updated = sqlx::query(
        "UPDATE sessions SET hosted_execution = $2, (status, active_dispatch_id) = (
            SELECT CASE WHEN terminal THEN 'disconnected'
                        WHEN status = 'idle' AND NOT $9::BOOLEAN THEN session_idle_status(sessions, $2)
                        ELSE sessions.status END,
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
    .bind(defer_disconnect)
    .execute(executor)
    .await
    .map_err(|error| HostedTransitionError::Database(format!("write hosted execution: {error}")))?;
    Ok(if updated.rows_affected() == 1 {
        HostedCasOutcome::Written
    } else {
        HostedCasOutcome::Stale
    })
}

#[derive(Debug, PartialEq)]
pub struct CleanupRow {
    pub id: i64,
    pub session_key: Option<String>,
    pub thread_channel_id: Option<String>,
    identity: [Option<String>; 4],
    raw: Option<Value>,
    aliases: Vec<String>,
}

impl CleanupRow {
    pub(crate) fn read(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            thread_channel_id: row.try_get("thread_channel_id")?,
            aliases: row.try_get("aliases")?,
            ..Self::read_base(row)?
        })
    }

    fn observed(self, record: HostedRecord, status: Option<String>) -> HostedObservation {
        HostedObservation {
            session_id: self.id,
            session_key: self.session_key,
            raw: self.raw,
            record,
            status,
        }
    }

    fn read_base(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            session_key: row.try_get("session_key")?,
            thread_channel_id: None,
            identity: [
                row.try_get("provider")?,
                row.try_get("identity_kind")?,
                row.try_get("discord_token_hash")?,
                row.try_get("channel_id")?,
            ],
            raw: row.try_get("hosted_execution")?,
            aliases: Vec::new(),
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

pub async fn load_cleanup_row_pg<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    session_id: i64,
) -> Result<Option<CleanupRow>, String> {
    let row = sqlx::query(
        "SELECT s.id, s.session_key, s.provider, s.identity_kind, s.discord_token_hash,
                s.channel_id, s.thread_channel_id, s.hosted_execution,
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
                s.channel_id, s.thread_channel_id, s.hosted_execution, s.instance_id AS owner,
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

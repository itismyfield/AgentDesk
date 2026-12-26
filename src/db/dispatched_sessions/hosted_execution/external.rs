use super::*;
use crate::db::channel_custody_lock;
use crate::db::dispatched_sessions::provider_session_claim::{
    lock_provider_session, normalized_provider_session, provider_session_bound_elsewhere_pg,
};
use crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
use crate::domain::intake_identity::OwnerIdentity;
use crate::domain::provider::ProviderKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdoptRefusal {
    #[error("the thread already has an AgentDesk session")]
    ThreadHasSession,
    #[error("the thread already has an execution owner")]
    ThreadHasOwner,
    #[error("the thread has unfinished input")]
    ThreadHasInput,
    #[error("the thread belongs to a routine")]
    RoutineThread,
    #[error("the pane is already bound to a thread")]
    SourceBound,
    #[error("the provider session is already bound to a channel")]
    SessionBound,
    #[error("this node already keeps output state for the thread")]
    ThreadHasOutput,
    #[error("the thread is archived or locked")]
    ThreadClosed,
    #[error("the channel is not a public or private thread")]
    NotAThread,
    #[error("the thread could not be read again")]
    ThreadUnreadable,
    #[error("the server admission could not be stored")]
    AdmissionUnstored,
    #[error("the adoption record is incomplete")]
    Incomplete,
}

impl AdoptRefusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::ThreadHasSession => "thread_has_session",
            Self::ThreadHasOwner => "thread_has_owner",
            Self::ThreadHasInput => "thread_has_input",
            Self::RoutineThread => "routine_thread",
            Self::SourceBound => "source_already_bound",
            Self::SessionBound => "session_already_bound",
            Self::ThreadHasOutput => "thread_has_output",
            Self::ThreadClosed => "thread_closed",
            Self::NotAThread => "not_a_thread",
            Self::ThreadUnreadable => "channel_unreadable",
            Self::AdmissionUnstored => "server_policy_unverified",
            Self::Incomplete => "adoption_incomplete",
        }
    }
}

pub struct AdoptRow<'a> {
    pub session_key: &'a str,
    pub agent_id: Option<&'a str>,
    pub cwd: &'a str,
    pub record: &'a HostedExecution,
}

pub fn source_key(location: &HostedLocation) -> String {
    [
        location.execution_node.as_str(),
        &location.socket_addr,
        &location.pane_id,
    ]
    .join("\u{1f}")
}

async fn lock_source(tx: &mut Transaction<'_, Postgres>, source: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('adk_external_source:' || $1::text, 9055))",
    )
    .bind(source)
    .execute(&mut **tx)
    .await
    .map(drop)
}

pub async fn hold_bound_pg(
    pool: &PgPool,
    record: &HostedExecution,
) -> Result<Option<Transaction<'static, Postgres>>, sqlx::Error> {
    let (Some(adoption), Some(location)) = (record.external(), &record.location) else {
        return Ok(None);
    };
    let identity = OwnerIdentity::new(&record.owner.provider, &record.owner.channel_id);
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await?;
    sqlx::query("SET LOCAL lock_timeout = '2s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "SELECT pg_advisory_xact_lock_shared(hashtextextended('adk_external_source:' || $1::text, 9055))",
    )
    .bind(source_key(location))
    .execute(&mut *tx)
    .await?;
    let stored: Option<Value> = sqlx::query_scalar(
        "SELECT s.hosted_execution FROM sessions s
         JOIN intake_session_owners o ON o.raw_channel_id = s.channel_id
         WHERE s.channel_id = $1 AND s.external_source_key IS NOT NULL
           AND o.provider = $2 AND o.owner_instance_id = $3 AND o.generation = $4
           AND o.status = 'active'",
    )
    .bind(identity.raw_channel_id())
    .bind(identity.provider())
    .bind(&location.execution_node)
    .bind(adoption.owner_generation)
    .fetch_optional(&mut *tx)
    .await?;
    let bound = matches!(
        HostedRecord::decode(stored.as_ref()),
        HostedRecord::Known(now) if *now == *record && now.state == HostedState::Bound
    );
    Ok(bound.then_some(tx))
}

pub async fn lock_thread_claim(
    tx: &mut Transaction<'_, Postgres>,
    thread_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('adk_thread_claim:' || $1::text, 9055))",
    )
    .bind(thread_id)
    .execute(&mut **tx)
    .await
    .map(drop)
}

pub async fn thread_is_external_pg<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    thread_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM external_threads WHERE thread_id = $1 AND (bind_state IS DISTINCT FROM 'managed' OR release_requested))")
        .bind(thread_id)
        .fetch_one(executor)
        .await
}

pub async fn detached(pool: &PgPool, thread: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM external_threads WHERE thread_id=$1 AND release_requested)",
    )
    .bind(thread)
    .fetch_one(pool)
    .await
}

pub async fn load_external_by_thread_pg<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    thread_id: &str,
) -> Result<Option<HostedObservation>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id, hosted_execution
         FROM sessions WHERE channel_id = $1 AND hosted_execution -> 'ownership' IS NOT NULL",
    )
    .bind(thread_id)
    .fetch_optional(executor)
    .await?;
    row.as_ref().map(observe_listed).transpose()
}

pub async fn list_external_pg(
    pool: &PgPool,
    states: &[&str],
) -> Result<Vec<HostedObservation>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id, hosted_execution
         FROM sessions
         WHERE hosted_execution -> 'ownership' IS NOT NULL AND hosted_execution ->> 'state' = ANY($1)
         ORDER BY id",
    )
    .bind(states)
    .fetch_all(pool)
    .await?;
    rows.iter().map(observe_listed).collect()
}

async fn thread_refusal(
    tx: &mut Transaction<'_, Postgres>,
    thread_id: &str,
) -> Result<Option<AdoptRefusal>, sqlx::Error> {
    let query = format!(
        "SELECT
            EXISTS (SELECT 1 FROM sessions WHERE channel_id = $1 OR thread_channel_id = $1),
            EXISTS (SELECT 1 FROM intake_session_owners WHERE raw_channel_id = $1),
            EXISTS (SELECT 1 FROM intake_outbox WHERE channel_id = $1
                    AND (status IN ({INTAKE_OUTBOX_OPEN_STATUSES_SQL}) OR routing_state = 'held')),
            EXISTS (SELECT 1 FROM routines WHERE discord_thread_id = $1)
                OR EXISTS (SELECT 1 FROM routine_runs
                           WHERE result_json ->> 'input_thread_id' = $1)"
    );
    let (session, owner, input, routine): (bool, bool, bool, bool) =
        sqlx::query_as(sqlx::AssertSqlSafe(query))
            .bind(thread_id)
            .fetch_one(&mut **tx)
            .await?;
    Ok([
        (session, AdoptRefusal::ThreadHasSession),
        (owner, AdoptRefusal::ThreadHasOwner),
        (input, AdoptRefusal::ThreadHasInput),
        (routine, AdoptRefusal::RoutineThread),
    ]
    .into_iter()
    .find_map(|(held, refusal)| held.then_some(refusal)))
}

pub async fn adopt_external_pg(
    pool: &PgPool,
    row: AdoptRow<'_>,
    usable: impl Future<Output = Result<(), AdoptRefusal>> + Send,
) -> Result<Result<i64, AdoptRefusal>, sqlx::Error> {
    let record = row.record;
    let (Some(adoption), Some(location), true) = (
        record.external(),
        &record.location,
        record.state == HostedState::Bound && record.is_consistent(),
    ) else {
        return Ok(Err(AdoptRefusal::Incomplete));
    };
    let owner = &record.owner;
    let thread = owner.channel_id.as_str();
    let identity = OwnerIdentity::new(&owner.provider, thread);
    let provider = ProviderKind::from_str(&owner.provider);
    let source = source_key(location);
    let session = normalized_provider_session(&adoption.provider_session_id);
    let payload = serde_json::to_value(record).map_err(|e| sqlx::Error::Encode(e.into()))?;

    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await?;
    channel_custody_lock::lock(&mut tx, &identity).await?;
    lock_thread_claim(&mut tx, thread).await?;
    lock_source(&mut tx, &source).await?;
    lock_provider_session(&mut tx, &session).await?;
    if let Some(refusal) = thread_refusal(&mut tx, thread).await? {
        return Ok(Err(refusal));
    }
    if sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM sessions
             WHERE hosted_execution ->> 'state' IN ('pending', 'bound')
               AND hosted_execution #>> '{location,execution_node}' = $1
               AND hosted_execution #>> '{location,socket_addr}' = $2
               AND hosted_execution #>> '{location,pane_id}' = $3)",
    )
    .bind(&location.execution_node)
    .bind(&location.socket_addr)
    .bind(&location.pane_id)
    .fetch_one(&mut *tx)
    .await?
    {
        return Ok(Err(AdoptRefusal::SourceBound));
    }
    if provider_session_bound_elsewhere_pg(&mut *tx, None, provider.as_ref(), &session).await? {
        return Ok(Err(AdoptRefusal::SessionBound));
    }
    if let Err(refusal) = usable.await {
        return Ok(Err(refusal));
    }
    let id = insert_thread(
        &mut tx,
        owner,
        (row.session_key, row.agent_id, row.cwd),
        &session,
        Some((payload, &source, adoption.owner_generation)),
    )
    .await?;
    tx.commit().await?;
    Ok(Ok(id))
}

async fn insert_thread(
    tx: &mut Transaction<'_, Postgres>,
    owner: &HostedOwner,
    (session_key, agent_id, cwd): (&str, Option<&str>, &str),
    session: &str,
    pane: Option<(Value, &str, i64)>,
) -> sqlx::Result<i64> {
    let thread = &owner.channel_id;
    let identity = OwnerIdentity::new(&owner.provider, thread);
    let (payload, source, generation) =
        pane.map_or((None, None, 1), |(p, s, g)| (Some(p), Some(s), g));
    sqlx::query(
        "INSERT INTO intake_session_owners
             (provider, raw_channel_id, owner_instance_id, generation, status, adopted_from_session)
         VALUES ($1, $2, $3, $4, 'active', TRUE)",
    )
    .bind(identity.provider())
    .bind(identity.raw_channel_id())
    .bind(&owner.owner_node)
    .bind(generation)
    .execute(&mut **tx)
    .await?;
    sqlx::query_scalar(
        "INSERT INTO sessions
             (session_key, instance_id, agent_id, provider, status, cwd, thread_channel_id,
              channel_id, identity_kind, discord_token_hash, claude_session_id,
              raw_provider_session_id, claude_session_id_recorded_at, last_heartbeat,
              hosted_execution, external_source_key)
         VALUES ($1, $2, $3, $4, 'idle', $5, $6, $6, 'discord_channel', $7, $8, $8, NOW(), NOW(), $9, $10)
         RETURNING id",
    )
    .bind(session_key)
    .bind(&owner.owner_node)
    .bind(agent_id)
    .bind(&owner.provider)
    .bind(cwd)
    .bind(thread)
    .bind(&owner.discord_token_hash)
    .bind(session)
    .bind(payload)
    .bind(source)
    .fetch_one(&mut **tx)
    .await
}

pub async fn register(
    tx: &mut Transaction<'_, Postgres>,
    owner: &HostedOwner,
    key: &str,
    cwd: &str,
    native: &str,
    usable: impl Future<Output = Result<(), AdoptRefusal>> + Send,
) -> sqlx::Result<Result<(), AdoptRefusal>> {
    let thread = &owner.channel_id;
    let identity = OwnerIdentity::new(&owner.provider, thread);
    let native = normalized_provider_session(native);
    channel_custody_lock::lock(tx, &identity).await?;
    lock_thread_claim(tx, thread).await?;
    lock_provider_session(tx, &native).await?;
    if let Some(refusal) = thread_refusal(tx, thread).await? {
        return Ok(Err(refusal));
    }
    let provider = ProviderKind::from_str(&owner.provider);
    if provider_session_bound_elsewhere_pg(&mut **tx, None, provider.as_ref(), &native).await? {
        return Ok(Err(AdoptRefusal::SessionBound));
    }
    if let Err(refusal) = usable.await {
        return Ok(Err(refusal));
    }
    insert_thread(tx, owner, (key, None, cwd), &native, None).await?;
    sqlx::query("INSERT INTO external_threads(thread_id,bind_state) VALUES ($1,'registered')")
        .bind(thread)
        .execute(&mut **tx)
        .await?;
    Ok(Ok(()))
}

pub async fn retire_external_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    observed: &HostedObservation,
    execution_nonce: &str,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    let HostedRecord::Known(record) = &observed.record else {
        return Err(HostedTransitionError::UnknownRecord);
    };
    let (Some(adoption), Some(location)) = (record.external(), &record.location) else {
        return Err(HostedTransitionError::NotAllowed(Some(record.state)));
    };
    if record.execution_nonce != execution_nonce {
        return Err(HostedTransitionError::NonceMismatch);
    }
    if record.state != HostedState::Bound {
        return Err(HostedTransitionError::NotAllowed(Some(record.state)));
    }
    let next = HostedExecution {
        state: HostedState::Retired,
        ..(**record).clone()
    };
    let database = |error: sqlx::Error| HostedTransitionError::Database(error.to_string());
    let payload = serde_json::to_value(&next)
        .map_err(|error| HostedTransitionError::Database(error.to_string()))?;
    let identity = OwnerIdentity::new(&record.owner.provider, &record.owner.channel_id);
    channel_custody_lock::lock(tx, &identity)
        .await
        .map_err(database)?;
    lock_thread_claim(tx, identity.raw_channel_id())
        .await
        .map_err(database)?;
    lock_source(tx, &source_key(location))
        .await
        .map_err(database)?;
    let updated = sqlx::query(
        "UPDATE sessions
         SET hosted_execution = $2, external_source_key = NULL, claude_session_id = NULL,
             raw_provider_session_id = NULL, raw_provider_transcript_len_watermark = 0,
             raw_provider_transcript_watermark_session_id = NULL,
             raw_provider_transcript_growth_proven = FALSE,
             status = 'disconnected'
         WHERE id = $1 AND hosted_execution::TEXT IS NOT DISTINCT FROM $3::JSONB::TEXT",
    )
    .bind(observed.session_id)
    .bind(payload)
    .bind(observed.raw.clone())
    .execute(&mut **tx)
    .await
    .map_err(database)?;
    if updated.rows_affected() != 1 {
        return Ok(HostedCasOutcome::Stale);
    }
    let released = sqlx::query(
        "UPDATE intake_session_owners SET status = 'released', updated_at = NOW()
         WHERE provider = $1 AND raw_channel_id = $2 AND generation = $3
           AND owner_instance_id = $4 AND status = 'active'",
    )
    .bind(identity.provider())
    .bind(identity.raw_channel_id())
    .bind(adoption.owner_generation)
    .bind(&location.execution_node)
    .execute(&mut **tx)
    .await
    .map_err(database)?;
    if released.rows_affected() != 1 {
        return Ok(HostedCasOutcome::Stale);
    }
    cancel_open(tx, &identity).await.map_err(database)?;
    Ok(HostedCasOutcome::Written)
}

async fn cancel_open(
    tx: &mut Transaction<'_, Postgres>,
    identity: &OwnerIdentity,
) -> sqlx::Result<()> {
    let cancel = format!(
        "UPDATE intake_outbox
         SET status = 'failed_post_accept',
             completed_at = NOW(), last_error = 'external_session_unbound'
         WHERE channel_id = $1 AND status IN ({INTAKE_OUTBOX_OPEN_STATUSES_SQL})"
    );
    sqlx::query(sqlx::AssertSqlSafe(cancel))
        .bind(identity.raw_channel_id())
        .execute(&mut **tx)
        .await
        .map(drop)
}

pub async fn request_release(pool: &PgPool, thread: &str) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar("UPDATE external_threads SET release_requested=TRUE WHERE thread_id=$1 AND bind_state IS NOT NULL RETURNING bind_state")
        .bind(thread).fetch_optional(pool).await
}

pub(crate) async fn mark_managed(db: impl sqlx::PgExecutor<'_>, channel: u64) -> sqlx::Result<()> {
    sqlx::query("UPDATE external_threads SET bind_state='managed' WHERE thread_id=$1 AND bind_state='registered'")
        .bind(channel.to_string()).execute(db).await.map(drop)
}

pub(crate) async fn begin_release(
    pool: &PgPool,
    thread: &OwnerIdentity,
) -> sqlx::Result<Option<Transaction<'static, Postgres>>> {
    let id = thread.raw_channel_id();
    let mut tx = pool.begin().await?;
    channel_custody_lock::lock(&mut tx, thread).await?;
    lock_thread_claim(&mut tx, id).await?;
    let released = sqlx::query("UPDATE external_threads SET bind_state='released' WHERE thread_id=$1 AND release_requested AND bind_state IN ('registered','managed')")
        .bind(id).execute(&mut *tx).await?;
    if released.rows_affected() != 1 {
        return Ok(None);
    }
    sqlx::query("UPDATE sessions SET hosted_execution=NULL, claude_session_id=NULL, raw_provider_session_id=NULL, status='disconnected'
            WHERE channel_id=$1 AND provider=$2").bind(id).bind(thread.provider()).execute(&mut *tx).await?;
    sqlx::query("UPDATE intake_session_owners SET status='released', updated_at=NOW() WHERE raw_channel_id=$1 AND provider=$2 AND status='active'")
        .bind(id).bind(thread.provider()).execute(&mut *tx).await?;
    cancel_open(&mut tx, thread).await?;
    Ok(Some(tx))
}

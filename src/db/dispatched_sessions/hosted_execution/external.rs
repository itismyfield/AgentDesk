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
            Self::SessionBound => "session_already_bound",
            Self::ThreadHasOutput => "thread_has_output",
            Self::ThreadClosed => "thread_closed",
            Self::NotAThread => "not_a_thread",
            Self::ThreadUnreadable => "channel_unreadable",
            Self::Incomplete => "adoption_incomplete",
        }
    }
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
        "SELECT EXISTS (SELECT 1 FROM external_threads WHERE thread_id=$1 AND (
            release_requested OR bind_state='released' OR
            (bind_state IS NULL AND EXISTS (
                SELECT 1 FROM sessions WHERE channel_id=$1 AND hosted_execution -> 'ownership' IS NOT NULL
            ))))",
    )
    .bind(thread)
    .fetch_one(pool)
    .await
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

pub async fn check_session(
    db: impl sqlx::PgExecutor<'_>,
    provider: &str,
    native: &str,
) -> sqlx::Result<Result<(), AdoptRefusal>> {
    let provider = ProviderKind::from_str(provider);
    let bound = provider_session_bound_elsewhere_pg(db, None, provider.as_ref(), native).await?;
    Ok((!bound).then_some(()).ok_or(AdoptRefusal::SessionBound))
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
    if let Err(refusal) = check_session(&mut **tx, &owner.provider, &native).await? {
        return Ok(Err(refusal));
    }
    if let Err(refusal) = usable.await {
        return Ok(Err(refusal));
    }
    sqlx::query(
        "INSERT INTO intake_session_owners
             (provider, raw_channel_id, owner_instance_id, generation, status, adopted_from_session)
         VALUES ($1, $2, $3, 1, 'active', TRUE)",
    )
    .bind(identity.provider())
    .bind(identity.raw_channel_id())
    .bind(&owner.owner_node)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO sessions
             (session_key, instance_id, provider, status, cwd, thread_channel_id,
              channel_id, identity_kind, discord_token_hash, claude_session_id,
              raw_provider_session_id, claude_session_id_recorded_at, last_heartbeat)
         VALUES ($1, $2, $3, 'idle', $4, $5, $5, 'discord_channel', $6, $7, $7, NOW(), NOW())",
    )
    .bind(key)
    .bind(&owner.owner_node)
    .bind(&owner.provider)
    .bind(cwd)
    .bind(thread)
    .bind(&owner.discord_token_hash)
    .bind(native.as_str())
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO external_threads(thread_id,bind_state) VALUES ($1,'registered')")
        .bind(thread)
        .execute(&mut **tx)
        .await?;
    Ok(Ok(()))
}

pub async fn bound_cwd(
    pool: &PgPool,
    thread: u64,
    provider: &str,
    token_hash: &str,
) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT COALESCE(s.cwd, '') FROM external_threads e
         LEFT JOIN sessions s ON s.channel_id=e.thread_id AND s.identity_kind='discord_channel'
            AND s.provider=$2 AND s.discord_token_hash=$3
            AND e.bind_state IN ('registered','managed')
         WHERE e.thread_id=$1",
    )
    .bind(thread.to_string())
    .bind(provider)
    .bind(token_hash)
    .fetch_optional(pool)
    .await
}

pub async fn request_release(
    db: impl sqlx::PgExecutor<'_>,
    thread: &str,
) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar("UPDATE external_threads SET release_requested=TRUE WHERE thread_id=$1 AND bind_state IS NOT NULL RETURNING bind_state")
        .bind(thread).fetch_optional(db).await
}

pub async fn request_release_on_delete(
    pool: &PgPool,
    thread: &str,
    provider: &ProviderKind,
    token_hash: &str,
) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    lock_thread_claim(&mut tx, thread).await?;
    let bound = sqlx::query(
        "SELECT 1 FROM external_threads e JOIN sessions s ON s.channel_id=e.thread_id
         WHERE e.thread_id=$1 AND s.provider=$2 AND s.discord_token_hash=$3
           AND e.bind_state IN ('registered','managed') AND NOT e.release_requested
         FOR UPDATE OF e",
    )
    .bind(thread)
    .bind(provider.as_str())
    .bind(token_hash)
    .fetch_optional(&mut *tx)
    .await?;
    if bound.is_some() {
        request_release(&mut *tx, thread).await?;
    }
    tx.commit().await
}

pub(crate) async fn mark_managed(db: impl sqlx::PgExecutor<'_>, channel: u64) -> sqlx::Result<()> {
    sqlx::query("UPDATE external_threads SET bind_state='managed' WHERE thread_id=$1 AND bind_state='registered'")
        .bind(channel.to_string()).execute(db).await.map(drop)
}

pub async fn close_retired(pool: &PgPool, node: &str, root: &std::path::Path) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    let mark = "UPDATE external_threads SET bind_state='released' WHERE thread_id=$1";
    for raw in sqlx::query(
        "SELECT s.id,s.session_key,s.provider,s.identity_kind,s.discord_token_hash,s.channel_id,s.status,s.hosted_execution
         FROM external_threads e JOIN sessions s ON s.channel_id=e.thread_id AND s.thread_channel_id=e.thread_id
         JOIN intake_session_owners o ON o.raw_channel_id=e.thread_id AND o.provider=s.provider
         WHERE e.bind_state IS NULL AND NOT e.release_requested AND s.status='disconnected'
           AND s.external_source_key IS NULL AND s.claude_session_id IS NULL AND s.raw_provider_session_id IS NULL
           AND s.instance_id=$1 AND s.hosted_execution #>> '{owner,owner_node}'=$1
           AND s.hosted_execution #>> '{location,execution_node}'=$1 AND s.hosted_execution #>> '{owner,runtime_root}'=$2
           AND o.owner_instance_id=$1 AND o.status='released' AND o.adopted_from_session
           AND o.generation::text=s.hosted_execution #>> '{ownership,external_owned,owner_generation}'
           AND NOT EXISTS (SELECT 1 FROM intake_session_owners WHERE raw_channel_id=e.thread_id AND status='active')
           AND NOT EXISTS (SELECT 1 FROM sessions WHERE channel_id=e.thread_id AND id<>s.id)
         FOR UPDATE OF e,s,o SKIP LOCKED")
        .bind(node).bind(root.display().to_string()).fetch_all(&mut *tx).await?
    {
        if let HostedLookup::Found(row) = HostedLookup::from_session_row(&raw)
            && let (Some(key), HostedRecord::Known(record)) = (row.session_key(), &row.record)
            && record.external().is_some()
            && http_force::detach_retired(&mut tx, row.session_id(), key, record).await?
        {
            let id = &record.owner.channel_id;
            sqlx::query(mark).bind(id).execute(&mut *tx).await?;
        }
    }
    tx.commit().await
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
    let cancel = format!(
        "UPDATE intake_outbox
         SET status = 'failed_post_accept',
             completed_at = NOW(), last_error = 'external_session_unbound'
         WHERE channel_id = $1 AND status IN ({INTAKE_OUTBOX_OPEN_STATUSES_SQL})"
    );
    sqlx::query(sqlx::AssertSqlSafe(cancel))
        .bind(id)
        .execute(&mut *tx)
        .await?;
    Ok(Some(tx))
}

//! A boot snapshot authorizes a local channel host; every raw effect still checks PG.
use super::OwnershipGate;
use crate::db::dispatched_sessions::hosted_execution::record::{HostedExecution, HostedRecord};
use crate::services::tui_o::channel_policy::Candidate;
use crate::services::{cluster::intake_router_hook::owner_record::OwnerIdentity, session_host};
use serde_json::Value;
use sqlx::{Connection, PgConnection, PgPool};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionRef {
    Fresh,
    Bound(Value),
    ExternalAdopted(Box<HostedExecution>),
}

pub struct OwnerPermit {
    pub pool: PgPool,
    pub identity: OwnerIdentity,
    pub executor: String,
    pub generation: i64,
    #[cfg(any(test, feature = "test-support"))]
    pub session_ref: SessionRef,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) session_ref: SessionRef,
    gate: Arc<OwnershipGate>,
}

impl std::fmt::Debug for OwnerPermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnerPermit")
            .field("identity", &self.identity)
            .field("executor", &self.executor)
            .field("generation", &self.generation)
            .field("session_ref", &self.session_ref)
            .finish_non_exhaustive()
    }
}

impl OwnerPermit {
    pub fn gate(&self) -> Arc<OwnershipGate> {
        Arc::clone(&self.gate)
    }
    pub(crate) fn first_binding(&self, other: &Self) -> Option<Arc<Self>> {
        if self.identity != other.identity
            || self.executor != other.executor
            || self.generation != other.generation
            || !matches!(self.session_ref, SessionRef::Fresh)
            || !matches!(other.session_ref, SessionRef::Bound(_))
        {
            return None;
        }
        Some(Arc::new(Self {
            pool: other.pool.clone(),
            identity: other.identity.clone(),
            executor: other.executor.clone(),
            generation: other.generation,
            session_ref: other.session_ref.clone(),
            gate: self.gate(),
        }))
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn same_execution_for_test(&self, other: &Self) -> bool {
        self.same_execution(other)
    }

    pub(crate) fn external(&self) -> Option<&HostedExecution> {
        match &self.session_ref {
            SessionRef::ExternalAdopted(record) => Some(record),
            _ => None,
        }
    }

    pub(crate) fn same_execution(&self, other: &Self) -> bool {
        self.identity == other.identity
            && self.executor == other.executor
            && self.generation == other.generation
            && self.session_ref == other.session_ref
    }
}

#[derive(Clone, Debug)]
pub struct View {
    pub permit: Result<Arc<OwnerPermit>, String>,
    #[cfg(any(test, feature = "test-support"))]
    pub candidate: Candidate,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) candidate: Candidate,
    pub(crate) retained: Option<Arc<OwnerPermit>>,
    pub(crate) temporary: bool,
    pub(crate) remote_owner: Option<(String, bool)>,
}

impl View {
    #[cfg(unix)]
    pub(crate) fn permits_fresh_writer(
        &self,
        provider: &str,
        channel: u64,
        executor: &str,
    ) -> bool {
        !self.temporary
            && self.remote_owner.is_none()
            && self.permit.as_ref().is_ok_and(|permit| {
                matches!(permit.session_ref, SessionRef::Fresh)
                    && permit.executor == executor
                    && permit.identity.provider() == provider
                    && permit.identity.raw_channel_id() == channel.to_string()
                    && permit.gate().current().epoch().is_some()
            })
    }

    pub(crate) fn held(reason: String) -> Self {
        Self {
            permit: Err(reason),
            candidate: Candidate::new(crate::services::tui_o::channel_policy::Adoption::Held),
            retained: None,
            temporary: false,
            remote_owner: None,
        }
    }
    pub fn refuses_execution(&self) -> bool {
        self.permit.is_err() && !self.temporary && self.remote_owner.is_none()
    }

    pub fn verified(&self) -> Option<Arc<OwnerPermit>> {
        self.permit
            .as_ref()
            .ok()
            .cloned()
            .or_else(|| self.retained.clone())
    }
}

pub struct ReadError {
    pub reason: String,
    pub temporary: bool,
    pub remote_owner: Option<(String, bool)>,
}
impl ReadError {
    fn remote(executor: String, routed: bool) -> Self {
        Self {
            reason: format!("channel execution owner is {executor}"),
            temporary: false,
            remote_owner: (!executor.trim().is_empty()).then_some((executor, routed)),
        }
    }

    pub fn temporary(reason: impl ToString) -> Self {
        Self {
            reason: reason.to_string(),
            temporary: true,
            remote_owner: None,
        }
    }
    fn postgres(error: sqlx::Error) -> Self {
        if crate::db::retryable_pg_read(&error) {
            Self::temporary(error)
        } else {
            Self::identity(error)
        }
    }

    fn identity(reason: impl ToString) -> Self {
        Self {
            reason: reason.to_string(),
            temporary: false,
            remote_owner: None,
        }
    }
}

/// None denotes an unmanaged channel; errors must install a held view, never Legacy.
#[cfg(any(test, feature = "test-support"))]
pub async fn read(
    pool: &PgPool,
    provider: &str,
    channel: u64,
    local: &str,
    legacy_present: impl FnOnce() -> Result<bool, String>,
) -> Result<Option<Arc<OwnerPermit>>, String> {
    read_observation(pool, provider, channel, local, legacy_present)
        .await
        .map_err(|e| e.reason)
}

pub const OWNER_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
type Observation = Result<Option<Arc<OwnerPermit>>, ReadError>;

pub async fn adopted_remote(
    conn: &mut PgConnection,
    id: &OwnerIdentity,
    owner: &crate::services::cluster::intake_router_hook::owner_record::OwnerRecordSnapshot,
) -> Result<Option<ReadError>, sqlx::Error> {
    use crate::db::dispatched_sessions::hosted_execution::external;
    let Some(session) = external::load_external_by_thread_pg(conn, id.raw_channel_id()).await?
    else {
        return Ok(None);
    };
    Ok(match session.record {
        HostedRecord::Known(record)
            if record.adopted_by(
                id.provider(),
                id.raw_channel_id(),
                &owner.owner_instance_id,
                owner.generation,
            ) =>
        {
            Some(ReadError::remote(owner.owner_instance_id.clone(), true))
        }
        _ => None,
    })
}

pub async fn read_refresh(
    runtime_pool: &sqlx::PgPool,
    read_pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    local: &str,
    legacy_present: impl FnOnce() -> Result<bool, String>,
) -> (Observation, u64, Option<u64>) {
    let started = std::time::Instant::now();
    let mut acquired_at = None;
    let result = tokio::time::timeout(OWNER_READ_TIMEOUT, async {
        let mut conn = read_pool.acquire().await?;
        acquired_at = Some(std::time::Instant::now());
        Ok(read_observation_on(
            &mut conn,
            runtime_pool,
            provider,
            channel,
            local,
            legacy_present,
        )
        .await)
    })
    .await;
    let finished = std::time::Instant::now();
    let pool_wait_us = acquired_at
        .unwrap_or(finished)
        .duration_since(started)
        .as_micros() as u64;
    let execution_us = acquired_at.map(|at| finished.duration_since(at).as_micros() as u64);
    let (observation, outcome) = match result {
        Err(_) | Ok(Err(sqlx::Error::PoolTimedOut)) => (
            Err(ReadError::temporary("execution owner PG read timed out")),
            "timeout",
        ),
        Ok(Err(error)) => (Err(ReadError::temporary(error)), "failure"),
        Ok(Ok(observation)) => {
            let outcome = if observation.is_ok() {
                "success"
            } else {
                "failure"
            };
            (observation, outcome)
        }
    };
    crate::logging::pg_census::record_owner_refresh(
        "owner_cleanup.execution_refresh",
        outcome,
        pool_wait_us,
        execution_us,
    );
    tracing::debug!(
        provider,
        channel_id = channel,
        pool_wait_us,
        ?execution_us,
        outcome,
        "execution owner refresh read timing"
    );
    (observation, pool_wait_us, execution_us)
}

pub async fn read_observation(
    pool: &PgPool,
    provider: &str,
    channel: u64,
    local: &str,
    legacy_present: impl FnOnce() -> Result<bool, String>,
) -> Result<Option<Arc<OwnerPermit>>, ReadError> {
    let mut conn = pool.acquire().await.map_err(ReadError::temporary)?;
    read_observation_on(&mut conn, pool, provider, channel, local, legacy_present).await
}

/// An observation can use a reserved connection; fenced effects borrow from `runtime_pool`.
pub async fn read_observation_on(
    conn: &mut PgConnection,
    runtime_pool: &PgPool,
    provider: &str,
    channel: u64,
    local: &str,
    legacy_present: impl FnOnce() -> Result<bool, String>,
) -> Result<Option<Arc<OwnerPermit>>, ReadError> {
    let identity = OwnerIdentity::new(provider, &channel.to_string());
    // Read all authority rows from one snapshot without waiting for effect custody.
    let mut tx = conn
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .await
        .map_err(ReadError::postgres)?;
    sqlx::query("SET LOCAL lock_timeout='2s'")
        .execute(&mut *tx)
        .await
        .map_err(ReadError::postgres)?;
    let policy = crate::services::tui_o::cutover::writer_policy_channel(channel);
    let preference = crate::db::channel_home_preferences::read(
        &mut *tx,
        &OwnerIdentity::new(provider, &policy.to_string()),
    )
    .await
    .map_err(ReadError::postgres)?;
    let selected = preference
        .as_ref()
        .is_some_and(|h| h.home_instance_id.is_some());
    if let Some(home) = preference {
        crate::services::tui_o::cutover::with_boot_channels(|boot| {
            boot.map(|b| b.observe_home(policy, home))
        });
    }
    let adopted: Option<Value> = sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id=$1 AND hosted_execution -> 'ownership' IS NOT NULL")
        .bind(identity.raw_channel_id()).fetch_optional(&mut *tx).await.map_err(ReadError::postgres)?;
    let managed: Option<bool> = sqlx::query_scalar("SELECT (routing_plan #>> '{home_proof,o_home}') IS NOT NULL FROM intake_outbox WHERE provider=$1 AND channel_id=$2 AND routing_receipt_id IS NOT NULL ORDER BY id DESC LIMIT 1")
        .bind(identity.provider()).bind(identity.raw_channel_id()).fetch_optional(&mut *tx).await.map_err(ReadError::postgres)?;
    let owner: Option<(String, i64)> = sqlx::query_as("SELECT owner_instance_id,generation FROM intake_session_owners WHERE provider=$1 AND raw_channel_id=$2 AND status='active'")
        .bind(identity.provider()).bind(identity.raw_channel_id()).fetch_optional(&mut *tx).await.map_err(ReadError::postgres)?;
    if adopted.is_none()
        && !selected
        && managed.is_none()
        && owner.as_ref().is_none_or(|(executor, _)| executor == local)
    {
        return Ok(None);
    }
    let (executor, generation) = owner.ok_or_else(|| {
        ReadError::identity(if adopted.is_some() {
            "external session is no longer bound"
        } else {
            "managed channel has no active execution owner"
        })
    })?;
    if executor != local {
        return Err(ReadError::remote(executor, managed.unwrap_or(true)));
    }
    if let Some(adopted) = adopted {
        let HostedRecord::Known(record) = HostedRecord::decode(Some(&adopted)) else {
            return Err(ReadError::identity(
                "external adoption record is unreadable",
            ));
        };
        if !record.adopted_by(
            identity.provider(),
            identity.raw_channel_id(),
            local,
            generation,
        ) {
            return Err(ReadError::identity(
                "external adoption does not match its owner",
            ));
        }
        tx.rollback().await.map_err(ReadError::postgres)?;
        session_host::adopted::standing(&record)
            .await
            .map_err(|why| ReadError::temporary(format!("adopted session is not proven: {why}")))?;
        return Ok(Some(Arc::new(OwnerPermit {
            pool: runtime_pool.clone(),
            identity,
            executor,
            generation,
            session_ref: SessionRef::ExternalAdopted(record),
            gate: Arc::new(OwnershipGate::for_execution(generation)),
        })));
    }
    let binding: Option<Value> = sqlx::query_scalar("SELECT r.replay_preserved #> '{projection,binding}' FROM intake_outbox d JOIN intake_outbox r ON r.id=d.routing_receipt_id WHERE d.provider=$1 AND d.channel_id=$2 AND d.owner_instance_id=$3 AND d.owner_generation=$4 AND r.replay_preserved #> '{projection,binding}' IS NOT NULL ORDER BY d.id DESC LIMIT 1")
        .bind(identity.provider()).bind(identity.raw_channel_id()).bind(local).bind(generation).fetch_optional(&mut *tx).await.map_err(ReadError::postgres)?;
    let session_ref = match binding {
        Some(binding) => {
            validate_local(provider, channel, local, &binding).map_err(|error| ReadError {
                temporary: matches!(error, NativeRefFailure::Unavailable),
                reason: format!("original native incarnation ref: {error:?}"),
                remote_owner: None,
            })?;
            SessionRef::Bound(binding)
        }
        None if legacy_present().map_err(ReadError::temporary)? => {
            return Err(ReadError::identity(
                "local live session requires committed adoption",
            ));
        }
        None => SessionRef::Fresh,
    };
    tx.rollback().await.map_err(ReadError::postgres)?;
    Ok(Some(Arc::new(OwnerPermit {
        pool: runtime_pool.clone(),
        identity,
        executor,
        generation,
        session_ref,
        gate: Arc::new(OwnershipGate::for_execution(generation)),
    })))
}

#[derive(Debug)]
pub enum NativeRefFailure {
    Malformed,
    Unavailable,
    Changed,
}

pub fn native_identity(binding: &Value) -> Result<(&str, &str), NativeRefFailure> {
    use crate::domain::host_observation::hosts_sessions;
    if !binding["host"].as_str().is_some_and(hosts_sessions) {
        return Err(NativeRefFailure::Malformed);
    }
    let owner = binding["owner"]
        .as_str()
        .ok_or(NativeRefFailure::Malformed)?;
    let nonce = binding["execution_nonce"]
        .as_str()
        .ok_or(NativeRefFailure::Malformed)?;
    Ok((owner, nonce))
}

pub fn validate_local(
    provider: &str,
    channel: u64,
    local: &str,
    binding: &Value,
) -> Result<(), NativeRefFailure> {
    use crate::services::tui_prompt_dedupe::binding_context::{self, SpawnNonceMarker};
    let (owner, nonce) = native_identity(binding)?;
    if binding_context::observe_spawn_nonce_marker(owner) != SpawnNonceMarker::Known(nonce.into()) {
        return Err(
            if binding_context::observe_spawn_nonce_marker(owner) == SpawnNonceMarker::Unreadable {
                NativeRefFailure::Unavailable
            } else {
                NativeRefFailure::Changed
            },
        );
    }
    let context = binding_context::execution_context(provider, nonce)
        .map_err(|_| NativeRefFailure::Unavailable)?;
    if context.tmux_session != owner
        || context.channel_id != Some(channel)
        || context.host.as_deref() != Some(local)
        || binding["root"] != context.owner_runtime_root
        || context.owner_runtime_root != session_host::current_tmux_owner_marker()
    {
        return Err(NativeRefFailure::Changed);
    }
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests;

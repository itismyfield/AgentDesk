use super::OwnershipGate;
use crate::db::dispatched_sessions::hosted_execution::record::{
    HostedExecution, HostedRecord, HostedState,
};
use crate::services::tui_o::channel_policy::Candidate;
use crate::services::{cluster::intake_router_hook::owner_record::OwnerIdentity, session_host};
use serde_json::Value;
use sqlx::{Connection, PgConnection, PgPool};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionRef {
    Fresh,
    Bound(Box<HostedExecution>),
}

impl SessionRef {
    pub fn from_hosted(
        raw: Option<&Value>,
        provider: &str,
        channel: &str,
        executor: &str,
    ) -> Result<Self, ReadError> {
        match HostedRecord::decode(raw) {
            HostedRecord::Legacy => Ok(Self::Fresh),
            HostedRecord::Unknown(_) => Err(ReadError::identity("hosted execution is not settled")),
            HostedRecord::Known(r)
                if r.state != HostedState::Retired
                    && (r.owner.provider != provider
                        || r.owner.channel_id != channel
                        || r.owner.owner_node != executor
                        || r.location
                            .as_ref()
                            .is_some_and(|at| at.execution_node != executor)) =>
            {
                Err(ReadError::identity(
                    "hosted execution does not match its owner",
                ))
            }
            HostedRecord::Known(r) => Ok(match r.state {
                HostedState::Pending | HostedState::Retired => Self::Fresh,
                HostedState::Bound => Self::Bound(r),
            }),
        }
    }
}

pub struct OwnerPermit {
    pub pool: PgPool,
    pub identity: OwnerIdentity,
    pub executor: String,
    pub generation: i64,
    pub project_run: Option<uuid::Uuid>,
    pub session_ref: SessionRef,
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
    fn same_owner(&self, other: &Self) -> bool {
        self.identity == other.identity
            && self.executor == other.executor
            && self.generation == other.generation
            && self.project_run == other.project_run
    }

    pub(crate) fn refresh_binding(self: &Arc<Self>, other: &Self) -> Option<Arc<Self>> {
        if !self.same_owner(other) {
            return None;
        }
        if self.session_ref == other.session_ref {
            return Some(Arc::clone(self));
        }
        Some(Arc::new(Self {
            pool: other.pool.clone(),
            identity: other.identity.clone(),
            executor: other.executor.clone(),
            generation: other.generation,
            project_run: other.project_run,
            session_ref: other.session_ref.clone(),
            gate: self.gate(),
        }))
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn same_execution_for_test(&self, other: &Self) -> bool {
        self.same_owner(other) && self.session_ref == other.session_ref
    }
}

#[derive(Clone, Debug)]
pub struct View {
    pub permit: Result<Arc<OwnerPermit>, String>,
    pub(crate) channel_candidate: Option<Candidate>,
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

    pub(in crate::services::tui_o) fn identity(reason: impl ToString) -> Self {
        Self {
            reason: reason.to_string(),
            temporary: false,
            remote_owner: None,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub async fn read(
    pool: &PgPool,
    provider: &str,
    channel: u64,
    local: &str,
) -> Result<Option<Arc<OwnerPermit>>, String> {
    read_observation(pool, provider, channel, local)
        .await
        .map_err(|e| e.reason)
}

pub const OWNER_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
type Observation = Result<Option<Arc<OwnerPermit>>, ReadError>;

pub async fn read_refresh(
    runtime_pool: &sqlx::PgPool,
    read_pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    local: &str,
    home: Option<String>,
) -> (Observation, u64, Option<u64>) {
    let started = std::time::Instant::now();
    let mut acquired_at = None;
    let result = tokio::time::timeout(OWNER_READ_TIMEOUT, async {
        let mut conn = read_pool.acquire().await?;
        acquired_at = Some(std::time::Instant::now());
        Ok(read_observation_on(&mut conn, runtime_pool, provider, channel, local, home).await)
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

pub fn project_binding(
    config: &crate::config::Config,
    agent: &str,
    provider: &str,
    parent: u64,
) -> bool {
    config.agents.iter().filter(|a| a.id == agent).any(|a| {
        a.channels.get(provider).is_some_and(|c| {
            c.thread_inherit && c.channel_id().and_then(|id| id.parse::<u64>().ok()) == Some(parent)
        })
    })
}

pub async fn read_observation(
    pool: &PgPool,
    provider: &str,
    channel: u64,
    local: &str,
) -> Result<Option<Arc<OwnerPermit>>, ReadError> {
    read_observation_from(pool, provider, channel, local, None).await
}

pub async fn read_observation_from(
    pool: &PgPool,
    provider: &str,
    channel: u64,
    local: &str,
    home: Option<String>,
) -> Result<Option<Arc<OwnerPermit>>, ReadError> {
    let mut conn = pool.acquire().await.map_err(ReadError::temporary)?;
    read_observation_on(&mut conn, pool, provider, channel, local, home).await
}

pub async fn read_observation_on(
    conn: &mut PgConnection,
    runtime_pool: &PgPool,
    provider: &str,
    channel: u64,
    local: &str,
    home: Option<String>,
) -> Result<Option<Arc<OwnerPermit>>, ReadError> {
    let identity = OwnerIdentity::new(provider, &channel.to_string());
    let mut tx = conn
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .await
        .map_err(ReadError::postgres)?;
    sqlx::query("SET LOCAL lock_timeout='2s'")
        .execute(&mut *tx)
        .await
        .map_err(ReadError::postgres)?;
    let policy = session_host::surface_policy::policy_channel(channel);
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
        session_host::thread_host::observe_home(policy, home.revision, home.home_instance_id);
    }
    let hosted: Option<Value> = sqlx::query_scalar(
        "SELECT hosted_execution FROM sessions WHERE channel_id=$2 AND hosted_execution IS NOT NULL
        AND (provider=$1 OR hosted_execution -> 'ownership' IS NOT NULL)
        ORDER BY (hosted_execution -> 'ownership' IS NOT NULL) DESC, id DESC LIMIT 1",
    )
    .bind(provider)
    .bind(identity.raw_channel_id())
    .fetch_optional(&mut *tx)
    .await
    .map_err(ReadError::postgres)?;
    if hosted
        .as_ref()
        .is_some_and(|r| r.get("ownership").is_some())
    {
        return Err(ReadError::identity("external session is no longer bound"));
    }
    let managed: Option<bool> = sqlx::query_scalar("SELECT (routing_plan #>> '{home_proof,o_home}') IS NOT NULL FROM intake_outbox WHERE provider=$1 AND channel_id=$2 AND routing_receipt_id IS NOT NULL
        AND (routing_state='admitted' OR EXISTS(SELECT 1 FROM intake_session_owners WHERE provider=$1 AND raw_channel_id=$2)) ORDER BY id DESC LIMIT 1")
        .bind(identity.provider()).bind(identity.raw_channel_id()).fetch_optional(&mut *tx).await.map_err(ReadError::postgres)?;
    let owner: Option<(String, i64, Option<uuid::Uuid>)> = sqlx::query_as(
        "SELECT o.owner_instance_id,o.generation,COALESCE(p.project_run_id,p.project_handoff_id)
         FROM adk_latest_owner($1,$2) o
         LEFT JOIN intake_session_owners p ON p.provider=$1 AND p.raw_channel_id=$2
            AND p.generation=o.generation AND COALESCE(p.project_run_id,p.project_handoff_id) IS NOT NULL
         WHERE o.status='active' AND p.routing_cleanup IS NULL",
    )
    .bind(identity.provider())
    .bind(identity.raw_channel_id())
    .fetch_optional(&mut *tx)
    .await
    .map_err(ReadError::postgres)?;
    let requires_owner = managed.is_some()
        || owner.as_ref().is_some_and(|(executor, _, run)| {
            selected || run.is_some() || home.is_some_and(|home| home != *executor)
        });
    if !requires_owner
        && owner
            .as_ref()
            .is_none_or(|(executor, ..)| executor == local)
    {
        return Ok(None);
    }
    let (executor, generation, project_run) = owner
        .ok_or_else(|| ReadError::identity("managed channel has no active execution owner"))?;
    if executor != local {
        return Err(ReadError::remote(executor, managed.unwrap_or(true)));
    }
    if let Some(run) = project_run {
        let stage: Option<(String, String)> = sqlx::query_as(
            "SELECT executor->>'agent', evidence->>'parent' FROM stage_runs
             WHERE id=$1 AND node_id=$2 AND executor->>'provider'=$3 AND evidence->>'thread_id'=$4
               AND (evidence->'cancel' IS DISTINCT FROM 'true' AND evidence->'released' IS DISTINCT FROM 'true'
                 OR EXISTS (SELECT FROM intake_session_owners WHERE project_handoff_id=$1
                    AND provider=$3 AND raw_channel_id=$4 AND generation=$5 AND status='active'))",
        )
        .bind(run)
        .bind(local)
        .bind(identity.provider())
        .bind(identity.raw_channel_id())
        .bind(generation)
        .fetch_optional(&mut *tx)
        .await
        .map_err(ReadError::postgres)?;
        let bound = stage.is_some_and(|(agent, parent)| {
            parent.parse::<u64>().is_ok_and(|parent| {
                (policy == channel || policy == parent)
                    && crate::config::snapshot()
                        .is_some_and(|config| project_binding(&config, &agent, provider, parent))
            })
        });
        if !bound {
            return Err(ReadError::identity("invalid stage thread"));
        }
    }
    tx.rollback().await.map_err(ReadError::postgres)?;
    let session_ref =
        SessionRef::from_hosted(hosted.as_ref(), provider, identity.raw_channel_id(), local)?;
    Ok(Some(Arc::new(OwnerPermit {
        pool: runtime_pool.clone(),
        identity,
        executor,
        generation,
        project_run,
        session_ref,
        gate: OwnershipGate::for_execution(generation).shared(),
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

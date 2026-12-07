use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use serde_json::Value;
use sqlx::{PgPool, Row};

use crate::config::{ClusterConfig, ClusterRole, Config};
use crate::db::postgres::AdvisoryLockLease;
use crate::services::cluster::dispatch_hooks::DispatchQueueHooks;
use crate::services::cluster::session_routing::worker_api_base_url_from_capabilities;

mod leader_lease;
use leader_lease::LeaderLease;

pub const CLUSTER_LEADER_ADVISORY_LOCK_ID: i64 = 7_801_100;

pub use super::capability_routing::{
    CapabilityRouteCandidate, CapabilityRouteDecision, explain_capability_match,
    select_capability_route,
};
pub use super::intake_worker_capabilities::{
    GatewayWaiterGuard, node_awaits_gateway, node_supports_intake_provider,
    node_supports_intake_request, refresh_worker_node_runtime_capabilities,
    register_intake_worker_provider,
};
use super::intake_worker_capabilities::{
    capabilities_with_runtime_state, registration_capabilities,
};

#[derive(Clone, Debug)]
pub struct ClusterRuntime {
    enabled: bool,
    instance_id: String,
    configured_role: ClusterRole,
    effective_role: ClusterRole,
    leader_active: Arc<AtomicBool>,
}

impl ClusterRuntime {
    pub(crate) fn single_node() -> Self {
        // Cache the synthetic id so the intake-routing leader hook
        // sees a stable answer in single-node mode too.
        let _ = SELF_INSTANCE_ID.set("single-node".to_string());
        Self {
            enabled: false,
            instance_id: "single-node".to_string(),
            configured_role: ClusterRole::Hub,
            effective_role: ClusterRole::Hub,
            leader_active: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn is_leader(&self) -> bool {
        !self.enabled || self.leader_active.load(Ordering::Acquire)
    }

    /// Builds an enabled runtime whose leadership is controlled by the caller's flag.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test_with_leader(leader_active: Arc<AtomicBool>) -> Self {
        Self {
            enabled: true,
            instance_id: "test-node".to_string(),
            configured_role: ClusterRole::Auto,
            effective_role: ClusterRole::Runner,
            leader_active,
        }
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub async fn wait_until_not_leader(&self) {
        if !self.enabled {
            std::future::pending::<()>().await;
            return;
        }
        loop {
            if !self.is_leader() {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    // reason: the leadership-transition test exercises this wait directly.
    #[allow(dead_code)]
    pub(crate) async fn wait_until_leader(&self) {
        if !self.enabled {
            return;
        }
        loop {
            if self.is_leader() {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    pub(crate) fn describe_for_log(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.enabled,
            "instance_id": self.instance_id,
            "configured_role": self.configured_role.as_str(),
            "effective_role": self.effective_role.as_str(),
            "is_leader": self.is_leader(),
        })
    }
}

fn auto_node_can_attempt_leadership(config: &Config) -> bool {
    config.discord.bots.values().any(|bot| {
        bot.token
            .as_deref()
            .is_some_and(|token| !token.trim().is_empty())
    })
}

pub async fn bootstrap(
    config: &Config,
    pg_pool: Option<PgPool>,
    hooks: DispatchQueueHooks,
    wait_for_leader_workers: fn() -> BoxFuture<'static, ()>,
) -> ClusterRuntime {
    if !config.cluster.enabled {
        tracing::info!("[cluster] disabled; running in standalone hub mode");
        return ClusterRuntime::single_node();
    }

    let Some(pool) = pg_pool else {
        tracing::warn!("[cluster] enabled but PostgreSQL pool is unavailable; disabling cluster");
        return ClusterRuntime::single_node();
    };

    let instance_id = resolve_instance_id(&config.cluster);
    // Share the registered instance ID with the intake-routing leader hook.
    let _ = SELF_INSTANCE_ID.set(instance_id.clone());
    let hostname = crate::services::platform::hostname_short();
    let configured_role = config.cluster.role;
    let leader_eligible = match configured_role {
        ClusterRole::Runner => false,
        ClusterRole::Auto => auto_node_can_attempt_leadership(config),
        ClusterRole::Hub => true,
    };
    let leader_lease = if leader_eligible {
        AdvisoryLockLease::try_acquire(&pool, CLUSTER_LEADER_ADVISORY_LOCK_ID, "cluster-leader")
            .await
            .unwrap_or_else(|error| {
                tracing::warn!("[cluster] leader lease acquisition failed: {error}");
                None
            })
    } else {
        if configured_role == ClusterRole::Auto {
            tracing::info!(
                instance_id,
                "[cluster] auto node has no configured Discord gateway token; registering as runner standby"
            );
        }
        None
    };
    let effective_role = if leader_lease.is_some() {
        ClusterRole::Hub
    } else {
        ClusterRole::Runner
    };
    let leader_active = Arc::new(AtomicBool::new(leader_lease.is_some()));
    let labels = serde_json::Value::Array(
        config
            .cluster
            .labels
            .iter()
            .map(|label| serde_json::Value::String(label.clone()))
            .collect(),
    );
    let base_capabilities = super::session_routing::node_capabilities(&config);
    super::machine_resources::spawn(
        config.cluster.heartbeat_interval_secs,
        config.cluster.api_base_url.as_deref(),
    );
    crate::services::session_forwarding::probe::spawn(
        config.clone(),
        pool.clone(),
        instance_id.clone(),
    );
    super::attachment_transfer::temporary::spawn_cleanup();
    let capabilities = capabilities_with_runtime_state(&base_capabilities);
    let pid = std::process::id() as i32;

    if let Err(error) = upsert_worker_node(
        &pool,
        &instance_id,
        &hostname,
        pid,
        configured_role,
        effective_role,
        &labels,
        &capabilities,
        true,
    )
    .await
    {
        tracing::warn!("[cluster] worker node registration failed: {error}");
    }
    super::readiness::spawn_probe(config.clone());
    if let Err(error) = upsert_worker_mcp_endpoints(&pool, &instance_id, &capabilities).await {
        tracing::warn!("[cluster] worker MCP endpoint registration failed: {error}");
    }
    if should_wake_wait_queue_after_node_join(&leader_active) {
        (hooks.wake_wait_queue)(
            pool.clone(),
            config.cluster.clone(),
            "node_join",
            "cluster_node_join",
            None,
        );
    }

    let stale_reassignment_pool = pool.clone();
    let stale_reassignment_config = config.cluster.clone();
    spawn_stale_claim_owner_reassignment_loop(
        stale_reassignment_pool,
        stale_reassignment_config,
        leader_active.clone(),
        hooks.reassign_stale_claim_owners,
    );

    crate::services::resident_loops::spawn_resident(
        "cluster_db_probe",
        run_db_probe(
            (*pool.connect_options()).clone(),
            instance_id.clone(),
            Duration::from_secs(config.cluster.heartbeat_interval_secs.max(1)),
        ),
    );
    spawn_heartbeat_loop(
        pool,
        instance_id.clone(),
        hostname,
        pid,
        configured_role,
        labels,
        base_capabilities,
        config.cluster.heartbeat_interval_secs,
        config.cluster.lease_ttl_secs,
        LeaderLease::new(
            leader_lease,
            config.cluster.preferred_leader.as_deref(),
            &instance_id,
            leader_eligible,
            leader_active.clone(),
            wait_for_leader_workers,
        ),
    );

    let runtime = ClusterRuntime {
        enabled: true,
        instance_id,
        configured_role,
        effective_role,
        leader_active,
    };
    tracing::info!(cluster = %runtime.describe_for_log(), "[cluster] runtime bootstrapped");
    runtime
}

fn should_wake_wait_queue_after_node_join(leader_active: &AtomicBool) -> bool {
    leader_active.load(Ordering::Acquire)
}

pub(crate) async fn run_leader_intake_retry_maintenance_once(
    pool: &PgPool,
    instance_id: &str,
    stale_threshold_secs: u64,
    lease_ttl_secs: u64,
    retry: impl FnOnce() -> Option<(u32, u64)>,
) -> Result<Option<crate::db::intake_outbox::FailedPreAcceptSweepOutcome>, String> {
    mark_stale_worker_nodes_offline(pool, stale_threshold_secs, instance_id).await?;
    super::attachment_transfer::store::cleanup(pool)
        .await
        .map_err(|e| format!("attachment cleanup: {e}"))?;
    let Some((max_attempts, retry_authorization_secs)) = retry() else {
        return Ok(None);
    };
    super::pre_accept_sweep::sweep_failed_pre_accept_once(
        pool,
        instance_id,
        max_attempts,
        lease_ttl_secs,
        Some(retry_authorization_secs),
    )
    .await
    .map(Some)
    .map_err(|error| format!("sweep failed pre-accept intake routes: {error}"))
}

fn current_intake_retry_config() -> Option<(u32, u64)> {
    let config = crate::services::cluster::intake_routing_config::effective_intake_routing_config();
    config.mode_is_enforce().then(|| {
        (
            config.max_attempts_per_message,
            config.retry_authorization_secs,
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_heartbeat_loop(
    pool: PgPool,
    instance_id: String,
    hostname: String,
    pid: i32,
    configured_role: ClusterRole,
    labels: serde_json::Value,
    base_capabilities: serde_json::Value,
    heartbeat_interval_secs: u64,
    lease_ttl_secs: u64,
    mut leader_lease: LeaderLease,
) -> tokio::task::JoinHandle<()> {
    let leader_active = leader_lease.active_flag();
    let interval_secs = heartbeat_interval_secs.max(1);
    let stale_threshold_secs = lease_ttl_secs.max(interval_secs * 3);
    let resource_recorder = super::machine_resources::store::spawn_recorder(
        pool.clone(),
        instance_id.clone(),
        leader_active.clone(),
    );
    crate::services::resident_loops::spawn_resident("cluster_node_heartbeat", async move {
        let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await;
        // #3651: throttle for the leader-only stale-GC backpressure yield log.
        let mut last_pressure_log = Instant::now() - crate::db::postgres::BACKPRESSURE_LOG_THROTTLE;
        loop {
            leader_lease
                .wait_until_heartbeat(&pool, &instance_id, &mut interval)
                .await;
            leader_lease
                .on_heartbeat(&pool, &instance_id, interval_secs)
                .await;
            let current_effective_role = if leader_active.load(Ordering::Acquire) {
                ClusterRole::Hub
            } else {
                ClusterRole::Runner
            };
            let capabilities = capabilities_with_runtime_state(&base_capabilities);
            if let Err(error) = upsert_worker_node(
                &pool,
                &instance_id,
                &hostname,
                pid,
                configured_role,
                current_effective_role,
                &labels,
                &capabilities,
                false,
            )
            .await
            {
                tracing::warn!("[cluster] heartbeat failed: {error}");
            } else if let Some(sample) = capabilities.get("machine_resources")
                && resource_recorder.try_send(sample.clone()).is_err()
            {
                tracing::debug!("[cluster] machine sample dropped while recorder is busy");
            }
            if let Err(error) =
                upsert_worker_mcp_endpoints(&pool, &instance_id, &capabilities).await
            {
                tracing::warn!("[cluster] heartbeat MCP endpoint sync failed: {error}");
            }
            // Defer stale-node cleanup under pool pressure while keeping the heartbeat live.
            if leader_active.load(Ordering::Acquire) {
                let throttle = crate::db::postgres::BACKPRESSURE_LOG_THROTTLE;
                if crate::db::postgres::background_should_yield(&pool) {
                    if last_pressure_log.elapsed() >= throttle {
                        tracing::debug!("[cluster] stale GC yielding under pool pressure");
                        last_pressure_log = Instant::now();
                    }
                } else {
                    match run_leader_intake_retry_maintenance_once(
                        &pool,
                        &instance_id,
                        stale_threshold_secs,
                        lease_ttl_secs,
                        current_intake_retry_config,
                    )
                    .await
                    {
                        Ok(
                            None
                            | Some(crate::db::intake_outbox::FailedPreAcceptSweepOutcome::Empty),
                        ) => {}
                        Ok(Some(outcome)) => tracing::debug!(
                            ?outcome,
                            "[cluster] swept failed pre-accept intake route"
                        ),
                        Err(error) => tracing::warn!(
                            "[cluster] leader intake retry maintenance failed: {error}"
                        ),
                    }
                }
            }
        }
    })
}

const DB_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Probes DB reachability through one dedicated connection per node, outside the pool and leases.
/// Pool reconnects cannot mask an outage from this probe.
async fn run_db_probe(
    options: sqlx::postgres::PgConnectOptions,
    instance_id: String,
    every: Duration,
) {
    use sqlx::Connection;
    let options = options.application_name("agentdesk-db-probe");
    let (mut conn, mut up, mut down_at) = (None::<sqlx::PgConnection>, true, None::<Instant>);
    let mut tick = tokio::time::interval(every);
    loop {
        tick.tick().await;
        let ok = match conn.as_mut() {
            Some(c) => matches!(
                tokio::time::timeout(DB_PROBE_TIMEOUT, sqlx::query("SELECT 1").execute(c)).await,
                Ok(Ok(_))
            ),
            None => match tokio::time::timeout(
                DB_PROBE_TIMEOUT,
                sqlx::PgConnection::connect_with(&options),
            )
            .await
            {
                Ok(Ok(c)) => {
                    conn = Some(c);
                    true
                }
                _ => false,
            },
        };
        if !ok {
            conn = None;
        }
        if std::mem::replace(&mut up, ok) != ok {
            let down_ms = ok
                .then(|| down_at.take())
                .flatten()
                .map(|since| since.elapsed().as_millis() as u64);
            if !ok {
                down_at = Some(Instant::now());
            }
            crate::services::observability::record_cluster_event(
                if ok {
                    "db_recovered"
                } else {
                    "db_disconnected"
                },
                "node_registry",
                None,
                serde_json::json!({"instance_id": instance_id, "scope": "db_probe", "down_ms": down_ms}),
            );
        }
    }
}

fn spawn_stale_claim_owner_reassignment_loop(
    pool: PgPool,
    cluster_config: ClusterConfig,
    leader_active: Arc<AtomicBool>,
    reassign: for<'a> fn(&'a PgPool, &'a ClusterConfig) -> BoxFuture<'a, Result<usize, String>>,
) {
    let interval_secs = cluster_config.heartbeat_interval_secs.max(1);
    crate::services::resident_loops::spawn_resident("cluster_claim_reassignment", async move {
        let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // #3651: throttle for the backpressure yield log.
        let mut last_pressure_log = Instant::now() - crate::db::postgres::BACKPRESSURE_LOG_THROTTLE;
        loop {
            interval.tick().await;
            if !leader_active.load(Ordering::Acquire) {
                continue;
            }
            // Defer the reassignment transaction until foreground pool pressure clears.
            if crate::db::postgres::background_should_yield(&pool) {
                if last_pressure_log.elapsed() >= crate::db::postgres::BACKPRESSURE_LOG_THROTTLE {
                    tracing::warn!(
                        "[cluster] yielding stale dispatch_outbox claim-owner reassignment to foreground under pool pressure"
                    );
                    last_pressure_log = Instant::now();
                }
                continue;
            }
            match reassign(&pool, &cluster_config).await {
                Ok(0) => {}
                Ok(count) => {
                    tracing::info!(
                        count,
                        "[cluster] reassigned stale dispatch_outbox claim owners"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        error,
                        "[cluster] stale dispatch_outbox claim-owner reassignment failed"
                    );
                }
            }
        }
    });
}

async fn mark_stale_worker_nodes_offline(
    pool: &PgPool,
    stale_threshold_secs: u64,
    self_instance_id: &str,
) -> Result<u64, String> {
    let result = sqlx::query(
        r#"UPDATE worker_nodes
            SET status = 'offline'
          WHERE status = 'online'
            AND instance_id <> $2
            AND EXTRACT(EPOCH FROM (NOW() - last_heartbeat_at)) > GREATEST($1::BIGINT,
                2 * jsonb_path_query_first(capabilities,
                    '$.cluster_heartbeat_interval_secs ? (@.type() == "number")')::DOUBLE PRECISION)"#,
    )
    .bind(stale_threshold_secs.max(1) as i64)
    .bind(self_instance_id)
    .execute(pool)
    .await
    .map_err(|error| format!("mark stale worker_nodes offline: {error}"))?;
    let affected = result.rows_affected();
    if affected > 0 {
        tracing::info!(
            stale_threshold_secs,
            affected,
            "[cluster] flipped stale worker_nodes to offline"
        );
    }
    Ok(affected)
}

/// TIMESTAMPTZ start of this process; the column does not accept epoch milliseconds.
fn process_started_at() -> chrono::DateTime<chrono::Utc> {
    let started_at_ms = crate::services::process_boot::initialize().started_at_ms;
    chrono::DateTime::from_timestamp_millis(started_at_ms).unwrap_or_else(chrono::Utc::now)
}

#[allow(clippy::too_many_arguments)]
async fn upsert_worker_node(
    pool: &PgPool,
    instance_id: &str,
    hostname: &str,
    pid: i32,
    configured_role: ClusterRole,
    effective_role: ClusterRole,
    labels: &serde_json::Value,
    capabilities: &serde_json::Value,
    registering: bool,
) -> Result<(), String> {
    // Retain a coherent previous gateway observation at boot. Its embedded
    // probe expiry still applies, and it is only read by gateway admission.
    sqlx::query(
        r#"
        INSERT INTO worker_nodes (
            instance_id, hostname, process_id, role, effective_role, status,
            labels, capabilities, last_heartbeat_at, started_at, updated_at
        )
        VALUES ($1, $2, $3, $4, $5, 'online', $6, $7, NOW(), $8, NOW())
        ON CONFLICT (instance_id) DO UPDATE SET
            hostname = EXCLUDED.hostname,
            process_id = EXCLUDED.process_id,
            role = EXCLUDED.role,
            effective_role = EXCLUDED.effective_role,
            status = 'online',
            labels = EXCLUDED.labels,
            capabilities = EXCLUDED.capabilities || CASE
                WHEN $9
                    AND worker_nodes.capabilities->'execution_readiness' <> 'null'::jsonb
                    AND worker_nodes.capabilities->'discord_gateway_candidates' <> '{}'::jsonb
                THEN jsonb_build_object('discord_gateway_restart', jsonb_build_object(
                    'execution_readiness', worker_nodes.capabilities->'execution_readiness',
                    'discord_gateway_candidates', worker_nodes.capabilities->'discord_gateway_candidates'
                ))
                WHEN worker_nodes.capabilities ? 'discord_gateway_restart'
                THEN jsonb_build_object('discord_gateway_restart', worker_nodes.capabilities->'discord_gateway_restart')
                ELSE '{}'::jsonb
            END,
            last_heartbeat_at = NOW(),
            started_at = EXCLUDED.started_at,
            updated_at = NOW()
        "#,
    )
    .bind(instance_id)
    .bind(hostname)
    .bind(pid)
    .bind(configured_role.registry_value())
    .bind(effective_role.registry_value())
    .bind(labels)
    .bind(registration_capabilities(capabilities))
    .bind(process_started_at())
    .bind(registering)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|error| format!("upsert worker_nodes: {error}"))
}

async fn upsert_worker_mcp_endpoints(
    pool: &PgPool,
    instance_id: &str,
    capabilities: &Value,
) -> Result<(), String> {
    let mut endpoint_names = Vec::new();
    let Some(mcp) = capabilities.get("mcp") else {
        sqlx::query("DELETE FROM worker_mcp_endpoints WHERE instance_id = $1")
            .bind(instance_id)
            .execute(pool)
            .await
            .map_err(|error| format!("clear worker_mcp_endpoints: {error}"))?;
        return Ok(());
    };

    match mcp {
        Value::Object(map) => {
            for (name, metadata) in map {
                if name.trim().is_empty() {
                    continue;
                }
                endpoint_names.push(name.clone());
                let healthy = metadata
                    .get("healthy")
                    .and_then(|value| value.as_bool())
                    .or_else(|| metadata.as_bool());
                sqlx::query(
                    r#"
                    INSERT INTO worker_mcp_endpoints (
                        instance_id, endpoint_name, healthy, metadata, last_checked_at, updated_at
                    )
                    VALUES ($1, $2, $3, $4, NOW(), NOW())
                    ON CONFLICT (instance_id, endpoint_name) DO UPDATE SET
                        healthy = EXCLUDED.healthy,
                        metadata = EXCLUDED.metadata,
                        last_checked_at = NOW(),
                        updated_at = NOW()
                    "#,
                )
                .bind(instance_id)
                .bind(name)
                .bind(healthy)
                .bind(metadata)
                .execute(pool)
                .await
                .map_err(|error| format!("upsert worker_mcp_endpoints: {error}"))?;
            }
        }
        Value::Array(names) => {
            for endpoint in names.iter().filter_map(|value| value.as_str()) {
                if endpoint.trim().is_empty() {
                    continue;
                }
                endpoint_names.push(endpoint.to_string());
                sqlx::query(
                    r#"
                    INSERT INTO worker_mcp_endpoints (
                        instance_id, endpoint_name, healthy, metadata, last_checked_at, updated_at
                    )
                    VALUES ($1, $2, NULL, '{}'::jsonb, NOW(), NOW())
                    ON CONFLICT (instance_id, endpoint_name) DO UPDATE SET
                        healthy = EXCLUDED.healthy,
                        metadata = EXCLUDED.metadata,
                        last_checked_at = NOW(),
                        updated_at = NOW()
                    "#,
                )
                .bind(instance_id)
                .bind(endpoint)
                .execute(pool)
                .await
                .map_err(|error| format!("upsert worker_mcp_endpoints: {error}"))?;
            }
        }
        _ => {}
    }

    sqlx::query(
        "DELETE FROM worker_mcp_endpoints
          WHERE instance_id = $1
            AND NOT (endpoint_name = ANY($2))",
    )
    .bind(instance_id)
    .bind(endpoint_names)
    .execute(pool)
    .await
    .map_err(|error| format!("prune worker_mcp_endpoints: {error}"))?;
    Ok(())
}

pub use crate::services::platform::{SELF_INSTANCE_ID, resolve_self_instance_id_without_config};

/// Waits up to `max_wait` for the registered instance ID before using the hostname/PID fallback.
pub async fn wait_for_self_instance_id(max_wait: std::time::Duration) -> String {
    let start = std::time::Instant::now();
    while SELF_INSTANCE_ID.get().is_none() {
        if start.elapsed() >= max_wait {
            tracing::warn!(
                elapsed_ms = start.elapsed().as_millis() as u64,
                "[cluster] wait_for_self_instance_id timed out — falling back to hostname/PID"
            );
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    resolve_self_instance_id_without_config()
}

pub fn resolve_instance_id(config: &ClusterConfig) -> String {
    if let Some(value) = config
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return value.to_string();
    }
    if let Ok(value) = std::env::var("AGENTDESK_INSTANCE_ID")
        && !value.trim().is_empty()
    {
        return value.trim().to_string();
    }
    format!(
        "{}-{}",
        crate::services::platform::hostname_short(),
        std::process::id()
    )
}

pub async fn list_worker_nodes(
    pool: &PgPool,
    lease_ttl_secs: u64,
) -> Result<Vec<serde_json::Value>, String> {
    let rows = sqlx::query(
        r#"
        SELECT
            worker_nodes.instance_id,
            hostname,
            process_id,
            role,
            effective_role,
            CASE
                WHEN last_heartbeat_at < NOW() - ($1::BIGINT * INTERVAL '1 second') THEN 'offline'
                ELSE status
            END AS computed_status,
            labels,
            capabilities,
            COALESCE(active_dispatches.active_dispatch_count, 0)::BIGINT AS active_dispatch_count,
            execution_assignments.last_execution_assignment_at,
            (SELECT count(*) FROM node_execution_occupancy(worker_nodes.instance_id)) AS execution_occupied,
            (SELECT count(*) FROM node_execution_leases l WHERE l.instance_id=worker_nodes.instance_id AND l.expires_at>NOW()) AS execution_active,
            last_heartbeat_at,
            started_at,
            updated_at
        FROM worker_nodes
        LEFT JOIN node_execution_assignments execution_assignments ON execution_assignments.instance_id=worker_nodes.instance_id
        LEFT JOIN (
            SELECT claim_owner, COUNT(*)::BIGINT AS active_dispatch_count
              FROM dispatch_outbox
             WHERE status IN ('claimed', 'processing')
               AND claim_owner IS NOT NULL
             GROUP BY claim_owner
        ) active_dispatches ON active_dispatches.claim_owner = worker_nodes.instance_id
        ORDER BY last_heartbeat_at DESC, worker_nodes.instance_id ASC
        "#,
    )
    .bind(lease_ttl_secs.max(1) as i64)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("query worker_nodes: {error}"))?;

    Ok(rows
        .into_iter()
        .map(|row| {
            let capabilities = row
                .try_get::<Option<serde_json::Value>, _>("capabilities")
                .ok()
                .flatten()
                .unwrap_or_else(|| serde_json::json!({}));
            let api_base_url = worker_api_base_url_from_capabilities(&capabilities);
            let session_api_routable = api_base_url.is_some();
            serde_json::json!({
                "instance_id": row.try_get::<String, _>("instance_id").ok(),
                "hostname": row.try_get::<Option<String>, _>("hostname").ok().flatten(),
                "process_id": row.try_get::<Option<i32>, _>("process_id").ok().flatten(),
                "role": row.try_get::<Option<String>, _>("role").ok().flatten(),
                "effective_role": row.try_get::<Option<String>, _>("effective_role").ok().flatten(),
                "status": row.try_get::<Option<String>, _>("computed_status").ok().flatten(),
                "labels": row
                    .try_get::<Option<serde_json::Value>, _>("labels")
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| serde_json::json!([])),
                "capabilities": capabilities,
                "active_dispatch_count": row
                    .try_get::<Option<i64>, _>("active_dispatch_count")
                    .ok()
                    .flatten()
                    .unwrap_or(0),
                "execution_occupied": row.try_get::<i64,_>("execution_occupied").ok(),
                "execution_active": row.try_get::<i64,_>("execution_active").ok(),
                "last_execution_assignment_at": row.try_get::<Option<chrono::DateTime<chrono::Utc>>,_>("last_execution_assignment_at").ok().flatten(),
                "api_base_url": api_base_url,
                "session_api_routable": session_api_routable,
                "last_heartbeat_at": row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("last_heartbeat_at").ok().flatten(),
                "started_at": row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("started_at").ok().flatten(),
                "updated_at": row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("updated_at").ok().flatten(),
            })
        })
        .collect())
}
#[cfg(test)]
mod tests {
    use super::{
        AdvisoryLockLease, BoxFuture, CLUSTER_LEADER_ADVISORY_LOCK_ID, ClusterRole, ClusterRuntime,
        LeaderLease, PgPool, auto_node_can_attempt_leadership, current_intake_retry_config,
        select_capability_route, should_wake_wait_queue_after_node_join, upsert_worker_node,
    };
    use crate::config::{BotConfig, ClusterIntakeRoutingMode, Config};
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn intake_retry_tick_reads_each_hot_reload_snapshot() {
        let mut config = Config::default();
        config.cluster.intake_routing.enabled = true;
        use ClusterIntakeRoutingMode::{Enforce, Observe};
        for (mode, expected) in [(Enforce, true), (Observe, false), (Enforce, true)] {
            config.cluster.intake_routing.mode = mode;
            crate::config_live_reload::install(config.clone());
            assert_eq!(current_intake_retry_config().is_some(), expected);
        }
    }

    #[test]
    fn node_join_wake_runs_only_on_leader() {
        let leader = AtomicBool::new(true);
        assert!(should_wake_wait_queue_after_node_join(&leader));

        leader.store(false, Ordering::Release);
        assert!(!should_wake_wait_queue_after_node_join(&leader));
    }

    #[test]
    fn auto_node_leadership_requires_configured_gateway_token() {
        let mut config = Config::default();
        config.discord.bots.clear();
        assert!(!auto_node_can_attempt_leadership(&config));
        let name = "codex".to_owned();
        for (token, eligible) in [("   ", false), ("token", true)] {
            let bot = BotConfig {
                token: Some(token.into()),
                ..BotConfig::default()
            };
            config.discord.bots.insert(name.clone(), bot);
            assert_eq!(auto_node_can_attempt_leadership(&config), eligible);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn wait_until_leader_follows_late_leadership_transition() {
        let leader_active = Arc::new(AtomicBool::new(false));
        let runtime = ClusterRuntime::for_test_with_leader(leader_active.clone());
        let wait = runtime.wait_until_leader();
        tokio::pin!(wait);
        assert!(futures::poll!(&mut wait).is_pending());
        leader_active.store(true, Ordering::Release);
        await_within(wait, WAIT_CAP).await;
    }

    fn labeled_node(id: &str, status: &str, label: &str, heartbeat: &str) -> serde_json::Value {
        json!({
            "instance_id": id,
            "status": status,
            "labels": [label],
            "capabilities": {"providers": ["codex"]},
            "last_heartbeat_at": heartbeat
        })
    }

    #[test]
    fn preferred_label_ranks_online_match_but_falls_back_to_online_candidate() {
        let preferred = |status| labeled_node("book", status, "mac-book", "2026-05-03T00:00:02Z");
        let fallback = labeled_node("mini", "online", "mac-mini", "2026-05-03T00:00:01Z");
        let route = json!({"preferred": {"labels": ["mac-book"]}});
        for (status, id, score) in [("offline", "mini", 0), ("online", "book", 1)] {
            let candidates =
                select_capability_route(&[fallback.clone(), preferred(status)], &route);
            assert_eq!(candidates[0].decision.instance_id.as_deref(), Some(id));
            assert_eq!(candidates[0].score, score);
        }
    }

    #[test]
    fn preferred_label_order_beats_newer_heartbeat() {
        let first_label = labeled_node("book", "online", "mac-book", "2026-05-03T00:00:01Z");
        let second_label_newer = labeled_node("mini", "online", "mac-mini", "2026-05-03T00:00:02Z");
        let route = json!({"preferred": {"labels": ["mac-book", "mac-mini"]}});

        let candidates = select_capability_route(&[second_label_newer, first_label], &route);
        assert_eq!(candidates[0].decision.instance_id.as_deref(), Some("book"));
        assert!(candidates[0].score > candidates[1].score);
    }

    async fn boot_row(pool: &PgPool) -> (i32, i64, serde_json::Value) {
        let (pid, started, capabilities): (_, chrono::DateTime<chrono::Utc>, _) = sqlx::query_as(
            "SELECT process_id, started_at, capabilities FROM worker_nodes WHERE instance_id='boot-row'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        (pid, started.timestamp_millis(), capabilities)
    }

    #[tokio::test]
    async fn registration_row_carries_one_boot_pg() {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let boot = crate::services::process_boot::initialize();
        let old_ms = 1_777_593_600_000; // 2026-05-01T00:00:00Z
        sqlx::query("INSERT INTO worker_nodes (instance_id, process_id, status, capabilities, last_heartbeat_at, started_at) VALUES ('boot-row', 1, 'online', $1, NOW(), to_timestamp($2::BIGINT / 1000.0))")
            .bind(json!({"running_build": {"boot_id": "old"}}))
            .bind(old_ms)
            .execute(&pool)
            .await
            .unwrap();
        // A capability refresh before this boot's first upsert keeps the old boot's values together.
        super::refresh_worker_node_runtime_capabilities(&pool, "boot-row")
            .await
            .unwrap();
        let (pid, started, capabilities) = boot_row(&pool).await;
        assert_eq!((pid, started), (1, old_ms));
        assert_eq!(capabilities["running_build"]["boot_id"], "old");
        let (labels, base) = (json!([]), json!({}));
        let register = || {
            super::upsert_worker_node(
                &pool,
                "boot-row",
                "host",
                4242,
                ClusterRole::Hub,
                ClusterRole::Hub,
                &labels,
                &base,
                true,
            )
        };
        register().await.unwrap();
        let (pid, started, capabilities) = boot_row(&pool).await;
        assert_eq!((pid, started), (4242, boot.started_at_ms));
        assert_eq!(capabilities["running_build"]["boot_id"], boot.id.as_str());
        sqlx::query("DELETE FROM worker_nodes WHERE instance_id='boot-row'")
            .execute(&pool)
            .await
            .unwrap();
        register().await.unwrap();
        assert_eq!(boot_row(&pool).await.1, boot.started_at_ms);
        pool.close().await;
        fixture.drop().await;
    }
    fn cluster_events(event_type: &str, instance_id: &str) -> Vec<serde_json::Value> {
        crate::services::observability::events::recent(usize::MAX)
            .into_iter()
            .filter(|event| {
                event.event_type == event_type && event.payload["instance_id"] == instance_id
            })
            .map(|event| event.payload)
            .collect()
    }

    async fn terminate(pool: &PgPool, pid: i32) {
        let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1, 5000)")
            .bind(pid)
            .fetch_one(pool)
            .await
            .unwrap();
        assert!(terminated, "terminate PostgreSQL session {pid}");
    }

    #[tokio::test]
    async fn db_probe_reports_disconnect_and_recovery_pg() {
        let _events = crate::services::observability::async_test_runtime_lock();
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let id = format!("probe-{}", uuid::Uuid::new_v4().simple());
        let probe = tokio::spawn(super::run_db_probe(
            (*pool.connect_options()).clone(),
            id.clone(),
            Duration::from_millis(100),
        ));
        let probe_pid = || async {
            sqlx::query_scalar::<_, i32>("SELECT pid FROM pg_stat_activity WHERE application_name='agentdesk-db-probe' AND datname=current_database()")
                .fetch_optional(&pool)
                .await
                .unwrap()
        };
        let pid = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(pid) = probe_pid().await {
                    break pid;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the probe opens its own session");
        terminate(&pool, pid).await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while cluster_events("db_recovered", &id).is_empty() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("a cut probe session is reported down, then up again");
        let lost = cluster_events("db_disconnected", &id);
        let back = cluster_events("db_recovered", &id);
        assert_eq!((lost.len(), back.len()), (1, 1));
        assert!(back[0]["down_ms"].is_u64(), "{back:?}");
        assert_ne!(probe_pid().await, Some(pid), "the probe reconnects");
        probe.abort();
        pool.close().await;
        fixture.drop().await;
    }

    fn no_leader_workers() -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    async fn try_leader_lock(pool: &PgPool) -> Option<AdvisoryLockLease> {
        AdvisoryLockLease::try_acquire(pool, CLUSTER_LEADER_ADVISORY_LOCK_ID, "cluster-leader")
            .await
            .unwrap()
    }

    async fn leader_lock_pid(pool: &PgPool, granted: bool) -> Option<i32> {
        sqlx::query_scalar(
            "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted = $2
              AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
              AND classid = 0 AND objid = $1::bigint::oid AND objsubid = 1",
        )
        .bind(CLUSTER_LEADER_ADVISORY_LOCK_ID)
        .bind(granted)
        .fetch_optional(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn leader_lease_returns_to_preferred_after_failover_pg() {
        const BACKUP_SECS: u64 = 1;
        const PREFERRED_SECS: u64 = 3;
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let original = try_leader_lock(&pool).await.unwrap();
        let (preferred_id, backup_id) = ("preferred", "backup");
        let preference = Some(preferred_id);
        let backup_active = Arc::new(AtomicBool::new(false));
        let preferred_active = Arc::new(AtomicBool::new(false));
        let fence_observed = Arc::new(AtomicBool::new(false));
        let wait_for_workers = || -> BoxFuture<'static, ()> {
            let (pool, active, observed) =
                (pool.clone(), backup_active.clone(), fence_observed.clone());
            Box::pin(async move {
                assert!(!active.load(Ordering::Acquire));
                assert!(leader_lock_pid(&pool, true).await.is_some());
                assert!(leader_lock_pid(&pool, false).await.is_some());
                observed.store(true, Ordering::Release);
            })
        };
        let mut backup = LeaderLease::new(
            None,
            preference,
            backup_id,
            true,
            backup_active.clone(),
            wait_for_workers,
        );
        backup.on_heartbeat(&pool, backup_id, BACKUP_SECS).await;
        assert!(!backup_active.load(Ordering::Acquire));
        terminate(&pool, original.session().pid).await;
        backup.on_heartbeat(&pool, backup_id, BACKUP_SECS).await;
        assert!(backup_active.load(Ordering::Acquire));

        let mut preferred = LeaderLease::new(
            None,
            preference,
            preferred_id,
            true,
            preferred_active.clone(),
            no_leader_workers,
        );
        let acquire = async {
            let mut tick = tokio::time::interval(Duration::from_secs(PREFERRED_SECS));
            while !preferred_active.load(Ordering::Acquire) {
                preferred
                    .wait_until_heartbeat(&pool, preferred_id, &mut tick)
                    .await;
            }
        };
        let handback = async {
            while leader_lock_pid(&pool, false).await.is_none() {
                tokio::task::yield_now().await;
            }
            let mut config = Config::default();
            config.cluster.heartbeat_interval_secs = PREFERRED_SECS;
            let capabilities = super::super::session_routing::node_capabilities(&config);
            let mut tick = tokio::time::interval(Duration::from_secs(BACKUP_SECS));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Observe the first expiry at 8s, then skip the second expiry before publication at 17s.
            for elapsed in 0..=20 {
                tick.tick().await;
                if matches!(elapsed, 5..=7 | 14..=16) {
                    continue;
                }
                if matches!(elapsed, 0 | 9 | 17 | 20) {
                    upsert_worker_node(
                        &pool,
                        preferred_id,
                        "host",
                        std::process::id() as i32,
                        ClusterRole::Hub,
                        ClusterRole::Runner,
                        &json!([]),
                        &capabilities,
                        false,
                    )
                    .await
                    .unwrap();
                }
                backup.on_heartbeat(&pool, backup_id, BACKUP_SECS).await;
                let active = backup_active.load(Ordering::Acquire);
                assert_eq!(active, elapsed < 20, "backup leadership at tick {elapsed}");
            }
        };
        await_within(futures::future::join(acquire, handback), WAIT_CAP).await;
        assert!(fence_observed.load(Ordering::Acquire));
        assert!(try_leader_lock(&pool).await.is_none());
        drop((preferred, backup, original));
        pool.close().await;
        fixture.drop().await;
    }

    #[tokio::test]
    async fn leader_lease_loss_records_one_self_fence_pg() {
        let _events = crate::services::observability::async_test_runtime_lock();
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let id = format!("leader-{}", uuid::Uuid::new_v4().simple());
        let lease = try_leader_lock(&pool).await.unwrap();
        let pid = lease.session().pid;
        let leader_active = Arc::new(AtomicBool::new(true));
        let heartbeat = super::spawn_heartbeat_loop(
            pool.clone(),
            id.clone(),
            "host".into(),
            1,
            ClusterRole::Hub,
            json!([]),
            json!({}),
            1,
            30,
            LeaderLease::new(
                Some(lease),
                None,
                &id,
                true,
                leader_active.clone(),
                no_leader_workers,
            ),
        );
        terminate(&pool, pid).await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while cluster_events("self_fence", &id).is_empty() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("losing the leader session is recorded");
        // Two more heartbeats: the re-acquired lease survives its next keepalive without a second record.
        let beat = || async {
            sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
                "SELECT last_heartbeat_at FROM worker_nodes WHERE instance_id=$1",
            )
            .bind(&id)
            .fetch_optional(&pool)
            .await
            .unwrap()
        };
        for _ in 0..2 {
            let seen = beat().await;
            tokio::time::timeout(Duration::from_secs(10), async {
                while beat().await == seen {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("heartbeat keeps ticking");
        }
        let fences = cluster_events("self_fence", &id);
        assert_eq!(fences.len(), 1, "{fences:?}");
        assert_eq!(fences[0]["component"], "cluster_leader");
        assert!(
            leader_active.load(Ordering::Acquire),
            "failover re-acquires the free lock"
        );
        heartbeat.abort();
        pool.close().await;
        fixture.drop().await;
    }
}

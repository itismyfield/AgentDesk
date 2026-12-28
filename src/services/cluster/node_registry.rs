use std::sync::Arc;
#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use sqlx::{PgPool, Row};

use crate::config::{ClusterConfig, ClusterRole, Config};
use crate::db::postgres::AdvisoryLockLease;
use crate::services::cluster::session_routing::worker_api_base_url_from_capabilities;

pub mod force_kill;
mod leader_lease;
mod registration;
use leader_lease::{LeaderAuthority, LeaderLease};
use registration::{BootRegistration, WorkerNodeRegistration, upsert_worker_node};

pub static CHANNEL_PRESENCE: std::sync::OnceLock<fn() -> serde_json::Value> =
    std::sync::OnceLock::new();

pub fn online_hub(nodes: &[serde_json::Value]) -> Option<&serde_json::Value> {
    let mut hubs = nodes.iter().filter(|node| {
        node["status"] == "online"
            && node["effective_role"]
                .as_str()
                .and_then(|role| role.parse::<ClusterRole>().ok())
                == Some(ClusterRole::Hub)
    });
    hubs.next().filter(|_| hubs.next().is_none())
}

pub const CLUSTER_LEADER_ADVISORY_LOCK_ID: i64 = 7_801_100;

use super::intake_worker_capabilities::NodeState;
pub use super::intake_worker_capabilities::{
    GatewayWaiterGuard, node_awaits_gateway, node_supports_intake_provider,
    node_supports_intake_request, refresh_worker_node_runtime_capabilities,
    register_intake_worker_provider,
};

#[derive(Clone, Debug)]
pub struct ClusterRuntime {
    enabled: bool,
    instance_id: String,
    configured_role: ClusterRole,
    effective_role: ClusterRole,
    leadership: LeaderAuthority,
}

impl ClusterRuntime {
    fn single_node(instance_id: String) -> Self {
        let _ = SELF_INSTANCE_ID.set(instance_id.clone());
        Self {
            enabled: false,
            instance_id,
            configured_role: ClusterRole::Hub,
            effective_role: ClusterRole::Hub,
            leadership: LeaderAuthority::default(),
        }
    }

    pub fn leader_epoch(&self) -> Option<u64> {
        if self.enabled {
            self.leadership.epoch()
        } else {
            Some(0)
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test_with_leader(leader_active: Arc<AtomicBool>) -> Self {
        Self {
            enabled: true,
            instance_id: "test-node".to_string(),
            configured_role: ClusterRole::Auto,
            effective_role: ClusterRole::Runner,
            leadership: LeaderAuthority::for_test(leader_active),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn test_node(instance: &str, leader: bool) -> Self {
        Self {
            instance_id: instance.into(),
            ..Self::for_test_with_leader(Arc::new(AtomicBool::new(leader)))
        }
    }

    pub fn is_clustered(&self) -> bool {
        self.enabled
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub async fn wait_until_leader_epoch_ends(&self, epoch: u64) {
        if !self.enabled {
            std::future::pending::<()>().await;
            return;
        }
        loop {
            if self.leader_epoch() != Some(epoch) {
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
            "is_leader": self.leader_epoch().is_some(),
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

pub async fn restore_standalone_sessions(
    pool: &PgPool,
    cluster: &ClusterConfig,
) -> Result<(), sqlx::Error> {
    let previous = ClusterConfig::STANDALONE_NODE;
    if !cluster.enabled
        && let Some(node) = cluster.node_name().filter(|name| name != previous)
        && let Some(root) = crate::config::runtime_root()
    {
        sqlx::query(
            "UPDATE sessions SET instance_id = $1
             WHERE instance_id = $2 AND NOT replay_session_held(current_replay_receipt_id, active_dispatch_id)
               AND hosted_execution->'schema' = '1'::jsonb
               AND hosted_execution->'owner'->>'owner_node' = $1
               AND hosted_execution->'owner'->>'provider' = provider
               AND hosted_execution->'owner'->>'channel_id' = channel_id
               AND hosted_execution->'owner'->>'discord_token_hash' = discord_token_hash
               AND hosted_execution->'owner'->>'runtime_root' = $3
               AND hosted_execution->'source_ref'->>'runtime_root' = $3
               AND (hosted_execution->'location' = 'null'::jsonb
                    OR hosted_execution->'location'->>'execution_node' = $1)",
        )
        .bind(node)
        .bind(previous)
        .bind(root.display().to_string())
        .execute(pool)
        .await?;
    }
    Ok(())
}

pub async fn bootstrap(config: &Config, pg_pool: Option<PgPool>) -> ClusterRuntime {
    let instance_id = if !config.cluster.enabled || pg_pool.is_some() {
        resolve_instance_id(&config.cluster)
    } else {
        ClusterConfig::STANDALONE_NODE.to_owned()
    };
    force_kill::initialize(&instance_id, config.cluster.runtime_profile.is_full());
    if !config.cluster.enabled {
        tracing::info!("[cluster] disabled; running in standalone hub mode");
        return ClusterRuntime::single_node(instance_id);
    }

    let Some(pool) = pg_pool else {
        tracing::warn!("[cluster] enabled but PostgreSQL pool is unavailable; disabling cluster");
        return ClusterRuntime::single_node(instance_id);
    };

    let _ = SELF_INSTANCE_ID.set(instance_id.clone());
    let configured_role = config.cluster.role;
    let leader_eligible = match configured_role {
        ClusterRole::Runner => false,
        ClusterRole::Auto => auto_node_can_attempt_leadership(config),
        ClusterRole::Hub => true,
    };
    let heartbeat_secs = config.cluster.heartbeat_interval_secs.max(1);
    let ttl = Duration::from_secs(
        config
            .cluster
            .lease_ttl_secs
            .max(heartbeat_secs.saturating_mul(3)),
    );
    let leader_lease = if leader_eligible {
        LeaderLease::acquire(&pool, ttl)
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
    let leader_lease = LeaderLease::new(leader_lease, leader_eligible, ttl);
    let leadership = leader_lease.authority();
    let effective_role = if leadership.epoch().is_some() {
        ClusterRole::Hub
    } else {
        ClusterRole::Runner
    };
    let boot = BootRegistration::from_config(config);
    super::machine_resources::spawn(
        config.cluster.heartbeat_interval_secs,
        config.cluster.api_base_url.as_deref(),
    );
    crate::services::session_forwarding::probe::spawn(config.clone(), instance_id.clone());
    super::attachment_transfer::temporary::spawn_cleanup();
    let registered = boot
        .publish(&pool, &instance_id, configured_role, effective_role)
        .await
        .inspect_err(|error| tracing::warn!("[cluster] worker node registration failed: {error}"))
        .is_ok();
    spawn_probe(config.clone(), pool.clone(), instance_id.clone());
    spawn_heartbeat_loop(
        pool,
        instance_id.clone(),
        boot.hostname,
        boot.pid,
        configured_role,
        boot.labels,
        boot.base_capabilities,
        config.cluster.heartbeat_interval_secs,
        config.cluster.lease_ttl_secs,
        leader_lease,
        registered,
    );

    let runtime = ClusterRuntime {
        enabled: true,
        instance_id,
        configured_role,
        effective_role,
        leadership,
    };
    tracing::info!(cluster = %runtime.describe_for_log(), "[cluster] runtime bootstrapped");
    runtime
}

fn spawn_probe(config: Config, pool: PgPool, instance_id: String) {
    let config = Arc::new(config);
    tokio::spawn(async move {
        let mut published = false;
        loop {
            match super::readiness::refresh(config.clone()).await {
                Ok(_) if !published => {
                    published = refresh_worker_node_runtime_capabilities(&pool, &instance_id)
                        .await
                        .inspect_err(
                            |error| tracing::warn!(%error, "execution evidence publish failed"),
                        )
                        .is_ok();
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(?error, "cluster execution probe failed"),
            }
            tokio::time::sleep(super::readiness::PROBE_INTERVAL).await;
        }
    });
}

#[cfg(any(test, feature = "test-support"))]
pub async fn register_boot_for_tests(
    pool: &PgPool,
    config: &Config,
    effective: ClusterRole,
) -> Result<(), String> {
    let id = resolve_instance_id(&config.cluster);
    BootRegistration::from_config(config)
        .publish(pool, &id, config.cluster.role, effective)
        .await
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
    let stale_claim_secs =
        super::intake_routing_config::effective_intake_routing_config().stale_claim_recovery_secs;
    let recovered =
        crate::db::intake_outbox::sweep_stale_pre_accept_claims(pool, stale_claim_secs as i64)
            .await
            .map_err(|error| format!("recover stale intake claims: {error}"))?;
    if recovered > 0 {
        tracing::warn!(
            recovered,
            "[cluster] returned stale intake claims to pending"
        );
    }
    let retry = retry();
    let outcome = match retry {
        Some((max_attempts, retry_authorization_secs)) => Some(
            super::pre_accept_sweep::sweep_failed_pre_accept_once(
                pool,
                max_attempts,
                lease_ttl_secs,
                Some(retry_authorization_secs),
            )
            .await
            .map_err(|error| format!("sweep failed pre-accept intake routes: {error}"))?,
        ),
        None => None,
    };
    super::pre_accept_sweep::notify_exhausted_once(pool, retry)
        .await
        .map_err(|error| format!("notify exhausted intake routes: {error}"))?;
    Ok(outcome)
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
    mut registered: bool,
) -> tokio::task::JoinHandle<()> {
    let leadership = leader_lease.authority();
    let interval_secs = heartbeat_interval_secs.max(1);
    let stale_threshold_secs = lease_ttl_secs.max(interval_secs.saturating_mul(3));
    let resource_recorder =
        super::machine_resources::store::spawn_recorder(pool.clone(), instance_id.clone(), {
            let leadership = leadership.clone();
            move || leadership.epoch()
        });
    crate::services::resident_loops::spawn_resident("cluster_node_heartbeat", async move {
        let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await;
        let mut last_pressure_log: Option<Instant> = None;
        loop {
            interval.tick().await;
            leader_lease.on_heartbeat(&pool, &instance_id).await;
            let current_effective_role = if leadership.epoch().is_some() {
                ClusterRole::Hub
            } else {
                ClusterRole::Runner
            };
            let mut capabilities = NodeState::new(&base_capabilities).0;
            if let Some(snapshot) = CHANNEL_PRESENCE.get() {
                capabilities["channel_presence"] = snapshot();
            }
            let registration = upsert_worker_node(
                &pool,
                WorkerNodeRegistration {
                    instance_id: &instance_id,
                    hostname: &hostname,
                    pid,
                    configured_role,
                    effective_role: current_effective_role,
                    labels: &labels,
                    capabilities: &capabilities,
                    registering: !registered,
                },
            )
            .await;
            registered |= registration.is_ok();
            if let Err(error) = registration {
                tracing::warn!("[cluster] heartbeat failed: {error}");
            } else if let Some(sample) = capabilities.get("machine_resources")
                && resource_recorder.try_send(sample.clone()).is_err()
            {
                tracing::debug!("[cluster] machine sample dropped while recorder is busy");
            }
            if leadership.epoch().is_some() {
                let throttle = crate::db::postgres::BACKPRESSURE_LOG_THROTTLE;
                if crate::db::postgres::background_should_yield(&pool) {
                    if last_pressure_log.is_none_or(|at| at.elapsed() >= throttle) {
                        tracing::debug!("[cluster] stale GC yielding under pool pressure");
                        last_pressure_log = Some(Instant::now());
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

pub use crate::services::platform::{SELF_INSTANCE_ID, resolve_self_instance_id_without_config};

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
    if let Some(value) = config.node_name() {
        return value;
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
            last_heartbeat_at,
            started_at,
            updated_at
        FROM worker_nodes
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
        AdvisoryLockLease, ClusterRole, LeaderLease, PgPool, WorkerNodeRegistration,
        auto_node_can_attempt_leadership,
    };
    use crate::config::{BotConfig, Config};
    use crate::db::test_postgres_db::TestPostgresDb;

    use serde_json::json;

    use std::time::Duration;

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
        let old_ms = 1_777_593_600_000;
        sqlx::query("INSERT INTO worker_nodes (instance_id, process_id, status, capabilities, last_heartbeat_at, started_at) VALUES ('boot-row', 1, 'online', $1, NOW(), to_timestamp($2::BIGINT / 1000.0))")
            .bind(json!({"running_build": {"boot_id": "old"}}))
            .bind(old_ms)
            .execute(&pool)
            .await
            .unwrap();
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
                WorkerNodeRegistration {
                    instance_id: "boot-row",
                    hostname: "host",
                    pid: 4242,
                    configured_role: ClusterRole::Hub,
                    effective_role: ClusterRole::Hub,
                    labels: &labels,
                    capabilities: &base,
                    registering: true,
                },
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

    #[tokio::test]
    async fn heartbeat_brings_a_node_online_after_its_first_registration_failed_pg() {
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within, poll_within};

        const CHILD: &str = "ADK_TEST_FAILED_REGISTRATION_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let test = concat!(
                "services::cluster::node_registry::tests::",
                "heartbeat_brings_a_node_online_after_its_first_registration_failed_pg",
            );
            let child = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--nocapture"])
                .env(CHILD, "1")
                .kill_on_drop(true)
                .output();
            let output = await_within(child, WAIT_CAP * 2).await.unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        sqlx::query("INSERT INTO worker_nodes (instance_id, process_id, status, capabilities, last_heartbeat_at, started_at) VALUES ('boot-row', 1, 'offline', $1, NOW() - INTERVAL '1 hour', NOW() - INTERVAL '1 day')")
            .bind(json!({"running_build": {"boot_id": "old"}}))
            .execute(&pool)
            .await
            .unwrap();
        let mut config = Config::default();
        config.cluster.enabled = true;
        config.cluster.instance_id = Some("boot-row".into());
        config.cluster.role = ClusterRole::Runner;
        config.cluster.heartbeat_interval_secs = 1;
        sqlx::query("ALTER TABLE worker_nodes RENAME TO worker_nodes_unavailable")
            .execute(&pool)
            .await
            .unwrap();
        super::bootstrap(&config, Some(pool.clone())).await;
        sqlx::query("ALTER TABLE worker_nodes_unavailable RENAME TO worker_nodes")
            .execute(&pool)
            .await
            .unwrap();

        let boot = crate::services::process_boot::initialize();
        poll_within(
            async || {
                let (status, boot_id): (String, Option<String>) = sqlx::query_as(
                    "SELECT status, capabilities #>> '{running_build,boot_id}' FROM worker_nodes WHERE instance_id='boot-row'",
                )
                .fetch_one(&pool)
                .await
                .unwrap();
                if status == "online" && boot_id.as_deref() == Some(boot.id.as_str()) {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                Err(format!("node is {status} under boot {boot_id:?}"))
            },
            WAIT_CAP,
            "node registration",
        )
        .await
        .unwrap();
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

    async fn try_leader_lock(pool: &PgPool) -> Option<AdvisoryLockLease> {
        LeaderLease::acquire(pool, Duration::from_secs(30))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn standby_acquires_leader_lease_after_holder_disconnects_pg() {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let original = try_leader_lock(&pool).await.unwrap();
        let mut standby = LeaderLease::new(None, true, Duration::from_secs(30));
        let standby_active = standby.authority();

        standby.on_heartbeat(&pool, "standby").await;
        assert!(!standby_active.epoch().is_some());
        terminate(&pool, original.session().pid).await;
        standby.on_heartbeat(&pool, "standby").await;
        assert!(standby_active.epoch().is_some());
        assert!(try_leader_lock(&pool).await.is_none());

        drop((standby, original));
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
        let (original_epoch, ..) = lease.fence();
        let leader_lease = LeaderLease::new(Some(lease), true, Duration::from_secs(30));
        let leader_active = leader_lease.authority();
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
            leader_lease,
            true,
        );
        terminate(&pool, pid).await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while cluster_events("self_fence", &id).is_empty() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("losing the leader session is recorded");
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
            leader_active
                .epoch()
                .is_some_and(|epoch| epoch > original_epoch),
            "failover re-acquires the free lock"
        );
        heartbeat.abort();
        pool.close().await;
        fixture.drop().await;
    }
}

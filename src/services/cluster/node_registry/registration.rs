use sqlx::PgPool;

use super::super::intake_worker_capabilities::registration_capabilities;
use crate::config::{ClusterRole, Config};

/// TIMESTAMPTZ start of this process; the column does not accept epoch milliseconds.
fn process_started_at() -> chrono::DateTime<chrono::Utc> {
    let started_at_ms = crate::services::process_boot::initialize().started_at_ms;
    chrono::DateTime::from_timestamp_millis(started_at_ms).unwrap_or_else(chrono::Utc::now)
}

pub(super) struct BootRegistration {
    pub(super) hostname: String,
    pub(super) pid: i32,
    pub(super) labels: serde_json::Value,
    pub(super) base_capabilities: serde_json::Value,
}

impl BootRegistration {
    pub(super) fn from_config(config: &Config) -> Self {
        Self {
            hostname: crate::services::platform::hostname_short(),
            pid: std::process::id() as i32,
            labels: serde_json::json!(&config.cluster.labels),
            base_capabilities: super::super::session_routing::node_capabilities(config),
        }
    }

    pub(super) async fn publish(
        &self,
        pool: &PgPool,
        instance_id: &str,
        configured_role: ClusterRole,
        effective_role: ClusterRole,
    ) -> Result<(), String> {
        let capabilities =
            super::super::intake_worker_capabilities::capabilities_with_runtime_state(
                &self.base_capabilities,
            );
        upsert_worker_node(
            pool,
            WorkerNodeRegistration {
                instance_id,
                hostname: &self.hostname,
                pid: self.pid,
                configured_role,
                effective_role,
                labels: &self.labels,
                capabilities: &capabilities,
                registering: true,
            },
        )
        .await
    }
}

pub(super) struct WorkerNodeRegistration<'a> {
    pub(super) instance_id: &'a str,
    pub(super) hostname: &'a str,
    pub(super) pid: i32,
    pub(super) configured_role: ClusterRole,
    pub(super) effective_role: ClusterRole,
    pub(super) labels: &'a serde_json::Value,
    pub(super) capabilities: &'a serde_json::Value,
    pub(super) registering: bool,
}

pub(super) async fn upsert_worker_node(
    pool: &PgPool,
    row: WorkerNodeRegistration<'_>,
) -> Result<(), String> {
    register(pool, row, super::force_kill::current().as_deref()).await
}

pub(super) async fn register(
    pool: &PgPool,
    WorkerNodeRegistration {
        instance_id,
        hostname,
        pid,
        configured_role,
        effective_role,
        labels,
        capabilities,
        registering,
    }: WorkerNodeRegistration<'_>,
    boot: Option<&super::force_kill::Authority>,
) -> Result<(), String> {
    let mut capabilities = registration_capabilities(capabilities);
    if let Some(boot) = boot {
        boot.publish(instance_id, &mut capabilities);
    }
    // Retain a coherent previous gateway observation at boot. Its embedded
    // probe expiry still applies, and it is only read by gateway admission.
    sqlx::query(
        r#"
        INSERT INTO worker_nodes (
            instance_id, hostname, process_id, role, effective_role, status,
            labels, capabilities, last_heartbeat_at, started_at, updated_at
        )
        VALUES ($1, $2, $3, $4, $5, 'online', $6, $7::jsonb, NOW(), $8, NOW())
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
            last_heartbeat_at = EXCLUDED.last_heartbeat_at,
            started_at = EXCLUDED.started_at,
            updated_at = NOW()
        WHERE $9 OR worker_nodes.capabilities #>> '{running_build,boot_id}' =
                    EXCLUDED.capabilities #>> '{running_build,boot_id}'
        "#,
    )
    .bind(instance_id)
    .bind(hostname)
    .bind(pid)
    .bind(configured_role.registry_value())
    .bind(effective_role.registry_value())
    .bind(labels)
    .bind(capabilities)
    .bind(process_started_at())
    .bind(registering)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|error| format!("upsert worker_nodes: {error}"))
}

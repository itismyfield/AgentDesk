use sqlx::PgPool;

use super::super::intake_worker_capabilities::registration_capabilities;
use crate::config::ClusterRole;

/// TIMESTAMPTZ start of this process; the column does not accept epoch milliseconds.
fn process_started_at() -> chrono::DateTime<chrono::Utc> {
    let started_at_ms = crate::services::process_boot::initialize().started_at_ms;
    chrono::DateTime::from_timestamp_millis(started_at_ms).unwrap_or_else(chrono::Utc::now)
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
) -> Result<(), String> {
    // Retain a coherent previous gateway observation at boot. Its embedded
    // probe expiry still applies, and it is only read by gateway admission.
    sqlx::query(
        r#"
        INSERT INTO worker_nodes (
            instance_id, hostname, process_id, role, effective_role, status,
            labels, capabilities, last_heartbeat_at, started_at, updated_at
        )
        VALUES ($1, $2, $3, $4, $5, 'online', $6,
                $7::jsonb || jsonb_build_object('heartbeat_streak_since', NOW()), NOW(), $8, NOW())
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
            END || jsonb_build_object('heartbeat_streak_since', CASE
                WHEN worker_nodes.started_at = EXCLUDED.started_at
                 AND EXTRACT(EPOCH FROM (EXCLUDED.last_heartbeat_at - worker_nodes.last_heartbeat_at))
                     BETWEEN 0 AND GREATEST(1, 2 * (EXCLUDED.capabilities->>'cluster_heartbeat_interval_secs')::DOUBLE PRECISION)
                THEN COALESCE(worker_nodes.capabilities->'heartbeat_streak_since',
                              EXCLUDED.capabilities->'heartbeat_streak_since')
                ELSE EXCLUDED.capabilities->'heartbeat_streak_since'
            END),
            last_heartbeat_at = EXCLUDED.last_heartbeat_at,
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

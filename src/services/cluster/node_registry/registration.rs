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
    row: WorkerNodeRegistration<'_>,
) -> Result<(), String> {
    register(pool, row, super::force_kill::current().as_deref())
        .await
        .map(drop)
}

pub async fn register_join(
    connection: &mut sqlx::PgConnection,
    instance_id: &str,
) -> Result<(), String> {
    let row = WorkerNodeRegistration {
        instance_id,
        hostname: &crate::services::platform::hostname_short(),
        pid: 0,
        configured_role: ClusterRole::Runner,
        effective_role: ClusterRole::Runner,
        labels: &serde_json::json!([]),
        capabilities: &serde_json::json!({}),
        registering: false,
    };
    match register(connection, row, None).await {
        Ok(1) => Ok(()),
        Ok(_) => Err("node ID already registered".into()),
        Err(_) => Err("PostgreSQL runner registration failed".into()),
    }
}

pub(super) async fn register<'e>(
    executor: impl sqlx::PgExecutor<'e>,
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
) -> Result<u64, String> {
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
        VALUES ($1, $2, NULLIF($3, 0), $4, $5, CASE WHEN $3=0 THEN 'offline' ELSE 'online' END,
                $6, $7::jsonb, CASE WHEN $3=0 THEN NULL ELSE NOW() END,
                CASE WHEN $3=0 THEN NULL ELSE $8::TIMESTAMPTZ END, NOW())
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
        WHERE $3<>0 AND ($9 OR worker_nodes.capabilities #>> '{running_build,boot_id}' =
                    EXCLUDED.capabilities #>> '{running_build,boot_id}')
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
    .execute(executor)
    .await
    .map(|result| result.rows_affected())
    .map_err(|error| format!("upsert worker_nodes: {error}"))
}

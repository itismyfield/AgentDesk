use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::json;

use super::AppState;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::cluster::{capability_routing, node_registry, session_routing};
use sqlx::PgPool;

pub(super) mod readiness_probe;

#[derive(Debug, Deserialize)]
pub struct MachineResourceHistoryQuery {
    pub instance_id: String,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub limit: Option<i64>,
}

pub async fn machine_resource_history(
    State(state): State<AppState>,
    Query(query): Query<MachineResourceHistoryQuery>,
) -> AppResult<Json<serde_json::Value>> {
    use crate::services::cluster::machine_resources::store;

    let instance_id = query.instance_id.trim();
    let now = chrono::Utc::now().timestamp_millis();
    let to_ms = query.to_ms.unwrap_or(now.saturating_add(5_000));
    let from_ms = query
        .from_ms
        .unwrap_or_else(|| to_ms.saturating_sub(store::HISTORY_WINDOW_MS));
    let limit = query.limit.unwrap_or(store::HISTORY_DEFAULT_LIMIT);
    if instance_id.is_empty()
        || instance_id.len() > 255
        || from_ms <= 0
        || to_ms < from_ms
        || to_ms.saturating_sub(from_ms) > store::HISTORY_RETENTION_DAYS * 24 * 60 * 60 * 1_000
        || !(1..=store::HISTORY_MAX_LIMIT).contains(&limit)
    {
        return Err(AppError::bad_request("invalid machine history query"));
    }
    let samples = store::history(pg_pool(&state)?, instance_id, from_ms, to_ms, limit)
        .await
        .map_err(|error| AppError::internal(format!("machine history unavailable: {error}")))?;
    Ok(Json(store::history_response(instance_id, samples)))
}

fn pg_pool(state: &AppState) -> AppResult<&PgPool> {
    state.pg_pool_ref().ok_or_else(|| {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Config,
            "postgres unavailable",
        )
    })
}

pub async fn list_nodes(
    state: State<AppState>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    let lease_ttl_secs = state.config.cluster.lease_ttl_secs.max(1);
    match node_registry::list_worker_nodes(pool, lease_ttl_secs).await {
        Ok(mut nodes) => {
            for node in &mut nodes {
                crate::services::cluster::readiness::attach_diagnostics(node);
                node["forwarding_diagnostics"] =
                    crate::services::session_forwarding::probe::diagnostics(
                        &state.config.cluster,
                        node,
                        state.cluster_instance_id.as_deref(),
                    );
            }
            let forward_context =
                crate::services::session_forwarding::ForwardCallerContext::from(&state.0);
            crate::services::session_forwarding::probe::build_witness::attach(
                &forward_context,
                &mut nodes,
            )
            .await;
            let (session_owners, session_owner_error) =
                match crate::services::dispatched_sessions::list_dispatched_sessions_pg(pool, false)
                    .await
                {
                    Ok(mut sessions) => {
                        session_routing::enrich_session_owner_routing(
                            &mut sessions,
                            state.cluster_instance_id.as_deref(),
                            &nodes,
                        );
                        session_routing::attach_active_session_counts_to_worker_nodes(
                            &mut nodes, &sessions,
                        );
                        (
                            session_routing::summarize_session_owner_routing(&sessions),
                            None,
                        )
                    }
                    Err(error) => {
                        tracing::warn!("failed to load active session owner summary: {error}");
                        session_routing::attach_active_session_counts_to_worker_nodes(
                            &mut nodes,
                            &[],
                        );
                        (
                            json!({"total_active_sessions": null}),
                            Some(json!({
                                "code": "session_owner_summary_unavailable",
                                "message": "active session owner summary unavailable",
                            })),
                        )
                    }
                };
            Ok((
                StatusCode::OK,
                Json(json!({
                    "cluster": {
                        "enabled": state.config.cluster.enabled,
                        "local_instance_id": state.cluster_instance_id,
                        // Configuration authority only; registry advertisements must
                        // never supply a missing trusted forwarding origin (#5714).
                        "configured_forward_owner_ids": configured_forward_owner_ids(&state.config.cluster),
                        "configured_role": state.config.cluster.role,
                        "lease_ttl_secs": lease_ttl_secs,
                        "heartbeat_interval_secs": state.config.cluster.heartbeat_interval_secs.max(1),
                        "local_worker_runtime": crate::server::worker_registry::leader_only_worker_status_json(),
                    },
                    "nodes": nodes,
                    "session_owners": session_owners,
                    "session_owner_error": session_owner_error,
                })),
            ))
        }
        Err(error) => Err(AppError::internal(error)),
    }
}

pub async fn join_command(
    State(state): State<AppState>,
) -> AppResult<impl axum::response::IntoResponse> {
    if !state.config.cluster.enabled {
        return Err(join_unavailable());
    }
    let pool = pg_pool(&state)?;
    let nodes = node_registry::list_worker_nodes(pool, state.config.cluster.lease_ttl_secs)
        .await
        .map_err(|_| join_unavailable())?;
    let hub = node_registry::join_hub(&nodes).ok_or_else(join_unavailable)?;
    let id = hub["instance_id"].as_str().ok_or_else(join_unavailable)?;
    if state.cluster_instance_id.as_deref() != Some(id) {
        return Err(join_unavailable());
    }
    let origin = hub["api_base_url"].as_str().ok_or_else(join_unavailable)?;
    let command = join_recipe(origin, &pool.connect_options()).ok_or_else(join_unavailable)?;
    crate::services::session_forwarding::build_trusted_target(
        &state.config.cluster,
        id,
        origin,
        "node_probe_v1",
        &hub["capabilities"],
    )
    .await
    .map_err(|_| join_unavailable())?;
    Ok(([("cache-control", "no-store")], Json(command)))
}

fn join_unavailable() -> AppError {
    AppError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Config,
        "join command requires one online hub with a trusted tailnet origin and a PostgreSQL network target",
    )
}

fn join_recipe(
    advertised_origin: &str,
    pg: &sqlx::postgres::PgConnectOptions,
) -> Option<serde_json::Value> {
    let leader_origin = node_registry::join_origin(advertised_origin)?;
    let host = node_registry::join_pg_host(pg.get_host())?;
    let port = pg.get_port();
    let database = pg.get_database()?;
    if pg.get_socket().is_some() || port == 0 || !node_registry::join_label(database, 63) {
        return None;
    }
    let command = format!(
        "agentdesk cluster join --leader \"{leader_origin}\" --pg-host {host} --pg-port {port} --pg-database {database}"
    );
    Some(json!({
        "command": command,
        "leader_origin": leader_origin,
        "postgres": {"host": host, "port": port, "database": database}
    }))
}

pub async fn node_probe(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({"protocol":1,"instance_id":state.cluster_instance_id}))
}

fn configured_forward_owner_ids(cluster: &crate::config::ClusterConfig) -> Vec<&str> {
    cluster
        .nodes
        .iter()
        .filter_map(|(owner, node)| {
            node.trusted_forward_origin
                .as_deref()
                .filter(|origin| !origin.trim().is_empty())
                .map(|_| owner.as_str())
        })
        .collect()
}

#[cfg(test)]
mod idle_kill_config_tests {
    use super::*;

    #[test]
    fn idle_kill_owner_config_requires_explicit_nonempty_trusted_origin() {
        let mut cluster = crate::config::ClusterConfig::default();
        assert!(configured_forward_owner_ids(&cluster).is_empty());
        for (owner, origin) in [
            ("missing", None),
            ("blank", Some("  ")),
            ("worker", Some("https://worker.example:8791")),
        ] {
            cluster.nodes.insert(
                owner.into(),
                crate::config::ClusterNodeConfig {
                    trusted_forward_origin: origin.map(str::to_string),
                    ..Default::default()
                },
            );
        }
        assert_eq!(configured_forward_owner_ids(&cluster), vec!["worker"]);
        cluster
            .nodes
            .get_mut("missing")
            .unwrap()
            .trusted_forward_origin = Some("https://recovered.example:8791".into());
        assert!(configured_forward_owner_ids(&cluster).contains(&"missing"));
    }
}

#[derive(Debug, Deserialize)]
pub struct RoutingDiagnosticsQuery {
    pub required: Option<String>,
}

pub async fn routing_diagnostics(
    State(state): State<AppState>,
    Query(params): Query<RoutingDiagnosticsQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    let required = match params.required.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            match serde_json::from_str::<serde_json::Value>(raw) {
                Ok(value) => value,
                Err(error) => {
                    return Err(AppError::bad_request(format!(
                        "invalid required JSON: {error}"
                    )));
                }
            }
        }
        _ => json!({}),
    };
    let lease_ttl_secs = state.config.cluster.lease_ttl_secs.max(1);
    match node_registry::list_worker_nodes(pool, lease_ttl_secs).await {
        Ok(nodes) => {
            let routing_engine =
                crate::services::cluster::routing_constraint::RoutingEngine::from_cluster_config(
                    &state.config.cluster,
                );
            let routing_dispatch =
                crate::services::cluster::routing_constraint::RoutingDispatch::new(
                    "diagnostics",
                    None,
                    Some(required.clone()),
                );
            let routing = routing_engine.route(&nodes, &required, &routing_dispatch);
            let constraint_results = routing.constraint_results_json();
            let decisions = nodes
                .iter()
                .map(|node| capability_routing::explain_capability_match(node, &required))
                .collect::<Vec<_>>();
            Ok((
                StatusCode::OK,
                Json(json!({
                    "required": required,
                    "decisions": decisions,
                    "routing": routing,
                    "constraint_results": constraint_results,
                })),
            ))
        }
        Err(error) => Err(AppError::internal(error)),
    }
}

#[derive(Debug, Deserialize)]
pub struct ResourceLocksQuery {
    #[serde(default)]
    pub include_expired: bool,
}

pub async fn list_resource_locks(
    State(state): State<AppState>,
    Query(params): Query<ResourceLocksQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    match crate::server::resource_locks::list_resource_locks(pool, params.include_expired).await {
        Ok(locks) => Ok((
            StatusCode::OK,
            Json(json!({
                "locks": locks,
                "default_ttl_secs": crate::server::resource_locks::default_resource_lock_ttl_secs()
            })),
        )),
        Err(error) => Err(AppError::internal(error)),
    }
}

pub async fn acquire_resource_lock(
    State(state): State<AppState>,
    Json(body): Json<crate::server::resource_locks::ResourceLockRequest>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    match crate::server::resource_locks::acquire_resource_lock(pool, &body).await {
        Ok(outcome) => {
            let status = if outcome.acquired {
                StatusCode::OK
            } else {
                StatusCode::CONFLICT
            };
            Ok((status, Json(json!(outcome))))
        }
        Err(error) => Err(AppError::bad_request(error)),
    }
}

pub async fn heartbeat_resource_lock(
    State(state): State<AppState>,
    Json(body): Json<crate::server::resource_locks::ResourceLockRequest>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    match crate::server::resource_locks::heartbeat_resource_lock(pool, &body).await {
        Ok(Some(lock)) => Ok((StatusCode::OK, Json(json!({"ok": true, "lock": lock})))),
        Ok(None) => Ok((
            StatusCode::CONFLICT,
            Json(json!({"ok": false, "error": "lock is not held by requester or has expired"})),
        )),
        Err(error) => Err(AppError::bad_request(error)),
    }
}

#[derive(Debug, Deserialize)]
pub struct ResourceLockReleaseRequest {
    pub lock_key: String,
    pub holder_instance_id: String,
    pub holder_job_id: String,
}

pub async fn release_resource_lock(
    State(state): State<AppState>,
    Json(body): Json<ResourceLockReleaseRequest>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    match crate::server::resource_locks::release_resource_lock(
        pool,
        &body.lock_key,
        &body.holder_instance_id,
        &body.holder_job_id,
    )
    .await
    {
        Ok(released) => Ok((StatusCode::OK, Json(json!({"released": released})))),
        Err(error) => Err(AppError::bad_request(error)),
    }
}

#[derive(Debug, Deserialize)]
pub struct GatewayReleaseRequest {
    pub provider: String,
}

/// Operator one-shot handback: this node's serving gateway yields to the waiting preferred node.
pub async fn release_gateway(
    Json(body): Json<GatewayReleaseRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let provider = crate::services::provider::ProviderKind::from_str(&body.provider)
        .ok_or_else(|| AppError::bad_request("unknown provider"))?;
    use crate::services::discord::GatewayReleaseError;
    crate::services::discord::request_gateway_release(&provider)
        .await
        .map_err(|error| match error {
            GatewayReleaseError::Refused(reason) => AppError::conflict(reason),
            GatewayReleaseError::UnlockFailed(reason) => AppError::internal(format!(
                "gateway fenced, but the advisory unlock failed: {reason}"
            )),
        })?;
    Ok(Json(
        json!({"released": true, "provider": provider.as_str()}),
    ))
}

pub async fn reclaim_expired_resource_locks(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    match crate::server::resource_locks::reclaim_expired_resource_locks(pool).await {
        Ok(reclaimed) => Ok((StatusCode::OK, Json(json!({"reclaimed": reclaimed})))),
        Err(error) => Err(AppError::internal(error)),
    }
}

pub async fn list_test_phase_runs(
    State(state): State<AppState>,
    Query(params): Query<crate::server::test_phase_runs::TestPhaseRunListQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    match crate::server::test_phase_runs::list_test_phase_runs(pool, &params).await {
        Ok(runs) => Ok((StatusCode::OK, Json(json!({"runs": runs})))),
        Err(error) => Err(AppError::bad_request(error)),
    }
}

pub async fn upsert_test_phase_run(
    State(state): State<AppState>,
    Json(body): Json<crate::server::test_phase_runs::TestPhaseRunRequest>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    match crate::server::test_phase_runs::upsert_test_phase_run(pool, &body).await {
        Ok(run) => Ok((StatusCode::OK, Json(json!({"run": run})))),
        Err(error) => Err(AppError::bad_request(error)),
    }
}

pub async fn start_test_phase_run(
    State(state): State<AppState>,
    Json(body): Json<crate::server::test_phase_runs::TestPhaseRunStartRequest>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    match crate::server::test_phase_runs::start_test_phase_run(pool, &body).await {
        Ok(outcome) => {
            let status = if outcome.started {
                StatusCode::OK
            } else {
                StatusCode::CONFLICT
            };
            Ok((status, Json(json!(outcome))))
        }
        Err(error) => Err(AppError::bad_request(error)),
    }
}

pub async fn complete_test_phase_run(
    State(state): State<AppState>,
    Json(body): Json<crate::server::test_phase_runs::TestPhaseRunCompleteRequest>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    match crate::server::test_phase_runs::complete_test_phase_run(pool, &body).await {
        Ok(outcome) => Ok((StatusCode::OK, Json(json!(outcome)))),
        Err(error) => Err(AppError::bad_request(error)),
    }
}

pub async fn latest_test_phase_evidence(
    State(state): State<AppState>,
    Query(params): Query<crate::server::test_phase_runs::TestPhaseEvidenceQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    match crate::server::test_phase_runs::latest_passing_evidence(
        pool,
        &params.phase_key,
        &params.head_sha,
    )
    .await
    {
        Ok(Some(run)) => Ok((StatusCode::OK, Json(json!({"ok": true, "run": run})))),
        Ok(None) => Ok((
            StatusCode::NOT_FOUND,
            Json(json!({"ok": false, "error": "passing evidence not found"})),
        )),
        Err(error) => Err(AppError::bad_request(error)),
    }
}

pub async fn claim_task_dispatches(
    State(state): State<AppState>,
    Json(body): Json<crate::services::cluster::task_claims::TaskDispatchClaimRequest>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    match crate::services::cluster::task_claims::claim_task_dispatches(pool, &body).await {
        Ok(outcome) => Ok((StatusCode::OK, Json(json!(outcome)))),
        Err(error) => Err(AppError::bad_request(error)),
    }
}

pub async fn list_issue_specs(
    State(state): State<AppState>,
    Query(params): Query<crate::server::issue_specs::IssueSpecListQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    match crate::server::issue_specs::list_issue_specs(pool, &params).await {
        Ok(specs) => Ok((StatusCode::OK, Json(json!({"specs": specs})))),
        Err(error) => Err(AppError::bad_request(error)),
    }
}

pub async fn upsert_issue_spec(
    State(state): State<AppState>,
    Json(body): Json<crate::server::issue_specs::IssueSpecUpsertRequest>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = pg_pool(&state)?;
    match crate::server::issue_specs::upsert_issue_spec(pool, &body).await {
        Ok(spec) => Ok((StatusCode::OK, Json(json!({"spec": spec})))),
        Err(error) => Err(AppError::bad_request(error)),
    }
}

/// Diagnostic readout of the per-process `SessionRegistry` populated by
/// `SessionDiscovery` (Epic #2285 / E2, issue #2344). Read-only — the registry
/// itself is leader-only writeable, but the snapshot is safe to expose on any
/// node so dashboards can scrape every host.
///
/// E5 (#2412) augments each entry with a `relay_frames_received` field
/// sourced from the supervisor-owned [`RelayProducerRegistry`], so operators
/// can confirm the session-bound relay is not a zero-frame path. A field of `0` on a
/// session that should be producing output is the canonical signal that the
/// producer wiring regressed.
pub async fn list_sessions(
    _state: State<AppState>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let registry = crate::services::cluster::session_registry::global_session_registry();
    let entries = registry.list_matched();
    let producers =
        crate::services::cluster::relay_producer_registry::global_relay_producer_registry();
    let frames_by_session = producers.frames_received_snapshot();

    let sessions: Vec<serde_json::Value> = entries
        .iter()
        .map(|e| {
            let mut obj = e.to_json();
            let frames = frames_by_session
                .get(&e.matched.expected_session_name)
                .copied()
                .unwrap_or(0);
            if let serde_json::Value::Object(map) = &mut obj {
                map.insert(
                    "relay_frames_received".to_string(),
                    serde_json::Value::Number(frames.into()),
                );
            }
            obj
        })
        .collect();
    let payload = json!({
        "count": sessions.len(),
        "sessions": sessions,
    });
    Ok((StatusCode::OK, Json(payload)))
}

#[cfg(test)]
mod join_command_tests {
    use super::*;

    #[test]
    fn join_recipe_keeps_credentials_in_local_configuration() {
        let pg = sqlx::postgres::PgConnectOptions::new()
            .host("100.66.0.9")
            .port(5432)
            .database("shared_db")
            .username("fixture_private_role")
            .password("fixture_private_value");
        let recipe = join_recipe("https://100.66.0.8:8791", &pg).unwrap();
        assert_eq!(recipe["leader_origin"], "https://100.66.0.8:8791");
        assert_eq!(
            recipe["postgres"],
            json!({"host": "100.66.0.9", "port": 5432, "database": "shared_db"})
        );
        let command = recipe["command"].as_str().unwrap();
        assert_eq!(
            command,
            "agentdesk cluster join --leader \"https://100.66.0.8:8791\" --pg-host 100.66.0.9 --pg-port 5432 --pg-database shared_db"
        );
        let serialized = recipe.to_string();
        assert!(!serialized.contains("fixture_private"));
        for origin in [
            "https://fixture_private_role:fixture_private_value@100.66.0.8:8791",
            "https://100.66.0.8:8791/?token=fixture_private_value",
            "https://127.0.0.1:8791",
            "https://100.128.0.8:8791",
            "https://unverified.example.invalid",
        ] {
            assert!(join_recipe(origin, &pg).is_none());
        }
        assert!(
            join_recipe(
                "https://100.66.0.8:8791",
                &pg.database(r#"unsafe" & echo altered"#)
            )
            .is_none()
        );
    }

    fn assert_unjoinable_hosts(hosts: &[&str]) {
        for host in hosts {
            let pg = sqlx::postgres::PgConnectOptions::new()
                .host(host)
                .database("shared_db");
            assert!(
                join_recipe("https://100.66.0.8:8791", &pg).is_none(),
                "{host}"
            );
        }
    }

    #[test]
    fn join_rejects_ipv4_loopback() {
        assert_unjoinable_hosts(&["127.0.0.1", "127.42.3.9", "127.1"]);
    }

    #[test]
    fn join_rejects_ipv6_loopback() {
        assert_unjoinable_hosts(&["::1", "[::1]", "::ffff:127.0.0.1"]);
    }

    #[test]
    fn join_rejects_unspecified_addresses() {
        assert_unjoinable_hosts(&["0.0.0.0", "::", "[::]", "::ffff:0.0.0.0"]);
    }

    #[test]
    fn join_rejects_localhost_names() {
        assert_unjoinable_hosts(&[
            "localhost",
            "LOCALHOST.",
            "db.localhost",
            "localhost.localdomain",
        ]);
    }

    #[cfg(unix)]
    #[test]
    fn provisioned_runner_boot_registers_in_cluster_nodes_pg() {
        use crate::services::discord::herdr_terminate::route_tests::{current_thread, in_child};
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use axum::body::{Body, to_bytes};
        use axum::http::Request;
        use tower::ServiceExt;

        if !in_child(concat!(
            module_path!(),
            "::provisioned_runner_boot_registers_in_cluster_nodes_pg"
        )) {
            return;
        }
        let runtime_root = crate::config::TestRuntimeRootGuard::new();
        current_thread().block_on(async {
            let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = fixture.connect_and_migrate().await;
            let origin = "https://100.66.0.8:8791";
            sqlx::query("INSERT INTO worker_nodes (instance_id, effective_role, status, last_heartbeat_at, capabilities) VALUES ('join-fixture-hub','leader','online',NOW(),$1)")
                .bind(json!({"agentdesk_api": {"base_url": origin}}))
                .execute(&pool)
                .await
                .unwrap();
            let local = tempfile::tempdir().unwrap();
            let existing = local.path().join("agentdesk.yaml");
            std::fs::write(&existing, b"keep existing config").unwrap();
            let draft = local.path().join("agentdesk.join.yaml");
            let db = crate::config::DatabaseConfig {
                enabled: true,
                host: "100.66.0.9".into(),
                port: 5432,
                dbname: "shared_db".into(),
                user: "fixture_private_role".into(),
                password: Some("fixture_private_value".into()),
                ..Default::default()
            };
            let apply = |origin, id| crate::cli::init::apply_cluster_join(&pool, origin, id, &db, &draft);
            assert!(apply("https://100.66.0.11:8791", "wrong-hub").await.is_err());
            assert!(!draft.exists());
            apply(origin, "join-fixture-runner").await.unwrap();
            let content = std::fs::read_to_string(&draft).unwrap();
            assert!(!content.contains("fixture_private"));
            assert_eq!(std::fs::read(&existing).unwrap(), b"keep existing config");
            let config: crate::config::Config = serde_yaml::from_str(&content).unwrap();
            crate::config::validate_config(&config).unwrap();
            assert_eq!(config.cluster.instance_id.as_deref(), Some("join-fixture-runner"));
            assert_eq!(config.cluster.nodes["join-fixture-hub"].trusted_forward_origin.as_deref(), Some(origin));
            assert_eq!(config.database.host, db.host);
            assert_eq!(config.database.port, db.port);
            assert_eq!(config.database.dbname, db.dbname);
            assert!(apply(origin, "join-fixture-hub").await.is_err());
            assert!(apply(origin, "would-overwrite-draft").await.is_err());
            assert_eq!(std::fs::read_to_string(&draft).unwrap(), content);
            let mut state = super::super::api_transport_tests::pg_route_state(
                pool.clone(),
                Some("fixture-admin"),
            );
            std::sync::Arc::make_mut(&mut state.config).cluster.enabled = true;
            state.cluster_instance_id = Some("join-fixture-runner".into());
            let access = crate::server::dashboard_auth::DashboardAccess::new(&state.config);
            let app = axum::Router::new().nest(
                "/api",
                super::super::api_router_with_dashboard_access(state, access),
            );
            let get = |path, authorized| {
                let req = Request::builder().uri(path);
                let req = if authorized {
                    req.header("authorization", "Bearer fixture-admin")
                } else {
                    req
                };
                req.body(Body::empty()).unwrap()
            };
            for (authorized, expected) in [
                (false, StatusCode::UNAUTHORIZED),
                (true, StatusCode::SERVICE_UNAVAILABLE),
            ] {
                let response = app
                    .clone()
                    .oneshot(get("/api/cluster/join-command", authorized))
                    .await
                    .unwrap();
                assert_eq!(response.status(), expected);
            }
            let after = app.oneshot(get("/api/cluster/nodes", true)).await.unwrap();
            assert_eq!(after.status(), StatusCode::OK);
            let after: serde_json::Value =
                serde_json::from_slice(&to_bytes(after.into_body(), usize::MAX).await.unwrap())
                    .unwrap();
            let nodes = after["nodes"].as_array().unwrap();
            assert_eq!(nodes.len(), 2);
            let runner = nodes.iter().find(|node| node["instance_id"] == "join-fixture-runner").unwrap();
            assert_eq!(runner["status"], "offline");
            assert_eq!(runner["effective_role"], "worker");
            let hub = nodes.iter().find(|node| node["instance_id"] == "join-fixture-hub").unwrap();
            assert_eq!(hub["effective_role"], "leader");
            await_within(pool.close(), WAIT_CAP).await;
            await_within(fixture.drop(), WAIT_CAP).await;
        });
        drop(runtime_root);
    }
}

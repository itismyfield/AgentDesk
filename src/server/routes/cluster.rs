use axum::{
    Json,
    extract::{Path, Query, Request, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{AppState, pg_pool};
use crate::error::{AppError, AppResult};
use crate::services::{
    cluster::{
        capability_routing, node_registry,
        readiness::{self, ProviderObservation},
        session_routing,
    },
    session_forwarding::{
        self, ForwardCallerContext,
        probe::{self, ProbeError, ReadinessRequest},
    },
};
use std::time::Duration;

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

fn answer<T: Serialize>(result: Result<T, ProbeError>) -> Response {
    let headers = [("cache-control", "no-store")];
    match result {
        Ok(observation) => (headers, Json(observation)).into_response(),
        Err(code) => {
            let status = match code {
                ProbeError::InvalidRequest => StatusCode::BAD_REQUEST,
                ProbeError::NodeUnregistered => StatusCode::NOT_FOUND,
                ProbeError::NodeOffline | ProbeError::Unavailable => {
                    StatusCode::SERVICE_UNAVAILABLE
                }
                ProbeError::Timeout => StatusCode::GATEWAY_TIMEOUT,
                ProbeError::Unsupported => StatusCode::NOT_IMPLEMENTED,
                ProbeError::IdentityMismatch | ProbeError::EvidenceStale => StatusCode::CONFLICT,
                ProbeError::UntrustedTarget
                | ProbeError::AuthFailed
                | ProbeError::InvalidResponse => StatusCode::BAD_GATEWAY,
            };
            (status, headers, Json(json!({"code":code}))).into_response()
        }
    }
}

async fn registered(state: &AppState, id: &str) -> Result<Value, ProbeError> {
    let pool = state.pg_pool_ref().ok_or(ProbeError::Unavailable)?;
    let node = node_registry::list_worker_nodes(pool, state.config.cluster.lease_ttl_secs.max(1))
        .await
        .map_err(|_| ProbeError::Unavailable)?
        .into_iter()
        .find(|node| node["instance_id"] == id)
        .ok_or(ProbeError::NodeUnregistered)?;
    if node["status"] != "online" {
        return Err(ProbeError::NodeOffline);
    }
    Ok(node)
}

fn registered_boot(node: &Value) -> Result<&str, ProbeError> {
    let build = node["capabilities"]["running_build"]["boot_id"].as_str();
    let probe = node["capabilities"]["execution_readiness"]["boot_id"].as_str();
    if build.is_some() && probe.is_some() && build != probe {
        return Err(ProbeError::IdentityMismatch);
    }
    build
        .or(probe)
        .filter(|boot| !boot.is_empty() && boot.len() <= 128)
        .ok_or(ProbeError::Unsupported)
}

async fn collect_local(state: &AppState, boot: &str) -> Result<ProviderObservation, ProbeError> {
    if !state.config.cluster.enabled || boot != readiness::boot_id() {
        return Err(ProbeError::IdentityMismatch);
    }
    readiness::refresh(state.config.clone()).await
}

pub(super) async fn probe_local_readiness(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<ReadinessRequest>, JsonRejection>,
) -> Response {
    answer(
        async {
            let Json(body) = body.map_err(|_| ProbeError::InvalidRequest)?;
            let id = state
                .cluster_instance_id
                .as_deref()
                .ok_or(ProbeError::IdentityMismatch)?;
            let boot = body.boot_id()?;
            if !session_forwarding::is_forwarded_request(&headers)
                || session_forwarding::enforce_receiver_fence(&headers, Some(id), Some(id)).is_err()
            {
                return Err(ProbeError::IdentityMismatch);
            }
            let evidence = collect_local(&state, boot).await?;
            Ok(body.reply(id, evidence))
        }
        .await,
    )
}

pub(super) async fn probe_node_readiness(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let result = tokio::time::timeout(Duration::from_secs(12), async {
        if !state.config.cluster.enabled
            || id.trim().is_empty()
            || id.len() > 255
            || request.uri().query().is_some()
        {
            return Err(ProbeError::InvalidRequest);
        }
        let (parts, body) = request.into_parts();
        if axum::body::to_bytes(body, 0).await.is_err() {
            return Err(ProbeError::InvalidRequest);
        }
        let node = registered(&state, &id).await?;
        let boot = registered_boot(&node)?;
        if parts
            .headers
            .get("x-agentdesk-probe-boot")
            .is_some_and(|expected| expected.as_bytes() != boot.as_bytes())
        {
            return Err(ProbeError::IdentityMismatch);
        }
        let requested = chrono::Utc::now().timestamp_millis();
        let evidence = if state.cluster_instance_id.as_deref() == Some(id.as_str()) {
            collect_local(&state, boot).await?
        } else {
            let caller = ForwardCallerContext::from(&state);
            probe::reprobe(&caller, &node, boot).await?
        };
        let current = registered(&state, &id).await?;
        if registered_boot(&current)? != boot
            || current["api_base_url"] != node["api_base_url"]
            || current["capabilities"]["agentdesk_api"]["node_probe_v1"]
                != node["capabilities"]["agentdesk_api"]["node_probe_v1"]
        {
            return Err(ProbeError::IdentityMismatch);
        }
        let previous = node["capabilities"]["execution_readiness"]["observed_at_ms"].as_i64();
        evidence.verify(requested, previous)?;
        if current["capabilities"]["execution_readiness"]["observed_at_ms"]
            .as_i64()
            .is_some_and(|at| at > evidence.observed_at_ms)
        {
            return Err(ProbeError::EvidenceStale);
        }
        Ok(evidence)
    })
    .await
    .unwrap_or(Err(ProbeError::Timeout));
    answer(result)
}

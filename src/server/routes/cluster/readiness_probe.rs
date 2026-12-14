use super::{AppState, node_registry};
use crate::services::{
    cluster::readiness::{self, ProbeError, ProviderObservation},
    session_forwarding::{
        self, ForwardCallerContext,
        probe::{self, READINESS_PROTOCOL, ReadinessReply, ReadinessRequest},
    },
};
use axum::{
    Json,
    extract::{Path, Request, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::time::Duration;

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

pub async fn probe_local_readiness(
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
            if body.protocol != READINESS_PROTOCOL {
                return Err(ProbeError::Unsupported);
            }
            if !session_forwarding::is_forwarded_request(&headers)
                || session_forwarding::enforce_receiver_fence(&headers, Some(id), Some(id)).is_err()
            {
                return Err(ProbeError::IdentityMismatch);
            }
            let evidence = collect_local(&state, &body.boot_id).await?;
            Ok(ReadinessReply {
                protocol: READINESS_PROTOCOL,
                request_id: body.request_id,
                instance_id: id.to_owned(),
                boot_id: body.boot_id,
                evidence,
            })
        }
        .await,
    )
}

pub async fn probe_node_readiness(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    if let Err(error) = super::require_operator(&state, &request) {
        return error.into_response();
    }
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

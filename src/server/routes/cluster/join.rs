use super::{AppState, node_registry, pg_pool};
use crate::config::ClusterConfig;
use crate::error::{AppError, AppResult};
use crate::services::cluster::join::{PostgresTarget, online_hub, tailnet_origin, valid_id};
use crate::services::cluster::session_routing::resolve_worker_api_base_url;
use axum::{Json, extract::State, http::header::CACHE_CONTROL, response::IntoResponse};
use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum JoinInstructions {
    Ready {
        hub_instance_id: String,
        hub_tailnet_origin: String,
        postgres: PostgresTarget,
        trusted_forward_origin: String,
    },
    ClusterDisabled,
    HubUnavailable,
    TailnetOriginUnavailable,
    PostgresTargetUnavailable,
}

pub(crate) async fn join_instructions(
    State(state): State<AppState>,
) -> AppResult<impl IntoResponse> {
    let config = &state.config.cluster;
    let instructions = if config.enabled {
        let pool = pg_pool(&state)?;
        let nodes = node_registry::list_worker_nodes(pool, config.lease_ttl_secs)
            .await
            .map_err(|_| AppError::internal("cluster registry unavailable"))?;
        guide(
            config,
            state.cluster_instance_id.as_deref(),
            &nodes,
            PostgresTarget::from_options(&pool.connect_options()),
        )
    } else {
        JoinInstructions::ClusterDisabled
    };
    Ok(([(CACHE_CONTROL, "no-store")], Json(instructions)))
}

fn guide(
    config: &ClusterConfig,
    local: Option<&str>,
    nodes: &[Value],
    postgres: Option<PostgresTarget>,
) -> JoinInstructions {
    let Some(hub) = online_hub(nodes) else {
        return JoinInstructions::HubUnavailable;
    };
    let Some(id) = hub["instance_id"].as_str().filter(|id| valid_id(id)) else {
        return JoinInstructions::HubUnavailable;
    };
    let configured = if local == Some(id) {
        resolve_worker_api_base_url(config)
    } else {
        config
            .nodes
            .get(id)
            .and_then(|node| node.trusted_forward_origin.clone())
    };
    let Some(origin) = configured
        .as_deref()
        .and_then(tailnet_origin)
        .filter(|origin| {
            hub["api_base_url"]
                .as_str()
                .and_then(tailnet_origin)
                .as_ref()
                == Some(origin)
        })
    else {
        return JoinInstructions::TailnetOriginUnavailable;
    };
    let Some(postgres) = postgres else {
        return JoinInstructions::PostgresTargetUnavailable;
    };
    JoinInstructions::Ready {
        hub_instance_id: id.to_owned(),
        hub_tailnet_origin: origin.clone(),
        postgres,
        trusted_forward_origin: origin,
    }
}

#[cfg(test)]
mod tests;

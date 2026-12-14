use super::{AppState, node_registry, pg_pool, require_operator};
use crate::config::{ClusterConfig, ClusterRole};
use crate::error::{AppError, AppResult};
use axum::{
    Json,
    extract::{Request, State},
    http::header::CACHE_CONTROL,
    response::IntoResponse,
};
use serde::Serialize;
use serde_json::Value;
use std::net::SocketAddr;
use url::{Host, Url};

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum JoinInstructions {
    Ready {
        hub_instance_id: String,
        hub_tailnet_origin: String,
    },
    ClusterDisabled,
    HubUnavailable,
    TailnetOriginUnavailable,
}

pub(crate) async fn join_instructions(
    State(state): State<AppState>,
    request: Request,
) -> AppResult<impl IntoResponse> {
    require_operator(&state, &request)?;
    let config = &state.config.cluster;
    let instructions = if config.enabled {
        let nodes = node_registry::list_worker_nodes(pg_pool(&state)?, config.lease_ttl_secs)
            .await
            .map_err(|_| AppError::internal("cluster registry unavailable"))?;
        guide(config, state.cluster_instance_id.as_deref(), &nodes)
    } else {
        JoinInstructions::ClusterDisabled
    };
    Ok(([(CACHE_CONTROL, "no-store")], Json(instructions)))
}

fn guide(config: &ClusterConfig, local: Option<&str>, nodes: &[Value]) -> JoinInstructions {
    let mut hubs = nodes.iter().filter(|node| {
        node["status"] == "online"
            && node["effective_role"]
                .as_str()
                .and_then(|role| role.parse::<ClusterRole>().ok())
                == Some(ClusterRole::Hub)
    });
    let Some(hub) = hubs.next().filter(|_| hubs.next().is_none()) else {
        return JoinInstructions::HubUnavailable;
    };
    let Some(id) = hub["instance_id"].as_str().filter(|id| {
        !id.is_empty()
            && id.len() <= 255
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    }) else {
        return JoinInstructions::HubUnavailable;
    };
    let configured = if local == Some(id) {
        config.api_base_url.as_deref()
    } else {
        config
            .nodes
            .get(id)
            .and_then(|node| node.trusted_forward_origin.as_deref())
    };
    let origin = configured.and_then(tailnet_origin).filter(|origin| {
        hub["api_base_url"]
            .as_str()
            .and_then(tailnet_origin)
            .as_ref()
            == Some(origin)
    });
    match origin {
        Some(hub_tailnet_origin) => JoinInstructions::Ready {
            hub_instance_id: id.to_owned(),
            hub_tailnet_origin,
        },
        None => JoinInstructions::TailnetOriginUnavailable,
    }
}

fn tailnet_origin(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let tailnet = match url.host()? {
        Host::Domain(name) => {
            let (device, tailnet) = name.strip_suffix(".ts.net")?.split_once('.')?;
            [device, tailnet].into_iter().all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        }
        Host::Ipv4(ip) => super::super::auth::is_tailnet_peer(Some(SocketAddr::from((ip, 0)))),
        Host::Ipv6(ip) => super::super::auth::is_tailnet_peer(Some(SocketAddr::from((ip, 0)))),
    };
    tailnet.then(|| url.origin().ascii_serialization())
}

#[cfg(test)]
mod tests;

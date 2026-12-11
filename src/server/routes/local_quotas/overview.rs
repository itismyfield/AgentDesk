use std::time::Duration;

use axum::{Json, extract::State, response::IntoResponse};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::timeout;

use super::{AppState, Providers, QuotaProvider, QuotaUnit, claude_label, collect_local_quotas};
use crate::services::{
    cluster::node_registry::list_worker_nodes,
    session_forwarding::{ForwardCallerContext, build_trusted_target, trusted_request},
};

const REGISTRY_TIMEOUT: Duration = Duration::from_secs(5);
const PEER_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_PEER_BYTES: usize = 2 * 1024 * 1024;

#[derive(Serialize)]
struct Overview {
    registry_status: RegistryStatus,
    nodes: Vec<NodeQuotas>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum RegistryStatus {
    Ok,
    Unavailable,
}

#[derive(Serialize)]
struct NodeQuotas {
    instance_id: Option<String>,
    hostname: Option<String>,
    lookup_status: LookupStatus,
    lookup_error: Option<LookupError>,
    providers: Option<Providers>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum LookupStatus {
    Reached,
    LookupFailed,
    Unsupported,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum LookupError {
    Offline,
    MissingOrigin,
    UntrustedTarget,
    RequestFailed,
    Timeout,
    InvalidResponse,
}

#[derive(Deserialize)]
struct PeerQuotas {
    providers: Providers,
}

pub(in crate::server::routes) async fn get(State(state): State<AppState>) -> impl IntoResponse {
    let context = ForwardCallerContext::from(&state);
    let (local, (registry_status, peers)) = tokio::join!(
        collect_local_quotas(state.cluster_instance_id),
        collect_peers(&context),
    );
    let nodes = std::iter::once(NodeQuotas {
        instance_id: local.instance_id,
        hostname: Some(local.hostname),
        lookup_status: LookupStatus::Reached,
        lookup_error: None,
        providers: Some(local.providers),
    })
    .chain(peers)
    .collect();
    (
        [("cache-control", "no-store")],
        Json(Overview {
            registry_status,
            nodes,
        }),
    )
}

async fn collect_peers(context: &ForwardCallerContext) -> (RegistryStatus, Vec<NodeQuotas>) {
    let Some(pool) = context.pg_pool.as_ref() else {
        return (RegistryStatus::Unavailable, Vec::new());
    };
    let Ok(Ok(nodes)) = timeout(
        REGISTRY_TIMEOUT,
        list_worker_nodes(pool, context.config.cluster.lease_ttl_secs),
    )
    .await
    else {
        return (RegistryStatus::Unavailable, Vec::new());
    };
    let peers = nodes.iter().filter_map(|node| {
        let id = node["instance_id"].as_str()?;
        (Some(id) != context.cluster_instance_id.as_deref())
            .then(|| collect_peer(context, id, node))
    });
    (RegistryStatus::Ok, futures::future::join_all(peers).await)
}

async fn collect_peer(context: &ForwardCallerContext, id: &str, node: &Value) -> NodeQuotas {
    let observation = timeout(PEER_TIMEOUT, fetch_peer(context, id, node))
        .await
        .unwrap_or(Err(LookupError::Timeout));
    let (lookup_status, lookup_error, providers) = match observation {
        Ok(Some(providers)) => (LookupStatus::Reached, None, Some(providers)),
        Ok(None) => (LookupStatus::Unsupported, None, None),
        Err(reason) => (LookupStatus::LookupFailed, Some(reason), None),
    };
    NodeQuotas {
        instance_id: Some(id.to_owned()),
        hostname: node["hostname"].as_str().map(str::to_owned),
        lookup_status,
        lookup_error,
        providers,
    }
}

async fn fetch_peer(
    context: &ForwardCallerContext,
    id: &str,
    node: &Value,
) -> Result<Option<Providers>, LookupError> {
    if node["status"] != "online" {
        return Err(LookupError::Offline);
    }
    let origin = node["api_base_url"]
        .as_str()
        .ok_or(LookupError::MissingOrigin)?;
    let target = build_trusted_target(
        &context.config.cluster,
        id,
        origin,
        "node_probe_v1",
        &node["capabilities"],
    )
    .await
    .map_err(|_| LookupError::UntrustedTarget)?;
    let mut response = trusted_request(context, &target, Method::GET, "/api/quotas/local")
        .map_err(|_| LookupError::RequestFailed)?
        .timeout(PEER_TIMEOUT)
        .send()
        .await
        .map_err(request_error)?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(LookupError::RequestFailed);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(request_error)? {
        if bytes.len() + chunk.len() > MAX_PEER_BYTES {
            return Err(LookupError::InvalidResponse);
        }
        bytes.extend_from_slice(&chunk);
    }
    let mut body: PeerQuotas =
        serde_json::from_slice(&bytes).map_err(|_| LookupError::InvalidResponse)?;
    mask_peer_accounts(&mut body.providers);
    Ok(Some(body.providers))
}

fn request_error(error: reqwest::Error) -> LookupError {
    if error.is_timeout() {
        LookupError::Timeout
    } else {
        LookupError::RequestFailed
    }
}

fn mask_peer_accounts(providers: &mut Providers) {
    for provider in providers {
        let allowed_windows: &[&str] = match provider.provider {
            QuotaProvider::Claude => &["5h", "7d", "fable_7d"],
            QuotaProvider::Codex => &["5h", "7d", "credits"],
            QuotaProvider::AntigravityClaude | QuotaProvider::AntigravityGemini => &["usage"],
        };
        for (index, account) in provider.accounts.iter_mut().enumerate() {
            if matches!(provider.provider, QuotaProvider::Claude) {
                let number = account.slot_id.as_deref().and_then(|id| id.parse().ok());
                account.slot_id = number.map(|number: u64| number.to_string());
                account.label = claude_label(number);
            } else {
                account.slot_id = account
                    .slot_id
                    .take()
                    .filter(|id| id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
                account.label = format!("#{}", index + 1);
            }
            account.windows.retain(|name, window| {
                let unit = if name == "credits" {
                    QuotaUnit::Credits
                } else {
                    window.balance = None;
                    QuotaUnit::Percent
                };
                window.resets_at_kst = window
                    .resets_at_kst
                    .filter(|reset| reset.offset().local_minus_utc() == 9 * 3600);
                allowed_windows.contains(&name.as_str()) && window.unit == unit
            });
        }
    }
}

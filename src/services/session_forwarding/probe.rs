use super::{ForwardCallerContext, trusted_request, trusted_target::build_trusted_target};
use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, RwLock};
use std::time::Duration;

const TTL_MS: i64 = 45_000;
const PROBE_INTERVAL: Duration = Duration::from_secs(15);
const PROBE_DEADLINE: Duration = Duration::from_secs(3);
const HTTP_DEADLINE: Duration = Duration::from_secs(2);
const MAX_CONCURRENT_PROBES: usize = 4;
const MAX_PROBE_BODY_BYTES: usize = 4 * 1024;
struct CachedProbe {
    origin: String,
    report: Value,
}
type ProbeReports = BTreeMap<String, CachedProbe>;
static CACHE: LazyLock<RwLock<ProbeReports>> = LazyLock::new(|| RwLock::new(BTreeMap::new()));

enum Trust<'a> {
    Configured(Option<&'a str>),
    Cached,
}

fn report(node: &Value, trust: Trust<'_>) -> Result<Value, &'static str> {
    if node["status"] != "online" {
        return Err("node_offline");
    }
    let id = node["instance_id"]
        .as_str()
        .ok_or("node_identity_missing")?;
    let advertised = node["api_base_url"]
        .as_str()
        .ok_or("worker_api_base_url_missing")?;
    if node["capabilities"]["agentdesk_api"]["node_probe_v1"] != true {
        return Err("session_forwarding_capability_missing");
    }
    let cache = CACHE
        .read()
        .map_err(|_| "forwarding_probe_cache_unavailable")?;
    let cached = cache.get(id);
    let stored = cached.map(|p| p.origin.as_str());
    let configured = match trust {
        Trust::Configured(origin) => origin,
        Trust::Cached => stored,
    };
    super::trusted_target::checked_origin(configured, advertised).map_err(|e| e.code())?;
    let probe = cached
        .filter(|p| !p.report.is_null())
        .ok_or("forwarding_not_probed")?;
    if let Trust::Configured(_) = trust {
        super::trusted_target::checked_origin(stored, advertised).map_err(|e| e.code())?;
    }
    Ok(probe.report.clone())
}

pub fn diagnostics(
    config: &crate::config::ClusterConfig,
    node: &Value,
    local: Option<&str>,
) -> Value {
    let id = node["instance_id"].as_str().unwrap_or_default();
    let configured = config
        .nodes
        .get(id)
        .and_then(|n| n.trusted_forward_origin.as_deref())
        .filter(|s| !s.trim().is_empty());
    let mut result = if Some(id) == local {
        Err("local")
    } else {
        report(node, Trust::Configured(configured))
    }
    .unwrap_or_else(|reason| {
        let status = match reason {
            "forwarding_not_probed" => "not_probed",
            other => other,
        };
        json!({"reachability_verified":false,"trust_validated":false,"reachability_status":status})
    });
    if expired(&result) {
        result["reachability_verified"] = json!(false);
        result["reachability_status"] = json!("probe_expired");
    }
    result["advertised"] = json!(node["api_base_url"].is_string());
    result["configured"] = json!(configured.is_some());
    result
}

fn expired(report: &Value) -> bool {
    report["expires_at_ms"]
        .as_i64()
        .is_some_and(|t| t <= chrono::Utc::now().timestamp_millis())
}

pub(crate) fn readiness_reason(node: &Value) -> Option<String> {
    if node["instance_id"]
        == crate::services::cluster::node_registry::resolve_self_instance_id_without_config()
    {
        return None;
    }
    match report(node, Trust::Cached) {
        Err(reason) => Some(reason.into()),
        Ok(r) if expired(&r) => Some("forwarding_probe_expired".into()),
        Ok(r) if r["reachability_verified"] == true => None,
        Ok(r) => Some(
            r["reachability_status"]
                .as_str()
                .unwrap_or("forwarding_unavailable")
                .into(),
        ),
    }
}

fn targets(context: &ForwardCallerContext, local: &str) -> ProbeReports {
    context
        .config
        .cluster
        .nodes
        .iter()
        .filter(|(id, _)| *id != local)
        .filter_map(|(id, node)| {
            let origin = node
                .trusted_forward_origin
                .as_ref()
                .filter(|s| !s.trim().is_empty())?
                .clone();
            Some((
                id.clone(),
                CachedProbe {
                    origin,
                    report: Value::Null,
                },
            ))
        })
        .collect()
}

pub(crate) fn spawn(config: crate::config::Config, local: String) {
    let context = ForwardCallerContext {
        pg_pool: None,
        config: Arc::new(config),
        cluster_instance_id: Some(local.clone()),
    };
    let initial = targets(&context, &local);
    let empty = initial.is_empty();
    if let Ok(mut cache) = CACHE.write() {
        *cache = initial;
    }
    if empty {
        return;
    }
    tokio::spawn(async move {
        loop {
            probe_round(&context, &local).await;
            tokio::time::sleep(PROBE_INTERVAL).await;
        }
    });
}

async fn probe_round(context: &ForwardCallerContext, local: &str) {
    let results: ProbeReports = stream::iter(targets(context, local))
        .map(|(id, mut entry)| async move {
            entry.report = probe(context, &id).await;
            (id, entry)
        })
        .buffer_unordered(MAX_CONCURRENT_PROBES)
        .collect()
        .await;
    if let Ok(mut cache) = CACHE.write() {
        cache.extend(results);
    }
}

async fn probe(context: &ForwardCallerContext, id: &str) -> Value {
    let node = &context.config.cluster.nodes[id];
    let mut trusted = false;
    let result = tokio::time::timeout(PROBE_DEADLINE, async {
        let target = super::trusted_target::probe_destination(id, node)
            .await
            .map_err(|e| e.code())?;
        trusted = true;
        probe_target(context, &target).await
    })
    .await
    .unwrap_or(Err("forwarding_probe_timeout"));
    let now = chrono::Utc::now().timestamp_millis();
    json!({"trust_validated":trusted,"reachability_verified":result.is_ok(),
        "reachability_status":result.err().unwrap_or("verified"),
        "observed_at_ms":now,"expires_at_ms":now + TTL_MS})
}

async fn probe_target(
    context: &ForwardCallerContext,
    target: &super::TrustedForwardTarget,
) -> Result<(), &'static str> {
    let request = trusted_request(
        context,
        target,
        reqwest::Method::GET,
        "/api/internal/node-probe",
    )
    .map_err(|_| "forwarding_probe_headers_invalid")?;
    use crate::services::cluster::machine_resources;
    let request = if machine_resources::viewing(target.owner_instance_id()) {
        request.header(machine_resources::GPU_VIEW_HEADER, "1")
    } else {
        request
    };
    let response = request
        .timeout(HTTP_DEADLINE)
        .send()
        .await
        .map_err(|_| "forwarding_probe_transport")?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED
        || response.status() == reqwest::StatusCode::FORBIDDEN
    {
        return Err("forwarding_probe_auth_failed");
    }
    if !response.status().is_success() {
        return Err("forwarding_probe_http_failed");
    }
    let body = read_probe_body(response).await?;
    if body["protocol"] != 1 || body["instance_id"].as_str() != Some(target.owner_instance_id()) {
        return Err("forwarding_probe_identity_mismatch");
    }
    Ok(())
}

async fn read_probe_body(mut response: reqwest::Response) -> Result<Value, &'static str> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "forwarding_probe_body_failed")?
    {
        if body.len() + chunk.len() > MAX_PROBE_BODY_BYTES {
            return Err("forwarding_probe_body_too_large");
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| "forwarding_probe_protocol")
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProbeError {
    InvalidRequest,
    NodeUnregistered,
    NodeOffline,
    UntrustedTarget,
    AuthFailed,
    Unsupported,
    Timeout,
    IdentityMismatch,
    InvalidResponse,
    EvidenceStale,
    Unavailable,
}

const READINESS_PROTOCOL: u8 = 2;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadinessRequest {
    protocol: u8,
    request_id: uuid::Uuid,
    boot_id: String,
}

impl ReadinessRequest {
    pub fn boot_id(&self) -> Result<&str, ProbeError> {
        (self.protocol == READINESS_PROTOCOL)
            .then_some(self.boot_id.as_str())
            .ok_or(ProbeError::Unsupported)
    }

    pub fn reply<T: Serialize>(self, id: &str, evidence: T) -> impl Serialize + use<T> {
        ReadinessReply {
            protocol: READINESS_PROTOCOL,
            request_id: self.request_id,
            instance_id: id.to_owned(),
            boot_id: self.boot_id,
            evidence,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadinessReply<T> {
    protocol: u8,
    request_id: uuid::Uuid,
    instance_id: String,
    boot_id: String,
    evidence: T,
}

pub async fn reprobe<T: serde::de::DeserializeOwned>(
    context: &ForwardCallerContext,
    node: &Value,
    boot_id: &str,
) -> Result<T, ProbeError> {
    use reqwest::StatusCode;
    if node["status"] != "online" {
        return Err(ProbeError::NodeOffline);
    }
    let id = node["instance_id"]
        .as_str()
        .ok_or(ProbeError::IdentityMismatch)?;
    let origin = node["api_base_url"]
        .as_str()
        .ok_or(ProbeError::UntrustedTarget)?;
    let target = build_trusted_target(
        &context.config.cluster,
        id,
        origin,
        "node_probe_v1",
        &node["capabilities"],
    )
    .await
    .map_err(|error| match error {
        super::TrustedTargetError::MissingCapability => ProbeError::Unsupported,
        _ => ProbeError::UntrustedTarget,
    })?;
    let request_id = uuid::Uuid::new_v4();
    let request = trusted_request(
        context,
        &target,
        reqwest::Method::POST,
        "/api/internal/node-probe/readiness",
    )
    .map_err(|_| ProbeError::AuthFailed)?
    .json(&ReadinessRequest {
        protocol: READINESS_PROTOCOL,
        request_id,
        boot_id: boot_id.to_owned(),
    });
    let body = tokio::time::timeout(Duration::from_secs(11), async {
        let response = request
            .timeout(Duration::from_secs(12))
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    ProbeError::Timeout
                } else {
                    ProbeError::Unavailable
                }
            })?;
        match response.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(ProbeError::AuthFailed),
            StatusCode::NOT_FOUND
            | StatusCode::METHOD_NOT_ALLOWED
            | StatusCode::NOT_IMPLEMENTED => return Err(ProbeError::Unsupported),
            StatusCode::GATEWAY_TIMEOUT | StatusCode::REQUEST_TIMEOUT => {
                return Err(ProbeError::Timeout);
            }
            StatusCode::CONFLICT => return Err(ProbeError::IdentityMismatch),
            StatusCode::OK => (),
            _ => return Err(ProbeError::Unavailable),
        }
        read_probe_body(response)
            .await
            .map_err(|_| ProbeError::InvalidResponse)
    })
    .await
    .map_err(|_| ProbeError::Timeout)??;
    if body["protocol"] != READINESS_PROTOCOL {
        return Err(ProbeError::Unsupported);
    }
    let reply: ReadinessReply<T> =
        serde_json::from_value(body).map_err(|_| ProbeError::InvalidResponse)?;
    if reply.instance_id != target.owner_instance_id()
        || reply.boot_id != boot_id
        || reply.request_id != request_id
    {
        return Err(ProbeError::IdentityMismatch);
    }
    Ok(reply.evidence)
}

#[cfg(any(test, feature = "test-support"))]
pub use super::trusted_target::TrustedForwardTarget as TrustedForwardTargetForTest;

#[cfg(any(test, feature = "test-support"))]
pub async fn probe_for_test(context: &ForwardCallerContext, node: &Value) -> Value {
    probe_round(
        context,
        context.cluster_instance_id.as_deref().unwrap_or_default(),
    )
    .await;
    diagnostics(
        &context.config.cluster,
        node,
        context.cluster_instance_id.as_deref(),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub async fn probe_target_for_test(
    context: &ForwardCallerContext,
    target: &super::TrustedForwardTarget,
) -> Result<(), &'static str> {
    probe_target(context, target).await
}

pub mod build_witness;

#[cfg(test)]
pub(crate) mod fixture_tests;

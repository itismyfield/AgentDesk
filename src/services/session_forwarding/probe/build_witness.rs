//! Running build per node for the cluster listing; rows from older binaries are filled from the
//! peer's own detailed health, and only when it answers for the boot the row was registered by.
use super::super::trusted_target::build_trusted_target;
use super::super::{ForwardCallerContext, trusted_request};
use serde_json::{Value, json};
use std::time::Duration;

const PEER_DEADLINE: Duration = Duration::from_secs(2);
const MAX_DETAIL_BYTES: usize = 4 * 1024 * 1024;

pub async fn attach(context: &ForwardCallerContext, nodes: &mut [Value]) {
    let local = context.cluster_instance_id.as_deref();
    let builds =
        futures::future::join_all(nodes.iter().map(|node| running_build(context, node, local)))
            .await;
    for (node, build) in nodes.iter_mut().zip(builds) {
        node["running_build"] = build;
    }
}

async fn running_build(context: &ForwardCallerContext, node: &Value, local: Option<&str>) -> Value {
    if let Some(advertised) = node["capabilities"]
        .get("running_build")
        .filter(|build| build.is_object())
    {
        let mut build = advertised.clone();
        build["verification"] = json!("registry");
        return build;
    }
    if node["instance_id"].as_str() == local {
        return unverified("local_not_registered");
    }
    if node["status"] != "online" {
        return unverified("node_offline");
    }
    let Some(boot_id) = node
        .pointer("/capabilities/execution_readiness/boot_id")
        .and_then(Value::as_str)
    else {
        return unverified("registry_boot_missing");
    };
    match tokio::time::timeout(PEER_DEADLINE, peer_detail(context, node, false)).await {
        Ok(Ok(detail)) => from_detail(&detail, boot_id),
        Ok(Err(reason)) => unverified(reason),
        Err(_) => unverified("peer_health_timeout"),
    }
}

fn from_detail(detail: &Value, boot_id: &str) -> Value {
    // An earlier or later boot's proof says nothing about the process this row registered.
    if detail["boot_incarnation"].as_str() != Some(boot_id) {
        return unverified("peer_boot_mismatch");
    }
    let record = &detail["running_binary"];
    match (record["source_sha"].as_str(), record["target"].as_str()) {
        (Some(source_sha), Some(target)) => json!({
            "source_sha": source_sha,
            "target": target,
            "boot_id": boot_id,
            "boot_started_at_ms": record["boot_started_at_ms"],
            "verification": "peer_health_detail",
        }),
        _ => unverified("peer_running_binary_unverified"),
    }
}

fn unverified(reason: &str) -> Value {
    json!({"source_sha": null, "target": null, "verification": "unverified", "reason": reason})
}

async fn peer_detail(
    context: &ForwardCallerContext,
    node: &Value,
    allow_unhealthy: bool,
) -> Result<Value, &'static str> {
    let id = node["instance_id"]
        .as_str()
        .ok_or("node_identity_missing")?;
    let origin = node["api_base_url"]
        .as_str()
        .ok_or("worker_api_base_url_missing")?;
    let capabilities = &node["capabilities"];
    let target = build_trusted_target(
        &context.config.cluster,
        id,
        origin,
        "node_probe_v1",
        capabilities,
    )
    .await
    .map_err(|error| error.code())?;
    let request = trusted_request(context, &target, reqwest::Method::GET, "/api/health/detail")
        .map_err(|_| "peer_health_headers_invalid")?;
    let mut response = request.send().await.map_err(|_| "peer_health_transport")?;
    if !(response.status().is_success()
        || allow_unhealthy && response.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE)
    {
        return Err("peer_health_http_failed");
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "peer_health_body_failed")?
    {
        if body.len() + chunk.len() > MAX_DETAIL_BYTES {
            return Err("peer_health_body_too_large");
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| "peer_health_protocol")
}

pub async fn deployment_detail(
    context: &ForwardCallerContext,
    node: &Value,
) -> Result<Value, &'static str> {
    let boot = node
        .pointer("/capabilities/execution_readiness/boot_id")
        .and_then(Value::as_str)
        .ok_or("registry_boot_missing")?;
    if node["status"] != "online" {
        return Err("node_offline");
    }
    let detail = tokio::time::timeout(PEER_DEADLINE, peer_detail(context, node, true))
        .await
        .map_err(|_| "peer_health_timeout")??;
    if detail["boot_incarnation"].as_str() != Some(boot) {
        return Err("peer_boot_mismatch");
    }
    Ok(detail)
}

//! Only the census policy receives authenticated health observations; JavaScript gets the report.
use serde_json::{Value, json};
use std::time::Duration;

use super::store::RoutineStore;
use crate::services::{legacy_body_census as census, session_forwarding};

pub const SCRIPT_REF: &str = "monitoring/legacy-body-census.js";
const HOST_TIMEOUT: Duration = Duration::from_secs(10);
const TICK_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

pub fn applies(script_ref: &str) -> bool {
    script_ref == SCRIPT_REF
}

fn failed(id: &str, reason: &str) -> Value {
    json!({"host":id,"errors":[reason]})
}

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! {
    pub static TEST_INPUT: (session_forwarding::ForwardCallerContext, Value, i64, String);
}

pub(super) async fn observation(store: &RoutineStore) -> Value {
    let context =
        session_forwarding::ForwardCallerContext::from_live_globals(Some(store.pool().clone()));
    let identity = census::detail_json();
    let selection = std::env::var("AGENTDESK_LEGACY_BODY_CENSUS_HOSTS").unwrap_or_default();
    let now = chrono::Utc::now().timestamp_millis();
    #[cfg(any(test, feature = "test-support"))]
    let (context, identity, now, selection) = TEST_INPUT
        .try_with(Clone::clone)
        .unwrap_or((context, identity, now, selection));
    let mut items = selection.split(',').map(str::trim);
    let (hosts, inputs) = match (items.next(), items.next(), items.next()) {
        (Some(first), Some(second), None)
            if first != second
                && [first, second].iter().copied().all(|id| {
                    !id.is_empty()
                        && id.len() <= 100
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                        && context
                            .config
                            .cluster
                            .nodes
                            .get(id)
                            .is_some_and(|node| node.trusted_forward_origin.is_some())
                }) =>
        {
            let hosts = [first, second];
            let inputs = tokio::time::timeout(TICK_TIMEOUT, collect(store, &context, hosts))
                .await
                .unwrap_or_else(|_| hosts.map(|id| failed(id, "TICK_TIMEOUT")));
            (hosts, Vec::from(inputs))
        }
        _ => (["", ""], Vec::new()),
    };
    let report = census::evaluate(
        hosts,
        &inputs,
        now,
        identity["build_sha"].as_str().unwrap_or_default(),
        identity["census_hash"].as_str().unwrap_or_default(),
    );
    json!({"kind":"legacy_body_census_report","schema_version":1,
        "observation_policy_version":1,"report":report})
}

async fn collect(
    store: &RoutineStore,
    context: &session_forwarding::ForwardCallerContext,
    hosts: [&str; 2],
) -> [Value; 2] {
    let nodes = tokio::time::timeout(
        HOST_TIMEOUT,
        crate::services::cluster::node_registry::list_worker_nodes(
            store.pool(),
            context.config.cluster.lease_ttl_secs,
        ),
    )
    .await;
    let Ok(Ok(nodes)) = nodes else {
        return hosts.map(|id| failed(id, "HOST_REGISTRY_UNAVAILABLE"));
    };
    let (first, second) = tokio::join!(
        fetch(context, &nodes, hosts[0]),
        fetch(context, &nodes, hosts[1]),
    );
    [first, second]
}

async fn fetch(
    context: &session_forwarding::ForwardCallerContext,
    nodes: &[Value],
    id: &str,
) -> Value {
    let result = tokio::time::timeout(HOST_TIMEOUT, async {
        let mut matching = nodes.iter().filter(|node| node["instance_id"] == id);
        let node = matching.next().ok_or("HOST_MISSING")?;
        if matching.next().is_some() || node["status"] != "online" {
            return Err("HOST_REGISTRY_INVALID");
        }
        let origin = node["api_base_url"].as_str().ok_or("HOST_ORIGIN_MISSING")?;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        let loopback = TEST_INPUT
            .try_with(|_| {
                origin
                    .strip_prefix("http://")
                    .and_then(|raw| raw.parse().ok())
                    .map(session_forwarding::loopback_seam::allow_loopback_for_test)
            })
            .ok()
            .flatten();
        let target = session_forwarding::build_trusted_target(
            &context.config.cluster,
            id,
            origin,
            "node_probe_v1",
            &node["capabilities"],
        )
        .await;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        drop(loopback);
        let target = target.map_err(|_| "HOST_TRUST_REJECTED")?;
        let request = session_forwarding::trusted_request(
            context,
            &target,
            reqwest::Method::GET,
            "/api/health/detail",
        )
        .map_err(|_| "HOST_AUTH_UNAVAILABLE")?;
        let mut response = request
            .timeout(HOST_TIMEOUT)
            .send()
            .await
            .map_err(|_| "HOST_GET_FAILED")?;
        if !response.status().is_success() {
            return Err("HOST_HTTP_REJECTED");
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "HOST_BODY_TRUNCATED")? {
            if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err("HOST_BODY_TOO_LARGE");
            }
            bytes.extend_from_slice(&chunk);
        }
        let mut body: Value = serde_json::from_slice(&bytes).map_err(|_| "HOST_BODY_INVALID")?;
        let mut observation = body
            .get_mut("legacy_body_census")
            .map(Value::take)
            .ok_or("HOST_OBSERVATION_MISSING")?;
        if observation["host"] != id
            && let Some(errors) = observation.get_mut("errors").and_then(Value::as_array_mut)
        {
            errors.push(json!("HOST_ENDPOINT_IDENTITY_MISMATCH"));
        }
        Ok(observation)
    })
    .await
    .unwrap_or(Err("HOST_TIMEOUT"));
    result.unwrap_or_else(|reason| failed(id, reason))
}

use super::{CACHE, CachedProbe};
use serde_json::json;

pub(crate) struct ScopedReadinessProbe {
    id: String,
    previous: Option<CachedProbe>,
}

impl ScopedReadinessProbe {
    pub(crate) fn verified(id: &str, origin: &str, expires_at_ms: i64) -> Self {
        let previous = CACHE
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                id.to_owned(),
                CachedProbe {
                    origin: origin.to_owned(),
                    report: json!({
                        "expires_at_ms": expires_at_ms,
                        "reachability_verified": true,
                        "reachability_status": "verified",
                    }),
                },
            );
        Self {
            id: id.to_owned(),
            previous,
        }
    }

    pub(crate) fn expire(&self) {
        if let Some(probe) = CACHE
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&self.id)
        {
            probe.report["expires_at_ms"] = json!(0);
        }
    }
}

impl Drop for ScopedReadinessProbe {
    fn drop(&mut self) {
        let mut cache = CACHE
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(previous) = self.previous.take() {
            cache.insert(self.id.clone(), previous);
        } else {
            cache.remove(&self.id);
        }
    }
}

#[tokio::test]
async fn standby_probes_trusted_peer_without_registry_reads_pg() {
    use crate::config::{ClusterNodeConfig, ClusterRole, Config};
    use crate::db::test_postgres_db::{TestPostgresDb, relation_scans};
    use std::sync::Arc;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    let mut config = Config::default();
    config.cluster.enabled = true;
    config.cluster.role = ClusterRole::Runner;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _guard = super::super::trusted_target::loopback_seam::allow_loopback_for_test(address);
    let server = tokio::spawn(async move {
        let app = axum::Router::new().route(
            "/api/internal/node-probe",
            axum::routing::get(|| async {
                axum::Json(json!({"protocol":1,"instance_id":"standby-hub"}))
            }),
        );
        axum::serve(listener, app).await.unwrap();
    });
    let targets = ["worker_nodes", "dispatch_outbox"];
    let before = relation_scans(&pool, targets).await;
    let idle = super::ForwardCallerContext {
        pg_pool: Some(pool.clone()),
        config: Arc::new(config.clone()),
        cluster_instance_id: Some("standby".into()),
    };
    super::probe_round(&idle, "standby").await;
    let unconfigured = relation_scans(&pool, targets).await;
    config.cluster.nodes.insert(
        "standby-hub".into(),
        ClusterNodeConfig {
            trusted_forward_origin: Some(format!("http://{address}/")),
            allow_private_forwarding: true,
            allow_insecure_http_forwarding: true,
            ..Default::default()
        },
    );
    let context = super::ForwardCallerContext {
        pg_pool: Some(pool.clone()),
        config: Arc::new(config),
        cluster_instance_id: Some("standby".into()),
    };
    super::probe_round(&context, "standby").await;
    let joined = relation_scans(&pool, targets).await;
    server.abort();
    pool.close().await;
    db.drop().await;
    assert_eq!(
        joined, unconfigured,
        "standby read the registry with a trusted hub"
    );
    assert_eq!(
        unconfigured, before,
        "standby read the registry without a target"
    );
    let mut node = json!({"instance_id":"standby-hub","status":"online",
        "api_base_url":format!("http://{address}"),
        "capabilities":{"agentdesk_api":{"node_probe_v1":true}}});
    let status = |node: &serde_json::Value| {
        super::diagnostics(&context.config.cluster, node, Some("standby"))["reachability_status"]
            .clone()
    };
    assert_eq!(status(&node), "verified");
    assert_eq!(super::readiness_reason(&node), None);
    node["status"] = json!("offline");
    assert_eq!(status(&node), "node_offline");
    assert_eq!(
        super::readiness_reason(&node).as_deref(),
        Some("node_offline")
    );
    node["status"] = json!("online");
    node["api_base_url"] = json!("https://different.example");
    assert_eq!(status(&node), "trusted_forward_origin_mismatch");
    assert_eq!(
        super::readiness_reason(&node).as_deref(),
        Some("trusted_forward_origin_mismatch")
    );
    node["capabilities"] = json!({});
    assert_eq!(status(&node), "session_forwarding_capability_missing");
    assert_eq!(
        super::readiness_reason(&node).as_deref(),
        Some("session_forwarding_capability_missing")
    );
}

#[test]
fn standby_reports_missing_trust_before_first_probe() {
    let node = json!({"instance_id":"unconfigured-hub","status":"online",
        "api_base_url":"https://hub.example",
        "capabilities":{"agentdesk_api":{"node_probe_v1":true}}});
    assert_eq!(
        super::diagnostics(&Default::default(), &node, Some("standby"))["reachability_status"],
        "trusted_forward_origin_missing"
    );
    assert_eq!(
        super::readiness_reason(&node).as_deref(),
        Some("trusted_forward_origin_missing")
    );
}

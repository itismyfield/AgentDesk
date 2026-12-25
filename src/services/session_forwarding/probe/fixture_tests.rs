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
                    origin: Some(origin.to_owned()),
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
async fn standby_probes_registry_only_with_remote_forward_origin_pg() {
    use crate::config::{ClusterNodeConfig, ClusterRole, Config};
    use crate::db::test_postgres_db::{TestPostgresDb, relation_scans};
    use std::sync::Arc;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    let mut config = Config::default();
    config.cluster.enabled = true;
    config.cluster.role = ClusterRole::Runner;
    let mut context = super::ForwardCallerContext {
        pg_pool: Some(pool.clone()),
        config: Arc::new(config),
        cluster_instance_id: Some("standby".into()),
    };
    let targets = ["worker_nodes", "dispatch_outbox"];
    let before = relation_scans(&pool, targets).await;
    let _ = super::probe_round(&context, &pool, "standby")
        .await
        .unwrap();
    let idle = relation_scans(&pool, targets).await;
    Arc::make_mut(&mut context.config).cluster.nodes.insert(
        "peer".into(),
        ClusterNodeConfig {
            trusted_forward_origin: Some("https://peer.example:8791".into()),
            ..Default::default()
        },
    );
    let _ = super::probe_round(&context, &pool, "standby")
        .await
        .unwrap();
    let active = relation_scans(&pool, targets).await;
    pool.close().await;
    db.drop().await;

    assert_eq!(
        idle, before,
        "standby read the registry without a probe target"
    );
    assert!(active[0] > idle[0], "configured peer discovery did not run");
}

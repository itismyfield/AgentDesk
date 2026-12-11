//! Observe and pin placement inside the claim transaction.
use serde::Serialize;
use sqlx::{Postgres, Transaction};

use super::RoutineStore;
use crate::services::platform::resolve_self_instance_id_without_config;

#[derive(Clone)]
pub(super) struct ClaimNode {
    instance_id: String,
    lease_ttl_secs: i64,
}

#[derive(Serialize)]
pub(super) struct RunPlacement<'a> {
    requested_node: Option<&'a str>,
    requested_instance_id: Option<String>,
    requested_node_status: Option<&'static str>,
    requested_node_ready: Option<bool>,
    execution_instance_id: String,
    execution_node_ready: Option<bool>,
    fallback_reason: Option<&'static str>,
}

impl RoutineStore {
    /// Supply the server's cluster identity and heartbeat lease for claims.
    pub fn with_claim_node(mut self, instance_id: Option<&str>, lease_ttl_secs: u64) -> Self {
        self.claim_node = Some(ClaimNode {
            instance_id: instance_id
                .map_or_else(resolve_self_instance_id_without_config, str::to_owned),
            lease_ttl_secs: i64::try_from(lease_ttl_secs.max(1)).unwrap_or(i64::MAX),
        });
        self
    }

    pub(super) async fn observe_placement<'a>(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        requested_node: Option<&'a str>,
        runtime_loaded: bool,
    ) -> anyhow::Result<RunPlacement<'a>> {
        let (instance_id, lease_ttl_secs) = match &self.claim_node {
            Some(node) => (node.instance_id.clone(), node.lease_ttl_secs),
            None => (
                resolve_self_instance_id_without_config(),
                crate::config::default_cluster_lease_ttl_secs() as i64,
            ),
        };
        let (requested_instance_id, requested_node_status) = match requested_node {
            None => (None, None),
            Some(selector) if selector == instance_id => (Some(instance_id.clone()), Some("local")),
            Some(selector) => {
                observe_requested_node(tx, selector, &instance_id, lease_ttl_secs).await?
            }
        };
        let requested_is_local = requested_instance_id.as_deref() == Some(instance_id.as_str());
        // Only the claimant can attest to a loaded routine runtime.
        let execution_node_ready = (runtime_loaded && self.claim_node.is_some()).then_some(true);
        Ok(RunPlacement {
            requested_node,
            requested_instance_id,
            requested_node_status,
            requested_node_ready: execution_node_ready.filter(|_| requested_is_local),
            execution_instance_id: instance_id,
            execution_node_ready,
            fallback_reason: (requested_node.is_some() && !requested_is_local)
                .then_some("placement_inactive"),
        })
    }
}

async fn observe_requested_node(
    tx: &mut Transaction<'_, Postgres>,
    selector: &str,
    local_instance_id: &str,
    lease_ttl_secs: i64,
) -> anyhow::Result<(Option<String>, Option<&'static str>)> {
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT instance_id, online
         FROM (
             SELECT instance_id,
                    COALESCE(
                        status = 'online'
                        AND EXTRACT(EPOCH FROM statement_timestamp() - last_heartbeat_at) <= $2::bigint,
                        FALSE
                    ) AS online
             FROM worker_nodes
             WHERE instance_id = $1 OR labels ? $1
         ) matched
         ORDER BY (instance_id = $1) DESC, (instance_id = $3 OR online) DESC
         LIMIT 2",
    )
    .bind(selector)
    .bind(lease_ttl_secs)
    .bind(local_instance_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| anyhow::anyhow!("observe routine execution node {selector}: {error}"))?;

    let mut rows = rows.into_iter();
    let Some((instance_id, online)) = rows.next() else {
        return Ok((None, Some("missing")));
    };
    // Exact instance ID wins over labels; a single active label match ignores stale offline rows.
    let first_active = online || instance_id == local_instance_id;
    if instance_id != selector
        && let Some((second_id, second_online)) = rows.next()
        && first_active == (second_online || second_id == local_instance_id)
    {
        return Ok((None, Some("ambiguous")));
    }
    let status = if instance_id == local_instance_id {
        "local"
    } else if online {
        "online"
    } else {
        "offline"
    };
    Ok((Some(instance_id), Some(status)))
}

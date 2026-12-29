use crate::services::cluster::intake_worker_capabilities::{
    node_supports_intake_provider, node_supports_intake_request,
};
use serde_json::Value;
use sqlx::PgPool;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionOwnerResolution {
    NoOwner,
    LiveLocal {
        instance_id: String,
        stale_instance_ids: Vec<String>,
    },
    LiveForeign {
        instance_id: String,
        stale_instance_ids: Vec<String>,
    },
    LiveForeignIncompatible {
        instance_id: String,
        stale_instance_ids: Vec<String>,
    },
    StaleOwners {
        instance_ids: Vec<String>,
    },
    ConflictingLiveOwners {
        instance_ids: Vec<String>,
    },
}

pub async fn resolve_session_owner(
    pool: &PgPool,
    provider: &str,
    channel_id: &str,
    local: &str,
    worker_lease_ttl_secs: u64,
    preserve_on_cancel: bool,
) -> Result<SessionOwnerResolution, String> {
    let nodes =
        crate::services::cluster::node_registry::list_worker_nodes(pool, worker_lease_ttl_secs);
    resolve(pool, provider, channel_id, local, preserve_on_cancel, nodes).await
}

pub(super) async fn resolve(
    pool: &PgPool,
    provider: &str,
    channel_id: &str,
    local: &str,
    preserve_on_cancel: bool,
    nodes: impl std::future::Future<Output = Result<Vec<Value>, String>>,
) -> Result<SessionOwnerResolution, String> {
    let instance_ids = sqlx::query_scalar(
        "SELECT DISTINCT BTRIM(instance_id) FROM sessions
         WHERE channel_id = $1 AND LOWER(BTRIM(provider)) = LOWER(BTRIM($2))
           AND COALESCE(LOWER(BTRIM(status)), '') NOT IN ('disconnected', 'aborted')
           AND BTRIM(instance_id) <> ''",
    )
    .bind(channel_id)
    .bind(provider)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("query session owner: {error}"))?;

    let intake = Some((provider, preserve_on_cancel));
    SessionOwnerResolution::from_candidates(instance_ids, local, nodes, intake).await
}

impl SessionOwnerResolution {
    pub async fn handoff_owner(
        pool: &PgPool,
        agent: &str,
        provider: &str,
        channel: &str,
        local: &str,
        lease_ttl_secs: u64,
    ) -> Result<Option<String>, String> {
        let (owner, candidates): (Option<String>, Vec<String>) = sqlx::query_as(
        "WITH active AS (SELECT owner_instance_id FROM intake_session_owners
          WHERE provider=$2 AND raw_channel_id=$1 AND status='active')
         SELECT (SELECT owner_instance_id FROM active), ARRAY(
           SELECT DISTINCT BTRIM(instance_id) FROM sessions
           WHERE NOT EXISTS (SELECT FROM active) AND COALESCE(NULLIF(thread_channel_id,''),channel_id)=$1
             AND LOWER(BTRIM(provider))=LOWER(BTRIM($2))
             AND (agent_id=$3 OR agent_id IS NULL) AND BTRIM(instance_id)<>''
             AND COALESCE(LOWER(BTRIM(status)), '') NOT IN ('disconnected','aborted'))",
    ).bind(channel).bind(provider).bind(agent).fetch_one(pool).await.map_err(|e| e.to_string())?;
        if owner.is_some() {
            return Ok(owner);
        }
        let nodes =
            crate::services::cluster::node_registry::list_worker_nodes(pool, lease_ttl_secs);
        Self::for_handoff(candidates, local, nodes).await
    }

    pub async fn for_handoff(
        ids: Vec<String>,
        local: &str,
        nodes: impl std::future::Future<Output = Result<Vec<Value>, String>>,
    ) -> Result<Option<String>, String> {
        use SessionOwnerResolution::*;
        match Self::from_candidates(ids, local, nodes, None).await? {
            NoOwner => Ok(None),
            LiveLocal { instance_id, .. } | LiveForeign { instance_id, .. } => {
                Ok(Some(instance_id))
            }
            _ => Err("handoff owner unavailable".into()),
        }
    }

    pub(super) async fn from_candidates(
        mut ids: Vec<String>,
        local: &str,
        nodes: impl std::future::Future<Output = Result<Vec<Value>, String>>,
        intake: Option<(&str, bool)>,
    ) -> Result<Self, String> {
        use SessionOwnerResolution::*;
        if ids.is_empty() {
            return Ok(NoOwner);
        }
        ids.sort();
        ids.dedup();
        let workers = if ids.iter().any(|id| id != local) {
            nodes
                .await
                .map_err(|error| format!("classify session owner worker: {error}"))?
        } else {
            Vec::new()
        };
        let online = |id: &str| {
            workers.iter().find(|node| {
                node["instance_id"] == id
                    && node["status"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case("online"))
            })
        };
        let (mut live, stale_instance_ids): (Vec<_>, Vec<_>) = ids.into_iter().partition(|id| {
            id == local
                || online(id).is_some_and(|node| {
                    intake.is_none_or(|(provider, _)| node_supports_intake_provider(node, provider))
                })
        });
        if live.len() > 1 {
            return Ok(ConflictingLiveOwners { instance_ids: live });
        }
        let Some(instance_id) = live.pop() else {
            return Ok(StaleOwners {
                instance_ids: stale_instance_ids,
            });
        };
        if instance_id == local {
            Ok(LiveLocal {
                instance_id,
                stale_instance_ids,
            })
        } else if let Some((provider, preserve)) = intake
            && online(&instance_id)
                .is_some_and(|node| !node_supports_intake_request(node, provider, preserve))
        {
            Ok(LiveForeignIncompatible {
                instance_id,
                stale_instance_ids,
            })
        } else {
            Ok(LiveForeign {
                instance_id,
                stale_instance_ids,
            })
        }
    }
}

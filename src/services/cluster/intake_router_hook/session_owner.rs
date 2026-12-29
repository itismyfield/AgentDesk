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
    resolve(
        pool,
        provider,
        channel_id,
        local,
        preserve_on_cancel,
        Source::OwnerOrSessions,
        nodes,
    )
    .await
}

pub(super) enum Source {
    ActiveOwner,
    OwnerOrSessions,
    SessionExecutors,
}

pub(super) async fn resolve(
    pool: &PgPool,
    provider: &str,
    channel_id: &str,
    local: &str,
    preserve_on_cancel: bool,
    source: Source,
    nodes: impl std::future::Future<Output = Result<Vec<Value>, String>>,
) -> Result<SessionOwnerResolution, String> {
    let (owner, mut ids) = candidates(pool, provider, channel_id, None, source).await?;
    ids.extend(owner);
    SessionOwnerResolution::from_candidates(ids, local, nodes, Some((provider, preserve_on_cancel)))
        .await
}

async fn candidates(
    pool: &PgPool,
    provider: &str,
    channel: &str,
    agent: Option<&str>,
    source: Source,
) -> Result<(Option<String>, Vec<String>), String> {
    let id = super::owner_record::OwnerIdentity::new(provider, channel);
    sqlx::query_as(
        "WITH latest AS (SELECT * FROM adk_latest_owner($1,$2) WHERE $4)
         SELECT (SELECT owner_instance_id FROM latest WHERE status='active'), ARRAY(
             SELECT DISTINCT BTRIM(instance_id) FROM sessions
             WHERE $5 AND NOT EXISTS (SELECT FROM latest)
               AND CASE WHEN $3::text IS NULL THEN channel_id ELSE COALESCE(NULLIF(thread_channel_id,''),channel_id) END=$2
               AND LOWER(BTRIM(provider))=$1 AND ($3::text IS NULL OR agent_id=$3 OR agent_id IS NULL)
               AND BTRIM(instance_id)<>'' AND COALESCE(LOWER(BTRIM(status)), '') NOT IN ('disconnected','aborted'))",
    )
    .bind(id.provider())
    .bind(id.raw_channel_id())
    .bind(agent)
    .bind(!matches!(source, Source::SessionExecutors))
    .bind(!matches!(source, Source::ActiveOwner))
    .fetch_one(pool)
    .await
    .map_err(|error| format!("query session owner: {error}"))
}

impl SessionOwnerResolution {
    pub async fn executors(
        pool: &PgPool,
        provider: &str,
        channel: &str,
        local: &str,
        nodes: impl std::future::Future<Output = Result<Vec<Value>, String>>,
    ) -> Result<Self, String> {
        resolve(
            pool,
            provider,
            channel,
            local,
            false,
            Source::SessionExecutors,
            nodes,
        )
        .await
    }

    pub async fn handoff_owner(
        pool: &PgPool,
        agent: &str,
        provider: &str,
        channel: &str,
        local: &str,
        nodes: impl std::future::Future<Output = Result<Vec<Value>, String>>,
    ) -> Result<Option<String>, String> {
        let (owner, candidates) = candidates(
            pool,
            provider,
            channel,
            Some(agent),
            Source::OwnerOrSessions,
        )
        .await?;
        if owner.is_some() {
            return Ok(owner);
        }
        use SessionOwnerResolution::*;
        match Self::from_candidates(candidates, local, nodes, None).await? {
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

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

impl SessionOwnerResolution {
    /// The one live node other than this one the session rows name; see `owns_conversation`.
    pub fn foreign_owner(&self) -> Option<&str> {
        match self {
            Self::LiveForeign { instance_id, .. }
            | Self::LiveForeignIncompatible { instance_id, .. } => Some(instance_id),
            _ => None,
        }
    }
}

/// Whether `instance_id` holds the channel's ordinary Discord conversation row for this bot (a
/// routine's or a snapshot's labelled row never does) and the current owner generation, if one
/// is recorded, is its active one. Only this confirms a foreign owner enough to drop a queue.
pub async fn owns_conversation(
    pool: &PgPool,
    provider: &str,
    channel_id: &str,
    token_hash: &str,
    instance_id: &str,
) -> Result<bool, String> {
    let id = crate::domain::intake_identity::OwnerIdentity::new(provider, channel_id);
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sessions
                 WHERE identity_kind = 'discord_channel' AND discord_token_hash = $3
                   AND LOWER(BTRIM(provider)) = $1 AND channel_id = $2
                   AND BTRIM(instance_id) = $4
                   AND COALESCE(LOWER(BTRIM(status)), '') NOT IN ('disconnected', 'aborted'))
            AND COALESCE((SELECT status = 'active' AND owner_instance_id = $4
                            FROM intake_session_owners
                           WHERE provider = $1 AND raw_channel_id = $2
                           ORDER BY generation DESC LIMIT 1), TRUE)",
    )
    .bind(id.provider())
    .bind(id.raw_channel_id())
    .bind(token_hash)
    .bind(instance_id)
    .fetch_one(pool)
    .await
    .map_err(|error| format!("confirm conversation owner: {error}"))
}

/// The live foreign node confirmed to own the channel's conversation; anything unread or
/// unconfirmed is `None`, so the caller keeps its queue.
pub async fn confirmed_foreign_owner(
    pool: &PgPool,
    provider: &str,
    channel_id: &str,
    token_hash: &str,
    local_instance_id: &str,
) -> Option<String> {
    let ttl = crate::config::runtime_config()
        .cluster
        .lease_ttl_secs
        .max(1);
    let owner = resolve_session_owner(pool, provider, channel_id, local_instance_id, ttl, false);
    let owner = owner.await.ok()?;
    let node = owner.foreign_owner()?;
    let owns = owns_conversation(pool, provider, channel_id, token_hash, node).await;
    owns.ok()?.then(|| node.to_owned())
}

/// Resolve the durable tmux owner for one Discord intake identity.
///
/// Session heartbeats are deliberately not used as a lease: an idle tmux may
/// be healthy without emitting output. Foreign-owner liveness comes from the
/// existing worker-node heartbeat and provider-specific intake capability.
pub async fn resolve_session_owner(
    pool: &PgPool,
    provider: &str,
    channel_id: &str,
    local_instance_id: &str,
    worker_lease_ttl_secs: u64,
    preserve_on_cancel: bool,
) -> Result<SessionOwnerResolution, String> {
    let mut instance_ids: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT DISTINCT NULLIF(BTRIM(instance_id), '') AS instance_id
          FROM sessions
         WHERE channel_id = $1
           AND LOWER(BTRIM(provider)) = LOWER(BTRIM($2))
           AND COALESCE(LOWER(BTRIM(status)), '') NOT IN ('disconnected', 'aborted')
           AND NULLIF(BTRIM(instance_id), '') IS NOT NULL
        "#,
    )
    .bind(channel_id)
    .bind(provider)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("query session owner: {error}"))?;

    instance_ids.sort();
    instance_ids.dedup();
    if instance_ids.is_empty() {
        return Ok(SessionOwnerResolution::NoOwner);
    }

    let has_foreign_candidate = instance_ids
        .iter()
        .any(|instance_id| instance_id != local_instance_id);
    let worker_nodes = if has_foreign_candidate {
        crate::services::cluster::node_registry::list_worker_nodes(pool, worker_lease_ttl_secs)
            .await
            .map_err(|error| format!("classify session owner worker: {error}"))?
    } else {
        Vec::new()
    };

    let mut live_instance_ids = Vec::new();
    let mut incompatible_instance_ids = Vec::new();
    let mut stale_instance_ids = Vec::new();
    for instance_id in &instance_ids {
        let matching_node = (instance_id != local_instance_id)
            .then(|| {
                worker_nodes.iter().find(|node| {
                    node.get("instance_id").and_then(serde_json::Value::as_str)
                        == Some(instance_id.as_str())
                        && node
                            .get("status")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|status| status.eq_ignore_ascii_case("online"))
                })
            })
            .flatten();
        let is_live = instance_id == local_instance_id
            || matching_node.is_some_and(|node| {
                crate::services::cluster::node_registry::node_supports_intake_provider(
                    node, provider,
                )
            });
        if is_live {
            live_instance_ids.push(instance_id.clone());
            if matching_node.is_some_and(|node| {
                !crate::services::cluster::node_registry::node_supports_intake_request(
                    node,
                    provider,
                    preserve_on_cancel,
                )
            }) {
                incompatible_instance_ids.push(instance_id.clone());
            }
        } else {
            stale_instance_ids.push(instance_id.clone());
        }
    }

    match live_instance_ids.as_slice() {
        [] => Ok(SessionOwnerResolution::StaleOwners {
            instance_ids: stale_instance_ids,
        }),
        [instance_id] if instance_id == local_instance_id => {
            Ok(SessionOwnerResolution::LiveLocal {
                instance_id: instance_id.clone(),
                stale_instance_ids,
            })
        }
        [instance_id] if incompatible_instance_ids.is_empty() => {
            Ok(SessionOwnerResolution::LiveForeign {
                instance_id: instance_id.clone(),
                stale_instance_ids,
            })
        }
        [instance_id] => Ok(SessionOwnerResolution::LiveForeignIncompatible {
            instance_id: instance_id.clone(),
            stale_instance_ids,
        }),
        _ => Ok(SessionOwnerResolution::ConflictingLiveOwners {
            instance_ids: live_instance_ids,
        }),
    }
}

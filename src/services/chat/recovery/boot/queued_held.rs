use crate::services::chat::{ChannelId, Duration, ProviderKind, SharedData};

pub async fn standby_channel_owned(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    local: &str,
    sources: Vec<u64>,
) -> bool {
    use crate::services::cluster::intake_router_hook::{
        SessionOwnerResolution,
        owner_record::{OwnerIdentity, read_latest_owner_in_tx},
        resolve_session_owner,
    };
    let Some(pool) = &shared.pg_pool else {
        return false;
    };
    let ids: Vec<_> = sources.into_iter().map(|id| id.to_string()).collect();
    let read = || async {
        let id = channel.to_string();
        let identity = OwnerIdentity::new(provider.as_str(), &id);
        let mut tx = pool.begin().await.ok()?;
        let latest = read_latest_owner_in_tx(&mut tx, &identity).await.ok()?;
        tx.commit().await.ok()?;
        let local_owner = match &latest {
            Some(owner) => owner.owner_instance_id == local && owner.status == "active",
            None => matches!(resolve_session_owner(pool, provider.as_str(), &id, local,
                crate::config::snapshot().map_or_else(|| crate::config::ClusterConfig::default().lease_ttl_secs, |c| c.cluster.lease_ttl_secs), false).await.ok()?,
                SessionOwnerResolution::LiveLocal { stale_instance_ids, .. } if stale_instance_ids.is_empty()),
        };
        if !local_owner {
            return Some(false);
        }
        let view = crate::services::tui_o::cutover::boot_snapshot()
            .and_then(|boot| boot.execution_for(channel.get(), provider.as_str()));
        if view.as_ref().is_some_and(|view| {
            !view.permit.as_ref().is_ok_and(|permit| {
                permit.identity == identity
                    && permit.executor == local
                    && permit.gate().current().epoch().is_some()
                    && latest
                        .as_ref()
                        .is_some_and(|owner| owner.generation == permit.generation)
            })
        }) {
            return Some(false);
        }
        let conflicting: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM intake_outbox d LEFT JOIN intake_outbox r ON r.id=d.routing_receipt_id
                WHERE d.provider=$1 AND d.channel_id=$2 AND NOT d.replay_only AND d.status<>'failed_pre_accept'
                  AND (d.user_msg_id=ANY($3::TEXT[]) OR d.replay_source_message_ids && $3::TEXT[]
                    OR r.user_msg_id=ANY($3::TEXT[]) OR r.replay_source_message_ids && $3::TEXT[])
                  AND (d.target_instance_id<>$4 OR d.owner_instance_id<>$4)
             ) OR CASE WHEN $5::BIGINT IS NULL THEN EXISTS (
                SELECT 1 FROM intake_session_owners WHERE provider=$1 AND raw_channel_id=$2
             ) ELSE NOT EXISTS (
                SELECT 1 FROM intake_session_owners WHERE provider=$1 AND raw_channel_id=$2
                  AND owner_instance_id=$4 AND generation=$5 AND status='active' AND routing_cleanup IS NULL
             ) END",
        ).bind(provider.as_str()).bind(id).bind(&ids).bind(local)
            .bind(latest.as_ref().map(|owner| owner.generation)).fetch_one(pool).await.ok()?;
        Some(!conflicting)
    };
    for _ in 0..2 {
        if let Ok(Some(proof)) = tokio::time::timeout(Duration::from_secs(3), read()).await {
            return proof;
        }
    }
    false
}

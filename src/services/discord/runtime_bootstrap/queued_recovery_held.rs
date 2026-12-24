//! Boot restores whose queue or marker merge failed, retried until they settle.

use super::*;

#[cfg(test)]
#[path = "queued_recovery_held_tests.rs"]
mod tests;

/// Why a boot merge left a channel unsettled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HoldReason {
    /// The channel's pending queue file could not be read or parsed.
    QueueRead,
    /// A write, a refusing actor, or anything else.
    Other(String),
}

impl HoldReason {
    pub(super) fn of(error: &str) -> Self {
        match crate::services::turn_orchestrator::is_queue_unread(error) {
            true => Self::QueueRead,
            false => Self::Other(error.to_owned()),
        }
    }
}

/// A channel whose boot merge failed: the candidates still to merge.
pub(super) struct HeldRestore {
    pub(super) channel: ChannelId,
    pub(super) reason: HoldReason,
    pub(super) queue: Option<Vec<Intervention>>,
    pub(super) marker: Option<(Intervention, Option<ChannelId>)>,
}

pub(super) fn hold<'a>(
    held: &'a mut std::collections::HashMap<ChannelId, HeldRestore>,
    channel: ChannelId,
    error: &str,
) -> &'a mut HeldRestore {
    held.entry(channel).or_insert_with(|| HeldRestore {
        channel,
        reason: HoldReason::of(error),
        queue: None,
        marker: None,
    })
}

/// Seconds before each retry; the last repeats.
const BACKOFF_SECS: [u64; 5] = [5, 15, 60, 300, 900];

pub(super) fn backoff(attempt: usize) -> std::time::Duration {
    let secs = BACKOFF_SECS[attempt.min(BACKOFF_SECS.len() - 1)];
    std::time::Duration::from_secs(secs)
}

pub(super) fn intervention_sources(item: &Intervention) -> impl Iterator<Item = u64> + '_ {
    std::iter::once(item.message_id.get()).chain(item.source_message_ids.iter().map(|id| id.get()))
}

pub(super) async fn standby_channel_owned(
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
            .and_then(|boot| boot.execution(channel.get()));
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

pub(super) fn spawn_retries(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    held: Vec<HeldRestore>,
    standby: Option<String>,
) {
    for mut restore in held {
        let (shared, provider, standby) = (Arc::clone(shared), provider.clone(), standby.clone());
        tokio::spawn(async move {
            for attempt in 0.. {
                tokio::time::sleep(backoff(attempt)).await;
                if let Some(local) = standby.as_deref() {
                    let items = restore
                        .queue
                        .iter()
                        .flatten()
                        .chain(restore.marker.iter().map(|(item, _)| item));
                    let sources = items.flat_map(intervention_sources).collect();
                    if !standby_channel_owned(&shared, &provider, restore.channel, local, sources)
                        .await
                    {
                        continue;
                    }
                }
                let report = settle_once(&shared, &provider, &mut restore).await;
                if report.settled {
                    for work in [RestartWork::Queue, RestartWork::Dispatch] {
                        shared.finish_restart_work(restore.channel, work);
                    }
                    break;
                }
                let channel_id = restore.channel.get();
                tracing::warn!(channel_id, attempt, reason = ?restore.reason, "held restore unsettled");
            }
        });
    }
}

/// What one settle attempt did.
#[derive(Debug, Default)]
pub(super) struct SettleReport {
    pub(super) settled: bool,
    pub(super) kick: Option<IdleQueueKickoffChannelOutcome>,
    pub(super) backstop: bool,
}

/// Retries the failed merges and the actor's own upkeep, then re-watches and kicks the queue.
pub(super) async fn settle_once(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    restore: &mut HeldRestore,
) -> SettleReport {
    let channel = restore.channel;
    let mut report = SettleReport::default();
    if let Some(items) = restore.queue.clone() {
        let merged = mailbox_merge_restored_queue_items(shared, provider, channel, items).await;
        if merged.persistence_error.is_some() {
            return report;
        }
        restore.queue = None;
    }
    if let Some((marker, alt)) = restore.marker.clone() {
        let merge = mailbox_merge_restored_dispatch_marker(shared, provider, channel, marker, alt);
        if merge.await.persistence_error.is_some() {
            return report;
        }
        restore.marker = None;
    }
    let persistence =
        crate::services::discord::queue_persistence_context(shared, provider, channel);
    let probe = shared.mailbox(channel).held_settle_probe(persistence);
    if !matches!(probe.await, Ok(Ok(()))) {
        return report;
    }
    let reason = "boot_restore_settled";
    let kick = super::super::queue_io::kick_idle_queue_channel_if_context_available;
    let kick = kick(shared, provider, channel, reason);
    let outcome = kick.await;
    report.kick = Some(outcome);
    let arm = super::super::queue_io::arm_event_backstop_after_no_start_if_queue_nonempty;
    report.backstop = arm(shared, provider, channel, outcome, reason).await;
    report.settled = true;
    report
}

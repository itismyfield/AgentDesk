use std::sync::Arc;

use crate::domain::ids::ChannelId;

use crate::domain::provider::ProviderKind;
use crate::domain::session_identity::SessionIdentity;
use crate::services::runtime_ports::QueueCancelPort;
use crate::services::turn_cancel_queue_guard::{PurgeCounts, ownerless_empty};
use crate::services::turn_lifecycle::TurnLifecycleTarget;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, PurgeQueueResult, QueuePersistenceContext,
};

use crate::services::turn_orchestrator::Intervention;
#[cfg(any(test, feature = "test-support"))]
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

#[cfg(any(test, feature = "test-support"))]
type PrePurgeProbe = Box<dyn FnOnce() -> futures::future::BoxFuture<'static, ()> + Send>;

#[cfg(any(test, feature = "test-support"))]
static PRE_PURGE_PROBE_FOR_TESTS: LazyLock<Mutex<HashMap<ChannelId, PrePurgeProbe>>> =
    LazyLock::new(Default::default);

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn set_pre_purge_probe_for_test(channel: ChannelId, probe: PrePurgeProbe) {
    PRE_PURGE_PROBE_FOR_TESTS
        .lock()
        .unwrap()
        .insert(channel, probe);
}

#[cfg(any(test, feature = "test-support"))]
async fn run_pre_purge_hook_for_test(channel: ChannelId) {
    let probe = PRE_PURGE_PROBE_FOR_TESTS.lock().unwrap().remove(&channel);
    if let Some(probe) = probe {
        probe().await;
    }
}

pub(crate) async fn schedule_post_cancel_queue_drain<R: QueueCancelPort>(
    health_registry: Option<&Arc<R>>,
    target: &TurnLifecycleTarget,
    reason: &'static str,
) -> Option<usize> {
    let registry = health_registry?;
    let provider = target.provider.as_ref()?;
    let channel_id = target.channel_id?;
    registry
        .as_ref()
        .schedule_pending_queue_drain_after_cancel(provider.as_str(), channel_id, reason)
        .await
}

#[cfg(any(test, feature = "test-support"))]
pub async fn force_purge_channel_mailbox<R: QueueCancelPort>(
    health_registry: Option<&Arc<R>>,
    target: &TurnLifecycleTarget,
    session_key: Option<&str>,
) -> Option<PurgeCounts> {
    force_purge(health_registry, target, session_key, None).await
}

async fn force_purge<R: QueueCancelPort>(
    health_registry: Option<&Arc<R>>,
    target: &TurnLifecycleTarget,
    session_key: Option<&str>,
    pool: Option<&sqlx::PgPool>,
) -> Option<PurgeCounts> {
    let provider = target.provider.as_ref()?;
    let channel_id = target.channel_id?;
    let Some(handle) =
        crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(channel_id)
    else {
        return ownerless_empty(provider, channel_id).then(|| PurgeCounts {
            drained: 0,
            disk_files_removed: 0,
            queue_len_after: None,
            refused_reason: None,
            loss: None,
        });
    };
    let (purge, refused_reason, receipt) = purge_on(
        &handle,
        provider,
        channel_id,
        session_key,
        health_registry.map(Arc::as_ref),
        true,
    )
    .await?;
    let loss = if refused_reason.is_none() {
        Some(
            crate::services::turn_cancel_queue_guard::record_purge_receipt(
                target,
                &receipt,
                true,
                Some(purge.queue_len_after),
                pool,
                "queue_api_cancel_turn_force",
            )
            .await,
        )
    } else {
        None
    };
    let finish = QueueCancelPort::finish_cancelled_provider_channel_mailbox(
        health_registry.map(Arc::as_ref),
        Some(provider.as_str()),
        Some(channel_id.get()),
        "queue_api_force_cancel_post_purge",
        Some(&handle),
    )
    .await;
    if finish.cleared_active_turn {
        tracing::info!(
            provider = provider.as_str(),
            channel_id = channel_id.get(),
            global_active_decremented = finish.global_active_decremented,
            runtime_session_cleared = finish.runtime_session_cleared,
            "force purge finalized cancelled active mailbox turn"
        );
    }
    Some(PurgeCounts {
        refused_reason,
        loss,
        ..purge.into()
    })
}

pub async fn force_purge_and_settle<R: QueueCancelPort>(
    health_registry: Option<&Arc<R>>,
    target: &TurnLifecycleTarget,
    session_key: Option<&str>,
    pool: Option<&sqlx::PgPool>,
) -> Option<PurgeCounts> {
    let purged = force_purge(health_registry, target, session_key, pool).await;
    if let (Some(provider), Some(channel)) = (&target.provider, target.channel_id)
        && let Some(handle) =
            crate::services::turn_orchestrator::ChannelMailboxRegistry::global_handle(channel)
    {
        crate::services::queue::settle_v2_drops(pool, &handle, provider.as_str(), channel).await;
    }
    purged
}

async fn purge_on<R: QueueCancelPort>(
    handle: &ChannelMailboxHandle,
    provider: &ProviderKind,
    channel_id: ChannelId,
    session_key: Option<&str>,
    health_registry: Option<&R>,
    clear_cancelled_active_anchor: bool,
) -> Option<(PurgeQueueResult, Option<String>, Vec<Intervention>)> {
    let mut token_hash = session_key
        .and_then(SessionIdentity::parse)
        .and_then(|identity| identity.token_hash)
        .unwrap_or_default();
    if session_key.is_none()
        && let Some(registry) = health_registry
        && let Some(channel_token_hash) = registry.channel_token_hash(provider, channel_id).await
    {
        token_hash = channel_token_hash;
    }
    let persistence = QueuePersistenceContext::new(provider, &token_hash, None);
    #[cfg(any(test, feature = "test-support"))]
    run_pre_purge_hook_for_test(channel_id).await;
    #[cfg(unix)]
    if let Some(purge) = purge_v2(handle, persistence.clone(), || std::future::ready(())).await {
        return purge;
    }
    if !ownerless_empty(provider, channel_id) {
        return None;
    }
    let purge = handle
        .try_purge_queue(persistence, clear_cancelled_active_anchor)
        .await
        .ok()?;
    if purge.queued_head_refused {
        tracing::warn!(
            provider = provider.as_str(),
            channel_id = channel_id.get(),
            "force purge refused; mailbox preserved"
        );
        return None;
    }
    tracing::info!(
        provider = provider.as_str(),
        channel_id = channel_id.get(),
        purged = purge.drained,
        disk_files_removed = purge.disk_files_removed,
        cleared_active_anchor = purge.cleared_active_anchor,
        session_key,
        "force purged channel mailbox queue"
    );
    Some((purge, None, Vec::new()))
}

#[cfg(unix)]
pub async fn purge_v2<F: std::future::Future<Output = ()>>(
    handle: &ChannelMailboxHandle,
    persistence: QueuePersistenceContext,
    captured: impl FnOnce() -> F,
) -> Option<Option<(PurgeQueueResult, Option<String>, Vec<Intervention>)>> {
    let expected = match handle.try_capture_v2().await {
        Ok(Some(expected)) => expected,
        Ok(None) => return None,
        Err(error) => {
            tracing::warn!(%error, "V2 force purge capture failed; queue preserved");
            return Some(None);
        }
    };
    captured().await;
    let purge = handle.try_purge_queue_if_unchanged(persistence, expected);
    Some(purge.await.ok().and_then(|purge| {
        let kept = purge.queue_preserved() == Some(true);
        if purge.failed.is_some() && !kept {
            return None;
        }
        let result = PurgeQueueResult {
            queued_head_refused: kept,
            drained: purge.receipt.len(),
            queue_len_after: purge.queue_len_after?,
            ..Default::default()
        };
        Some((
            result,
            purge.failed.map(|(_, reason)| reason),
            purge.receipt,
        ))
    }))
}

#[cfg(unix)]
pub(super) mod hosted {
    use sqlx::PgPool;

    use super::{QueuePersistenceContext, SessionIdentity, TurnLifecycleTarget};
    use futures::FutureExt;
    use futures::future::BoxFuture;

    use crate::domain::tmux_cleanup::TmuxCleanupPolicy;
    use crate::services::turn_cancel_finalizer::{
        FinalizeTurnCancelRequest, FinalizedTurnCancel, TurnCancelCorrelation, finalize_turn_cancel,
    };
    use crate::services::turn_cancel_queue_guard::{CancelQueueLoss, record_purge_receipt_on};
    use crate::services::turn_lifecycle::cleanup_policy_observability_surface;
    use crate::services::turn_orchestrator::{
        Released, RetiredExclusion, checked_purge::CheckedPurge,
    };

    pub(in crate::services::queue) const HOSTED_TERMINATE: &str = "hosted-terminate";

    pub(in crate::services::queue) struct HostedForceEffects {
        pub(in crate::services::queue) failed: Option<String>,
        pub(in crate::services::queue) disconnected: bool,
        pub(in crate::services::queue) purge: Option<QueuePurge>,
        pub(in crate::services::queue) loss: Option<CancelQueueLoss>,
        pub(in crate::services::queue) cancelled: FinalizedTurnCancel,
    }

    #[derive(Clone, Copy)]
    pub(in crate::services::queue) struct QueuePurge {
        pub(in crate::services::queue) removed: usize,
        pub(in crate::services::queue) preserved: Option<bool>,
        pub(in crate::services::queue) queue_len_after: Option<usize>,
    }

    impl Released for HostedForceEffects {
        fn released(self) -> BoxFuture<'static, Self> {
            futures::future::ready(self).boxed()
        }
    }

    pub(in crate::services::queue) async fn hosted_force_effects(
        exclusion: &RetiredExclusion,
        pool: PgPool,
        session_key: String,
    ) -> HostedForceEffects {
        let (failed, disconnected, purge, loss) =
            hosted_force_steps(exclusion, &pool, &session_key).await;
        let turn_id = exclusion
            .settled_turn()
            .and_then(|token| token.turn_nonce());
        let request = FinalizeTurnCancelRequest {
            correlation: TurnCancelCorrelation {
                provider: Some(exclusion.provider().clone()),
                channel_id: Some(exclusion.channel()),
                session_key: Some(session_key),
                turn_id: turn_id.map(str::to_string),
            },
            reason: "queue-api cancel_turn (force)".into(),
            surface: cleanup_policy_observability_surface(TmuxCleanupPolicy::CleanupSession {
                termination_reason_code: Some("queue_api_cancel_turn"),
            })
            .into(),
            lifecycle_path: HOSTED_TERMINATE.into(),
            tmux_killed: false,
            inflight_cleared: exclusion.settled_turn().is_some(),
            queue_depth: loss.as_ref().and_then(|loss| loss.queue_depth_after),
            queue_preserved: purge.and_then(|purge| purge.preserved),
            termination_recorded: true,
            completed_at: chrono::Utc::now(),
        };
        HostedForceEffects {
            failed,
            disconnected,
            purge,
            loss,
            cancelled: finalize_turn_cancel(request),
        }
    }

    type Steps = (
        Option<String>,
        bool,
        Option<QueuePurge>,
        Option<CancelQueueLoss>,
    );

    async fn hosted_force_steps(
        exclusion: &RetiredExclusion,
        pool: &PgPool,
        session_key: &str,
    ) -> Steps {
        match exclusion.disconnect_session(pool).await {
            Ok(true) => {}
            Ok(false) => return (Some("session row moved on".into()), false, None, None),
            Err(error) => return (Some(error), false, None, None),
        }
        let Some(actor) = exclusion.actor() else {
            return (None, true, None, None);
        };
        let (provider, channel) = (exclusion.provider(), exclusion.channel());
        let target = TurnLifecycleTarget {
            provider: Some(provider.clone()),
            channel_id: Some(channel),
            tmux_name: String::new(),
        };
        let token = SessionIdentity::parse(session_key).and_then(|identity| identity.token_hash);
        let persistence =
            QueuePersistenceContext::new(provider, token.as_deref().unwrap_or_default(), None);
        let captured = async {
            if token.as_deref() == exclusion.owner_token() {
                actor.v2_adopt_kept_file(&persistence, channel).await?;
            }
            actor.try_capture_v2().await
        };
        let checked = match captured.await {
            Ok(Some(expected)) => {
                #[cfg(any(test, feature = "test-support"))]
                super::run_pre_purge_hook_for_test(channel).await;
                let purge = actor.try_purge_queue_if_unchanged(persistence, expected);
                purge
                    .await
                    .map_err(|_| "queue purge: the mailbox actor did not answer".to_string())
            }
            Ok(None) => match actor.try_purge_queue(persistence, false).await {
                Ok(purge) if !purge.queued_head_refused => Ok(CheckedPurge {
                    receipt: Vec::new(),
                    failed: None,
                    queue_len_after: Some(purge.queue_len_after),
                }),
                _ => Err("queue capture: V2 owner unavailable".to_string()),
            },
            Err(why) => Err(format!("queue capture: {why}")),
        };
        let receipt = checked
            .as_ref()
            .map_or(&[][..], |purge| purge.receipt.as_slice());
        let failed = match &checked {
            Ok(purge) => {
                (purge.failed.as_ref()).map(|(stage, why)| format!("queue purge {stage:?}: {why}"))
            }
            Err(why) => Some(why.clone()),
        };
        let reason = "queue_api_cancel_turn_force";
        let complete = failed.is_none();
        let loss =
            record_purge_receipt_on(actor, &target, receipt, complete, Some(pool), reason).await;
        let mut loss = loss;
        loss.queue_depth_after = checked
            .as_ref()
            .ok()
            .and_then(|purge| purge.queue_len_after);
        crate::services::queue::settle_v2_drops(Some(pool), actor, provider.as_str(), channel)
            .await;
        let purge = checked.as_ref().ok().map(|purge| QueuePurge {
            removed: purge.receipt.len(),
            preserved: purge.queue_preserved(),
            queue_len_after: purge.queue_len_after,
        });
        (failed, true, purge, Some(loss))
    }
}

const RECORD_RETRY_DELAYS: [std::time::Duration; 3] = [
    std::time::Duration::ZERO,
    std::time::Duration::from_millis(250),
    std::time::Duration::from_secs(1),
];

pub async fn settle_v2_drops(
    pool: Option<&sqlx::PgPool>,
    mailbox: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    provider: &str,
    channel: ChannelId,
) {
    let Some(pool) = pool else {
        return;
    };
    let owed = mailbox.v2_request(|slot| Ok(slot.as_ref().map(|o| o.owed_drops())));
    let owed = match owed.await {
        Ok(Some(owed)) => owed,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(channel_id = channel.get(), %error, "owed drop receipts unread");
            return;
        }
    };
    let mut done = Vec::new();
    for owed in owed {
        if record_drop(pool, provider, channel, &owed).await {
            done.push(owed);
        }
    }
    if done.is_empty() {
        return;
    }
    let acked = mailbox.v2_request(move |slot| match slot.as_mut() {
        Some(owner) => owner.ack_owed_drops(&done),
        None => Ok(()),
    });
    if let Err(error) = acked.await {
        tracing::warn!(channel_id = channel.get(), %error, "owed drop receipts stay owed");
    }
}

async fn record_drop(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: ChannelId,
    owed: &crate::services::turn_orchestrator::OwedDrop,
) -> bool {
    let Some(at) = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(owed.at_ms as i64) else {
        return false;
    };
    let turn_id = format!("discord:{}:{}", channel.get(), owed.message_id);
    let channel_id = channel.get().to_string();
    let receipt = crate::db::turns::TurnReceipt {
        turn_id: &turn_id,
        channel_id: &channel_id,
        agent_id: None,
        provider,
        session_key: None,
        started_at: None,
        consumed_origin_ids: &owed.origins,
        outcome: owed.outcome,
        confirmed_at: at,
    };
    for delay in RECORD_RETRY_DELAYS {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        match commit_drop(pool, &receipt, owed.retained_reason.as_deref()).await {
            Ok(()) => return true,
            Err(error) => tracing::warn!(%error, turn_id, "dropped input receipt not committed"),
        }
    }
    false
}

async fn commit_drop(
    pool: &sqlx::PgPool,
    receipt: &crate::db::turns::TurnReceipt<'_>,
    retained_reason: Option<&str>,
) -> Result<(), sqlx::Error> {
    use crate::services::imsg_reply::agy_input;
    use adk_runtime::services::agy_acp::steering;
    let mut tx = pool.begin().await?;
    steering::input_fence(&mut tx, receipt.channel_id).await?;
    let steered = receipt.provider == "antigravity"
        || steering::steered_channel(&mut tx, receipt.channel_id).await?;
    let sql = "INSERT INTO turns (turn_id, channel_id, provider, started_at, finished_at,
                   consumed_origin_ids, terminal_outcome, terminal_confirmed_at, retained_reason)
               SELECT $1, $2, $3, $4, $4, kept.origins, $6, $4, $7
               FROM (SELECT ARRAY(
                   SELECT DISTINCT source FROM unnest($5::TEXT[]) AS source
                    WHERE NOT $8 OR (NOT EXISTS (
                       SELECT 1 FROM agy_acp_steering s
                        WHERE s.channel_id=$2 AND source='discord:' || $2 || ':' || s.message_id
                    ) AND NOT EXISTS (
                       SELECT 1 FROM turns t WHERE t.turn_id<>$1
                        AND t.consumed_origin_ids @> ARRAY['dlg:' || source || '#delivered']::TEXT[]
                    ) AND NOT EXISTS (
                       SELECT 1 FROM turns_archive t WHERE t.turn_id<>$1
                        AND t.consumed_origin_ids @> ARRAY['dlg:' || source || '#delivered']::TEXT[]
                    ))
               ) AS origins) kept
               WHERE cardinality(kept.origins)>0 AND (NOT $8 OR (
                   NOT EXISTS (
                       SELECT 1 FROM agy_acp_steering s
                        WHERE s.channel_id=$2 AND $1='discord:' || $2 || ':' || s.message_id
                   ) AND NOT EXISTS (
                       SELECT 1 FROM turns WHERE turn_id<>$1
                        AND consumed_origin_ids @> ARRAY['dlg:' || $1 || '#delivered']::TEXT[]
                   ) AND NOT EXISTS (
                       SELECT 1 FROM turns_archive WHERE turn_id<>$1
                        AND consumed_origin_ids @> ARRAY['dlg:' || $1 || '#delivered']::TEXT[]
                   )
               ))
               ON CONFLICT(turn_id) DO UPDATE SET
                   consumed_origin_ids = ARRAY(
                       SELECT DISTINCT origin
                       FROM unnest(turns.consumed_origin_ids || EXCLUDED.consumed_origin_ids) AS origin
                       ORDER BY origin),
                   started_at = CASE WHEN turns.terminal_outcome IS NULL
                       THEN EXCLUDED.started_at ELSE turns.started_at END,
                   finished_at = CASE WHEN turns.terminal_outcome IS NULL
                       THEN EXCLUDED.finished_at ELSE turns.finished_at END,
                   session_id = CASE WHEN turns.terminal_outcome IS NULL
                       THEN NULL ELSE turns.session_id END,
                   duration_ms = CASE WHEN turns.terminal_outcome IS NULL
                       THEN NULL ELSE turns.duration_ms END,
                   retained_reason = CASE WHEN turns.terminal_outcome IS NULL
                       THEN EXCLUDED.retained_reason ELSE turns.retained_reason END,
                   terminal_outcome = COALESCE(turns.terminal_outcome, EXCLUDED.terminal_outcome),
                   terminal_confirmed_at =
                       COALESCE(turns.terminal_confirmed_at, EXCLUDED.terminal_confirmed_at)
              RETURNING retained_reason, terminal_outcome";
    let saved = sqlx::query_as::<_, (Option<String>, String)>(sql)
        .bind(receipt.turn_id)
        .bind(receipt.channel_id)
        .bind(receipt.provider)
        .bind(receipt.confirmed_at)
        .bind(receipt.consumed_origin_ids)
        .bind(receipt.outcome.as_str())
        .bind(retained_reason)
        .bind(steered)
        .fetch_optional(&mut *tx)
        .await?;
    if receipt.outcome == crate::db::turns::TerminalOutcome::Cancelled
        && saved
            .as_ref()
            .is_some_and(|(_, outcome)| outcome == receipt.outcome.as_str())
    {
        for origin in receipt
            .consumed_origin_ids
            .iter()
            .filter(|origin| origin.starts_with("a2ui:"))
        {
            crate::db::chat_cards::reopen(&mut tx, receipt, origin).await?;
        }
    }
    if saved.and_then(|(reason, _)| reason).as_deref() == Some(agy_input::MISMATCH)
        && retained_reason == Some(agy_input::MISMATCH)
        && receipt.provider == "antigravity"
        && let [origin] = receipt.consumed_origin_ids
    {
        agy_input::reject(&mut tx, receipt, origin).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
pub async fn commit_drop_for_test(
    pool: &sqlx::PgPool,
    receipt: &crate::db::turns::TurnReceipt<'_>,
) -> Result<(), sqlx::Error> {
    commit_drop(pool, receipt, None).await
}

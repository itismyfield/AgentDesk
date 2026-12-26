use super::*;
pub(in crate::services::discord) mod backstop;
pub mod held_sources;
pub mod human_input;
pub mod input_owner;
#[cfg(any(test, feature = "test-support"))]
pub use input_owner::admission as input_admission;
pub mod resume_intent;
pub mod retained_notice;
pub(in crate::services) use backstop::BackstopSlot;
pub use backstop::QueueReleaseWatch;
#[cfg(any(test, feature = "test-support"))]
pub use backstop::hook_tests as backstop_hooks_for_tests;
pub use backstop::spawn_turn_completion_idle_queue_listener;
pub use backstop::{
    schedule_deferred_idle_queue_kickoff, schedule_deferred_idle_queue_kickoff_immediate,
};

#[cfg(any(test, feature = "test-support"))]
#[path = "queue_io/cancel_reclaim_support_test.rs"]
pub mod cancel_backstop_test_support;

pub mod decision_drain;
pub mod transport;
mod turn_admission;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod v2_cold_fixture_test_support;
pub mod waiting_inputs;
#[cfg(any(test, feature = "test-support"))]
pub use turn_admission::mailbox_recovery_kickoff;
pub use turn_admission::{
    mailbox_enqueue_live_intervention, mailbox_enqueue_observed_intervention,
    mailbox_try_start_turn_behind_queue, mailbox_try_start_turn_kinded_with_feedback,
};

use crate::services::turn_orchestrator::QueuedCancelTarget;
pub use input_owner::ingress::EnqueueCustody;
use input_owner::ingress::commit_in_custody;

#[cfg(unix)]
async fn waiting_native_owner(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<Option<std::sync::Arc<super::native_owners::ChannelOwner>>, String> {
    if !matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        return Ok(None);
    }
    let owners = shared.restart.native_channel_owners.get();
    if !crate::services::tui_o::writer::host::channel_accepts(channel.get())
        && !owners.is_some_and(|owners| owners.knows(channel.get()))
    {
        return Ok(None);
    }
    owners
        .ok_or_else(|| "native channel owner not active".to_owned())?
        .channel(channel.get())
        .await
        .map(Some)
}

#[cfg(unix)]
async fn release_waiting_front(
    mailbox: &ChannelMailboxHandle,
    store: Option<&mut crate::services::turn_orchestrator::native_settlement::ChannelStore>,
    selected: Option<u64>,
) -> Result<(), String> {
    let Some(store) = store else {
        return mailbox
            .v2_request(move |slot| match slot.as_mut() {
                Some(owner) => owner.release_cancelled(selected),
                None => Ok(()),
            })
            .await;
    };
    store
        .revoke_waiting_reservation(mailbox, selected)
        .await
        .map_err(|error| format!("{error:?}"))
}

fn settle_cancelled(
    provider: &ProviderKind,
    channel: ChannelId,
    events: &[QueueExitEvent],
    error: &mut Option<String>,
) {
    if provider != &ProviderKind::Antigravity {
        return;
    }
    let ids = events
        .iter()
        .filter(|event| event.kind == QueueExitKind::Cancelled)
        .flat_map(|event| {
            let item = &event.intervention;
            std::iter::once(item.message_id).chain(item.source_message_ids.iter().copied())
        })
        .map(MessageId::get);
    if let Err(reason) =
        outbound::completed_turn_ledger::settle_without_turn(provider, channel.get(), ids)
    {
        error.get_or_insert(reason);
    }
}

pub async fn mailbox_cancel_queued_primary_message(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    message_id: MessageId,
) -> CancelQueuedMessageResult {
    let target = QueuedCancelTarget::SingleSelection(message_id);
    cancel_queued_with_audit(shared, provider, channel_id, target)
        .await
        .0
}

pub async fn cancel_queued_with_audit(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    target: QueuedCancelTarget,
) -> (CancelQueuedMessageResult, Vec<u64>) {
    let mailbox = match waiting_inputs::load_waiting_queue(shared, provider, channel_id).await {
        Ok(mailbox) => mailbox,
        Err(error) => {
            return (
                CancelQueuedMessageResult {
                    removed: None,
                    queue_exit_events: Vec::new(),
                    persistence_error: Some(error),
                },
                Vec::new(),
            );
        }
    };
    let cancel = mailbox.cancel_queued_primary_message(
        target.clone(),
        queue_persistence_context(shared, provider, channel_id),
    );
    #[cfg(unix)]
    let result = match async {
        let owner = waiting_native_owner(shared, provider, channel_id).await?;
        let mut store = match &owner {
            Some(owner) => Some(owner.lock().await),
            None => None,
        };
        let selected = match target {
            QueuedCancelTarget::FirstMatch(id) | QueuedCancelTarget::SingleSelection(id) => {
                Some(id.get())
            }
            QueuedCancelTarget::Origin(origin) => {
                let reserved = mailbox.v2_request(move |slot| {
                    Ok(slot.as_ref().and_then(|owner| owner.message_of(&origin, 0)))
                });
                reserved.await?
            }
        };
        if selected.is_some() {
            release_waiting_front(&mailbox, store.as_deref_mut(), selected).await?;
        }
        Ok::<_, String>(cancel.await)
    }
    .await
    {
        Ok(result) => result,
        Err(error) => {
            return (
                CancelQueuedMessageResult {
                    removed: None,
                    queue_exit_events: Vec::new(),
                    persistence_error: Some(error),
                },
                Vec::new(),
            );
        }
    };
    #[cfg(not(unix))]
    let result = cancel.await;
    let mut result = result;
    settle_cancelled(
        provider,
        channel_id,
        &result.queue_exit_events,
        &mut result.persistence_error,
    );
    super::receipt_settle::settle_v2_drops(
        shared.pg_pool.as_ref(),
        &mailbox,
        provider.as_str(),
        channel_id,
    )
    .await;
    apply_queue_exit_feedback(shared, channel_id, &result.queue_exit_events).await;
    let audit_missing =
        waiting_inputs::record_cancelled(shared, channel_id, &result.queue_exit_events).await;
    (result, audit_missing)
}

pub(in crate::services::discord) async fn clear_exited_early(
    shared: &SharedData,
    channel: ChannelId,
    events: &[&crate::services::turn_orchestrator::QueueExitEvent],
) {
    let mut ids = Vec::new();
    for event in events {
        ids.push(event.intervention.message_id);
        ids.extend(event.intervention.source_message_ids.iter().copied());
    }
    ids.sort_unstable();
    ids.dedup();
    clear_discarded_early(shared, channel, &ids, false).await;
}

pub async fn clear_discarded_early(
    shared: &SharedData,
    channel: ChannelId,
    ids: &[MessageId],
    explicit_clear: bool,
) {
    #[cfg(unix)]
    Box::pin(input_owner::early_pending::clear_left(
        shared,
        channel,
        ids.iter().copied(),
        explicit_clear && shared.provider == ProviderKind::Antigravity,
        "queue_exit_accept_pending",
    ))
    .await;
    #[cfg(not(unix))]
    let _ = (shared, channel, ids, explicit_clear);
}

pub struct CancelledInput {
    pub author: u64,
    pub id: u64,
    pub text: String,
}

#[derive(Default)]
pub struct CancelAllReport {
    pub queued: Vec<CancelledInput>,
    pub retained: Vec<CancelledInput>,
    pub uncertain: usize,
    pub kept: usize,
    pub error: Option<String>,
    pub count_unknown: bool,
    pub audit_missing: Vec<u64>,
    pub unconfirmed_reservations: Vec<u64>,
    pub continuation_cancelled: bool,
}

pub async fn mailbox_cancel_all_waiting(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> CancelAllReport {
    let (mailbox, _) = match waiting_inputs::adopt_waiting_queue(shared, provider, channel_id).await
    {
        Ok(adopted) => adopted,
        Err(error) => {
            return CancelAllReport {
                error: Some(error),
                count_unknown: true,
                ..Default::default()
            };
        }
    };
    let clear =
        mailbox.v2_request(|slot| slot.as_mut().map(|owner| owner.clear_waiting()).transpose());
    #[cfg(unix)]
    let cleared = async {
        let owner = waiting_native_owner(shared, provider, channel_id).await?;
        let mut store = match &owner {
            Some(owner) => Some(owner.lock().await),
            None => None,
        };
        release_waiting_front(&mailbox, store.as_deref_mut(), None).await?;
        clear.await
    }
    .await;
    #[cfg(not(unix))]
    let cleared = clear.await;
    let (mut report, events) = match cleared {
        Ok(Some(result)) => {
            let (now, instant) = (std::time::SystemTime::now(), std::time::Instant::now());
            let events = result
                .queued
                .iter()
                .chain(&result.retained)
                .cloned()
                .map(|item| QueueExitEvent {
                    intervention:
                        crate::services::turn_orchestrator::pending_queue_item_to_intervention(
                            item, now, instant,
                        ),
                    kind: QueueExitKind::Cancelled,
                })
                .collect::<Vec<_>>();
            let input =
                |item: crate::services::turn_orchestrator::PendingQueueItem| CancelledInput {
                    author: item.author_id,
                    id: item.message_id,
                    text: item.text,
                };
            (
                CancelAllReport {
                    queued: result.queued.into_iter().map(input).collect(),
                    retained: result.retained.into_iter().map(input).collect(),
                    uncertain: result.uncertain,
                    kept: result.kept,
                    continuation_cancelled: result.continuation_cancelled,
                    ..Default::default()
                },
                events,
            )
        }
        Ok(None) => {
            return CancelAllReport {
                error: Some("queue owner unavailable".into()),
                count_unknown: true,
                ..Default::default()
            };
        }
        Err(error) => {
            return CancelAllReport {
                error: Some(error),
                count_unknown: true,
                ..Default::default()
            };
        }
    };
    settle_cancelled(provider, channel_id, &events, &mut report.error);
    super::receipt_settle::settle_v2_drops(
        shared.pg_pool.as_ref(),
        &mailbox,
        provider.as_str(),
        channel_id,
    )
    .await;
    apply_queue_exit_feedback(shared, channel_id, &events).await;
    report.audit_missing = waiting_inputs::record_cancelled(shared, channel_id, &events).await;
    report
}

pub fn schedule_writer_ready_queue_kick(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel_id: ChannelId,
) {
    schedule_deferred_idle_queue_kickoff_immediate(shared, provider, channel_id, "writer_ready");
}

pub fn kick_after_transition(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    held: ChannelId,
    reason: &'static str,
) {
    let key = (channel, held);
    if !shared.restart.queue_transition_waiters.insert(key) {
        return;
    }
    let shared = Arc::clone(shared);
    let provider = provider.clone();
    super::task_supervisor::spawn_observed("queue_transition_released", async move {
        let transition = shared.session_transition_locks.lock(held);
        let guard = transition.lock_owned().await;
        shared.restart.queue_transition_waiters.remove(&key);
        drop(guard);
        schedule_deferred_idle_queue_kickoff_immediate(shared, provider, channel, reason);
    });
}

#[cfg(test)]
#[path = "queue_io/ledger_settlement_tests.rs"]
mod ledger_settlement_tests;

#[cfg(test)]
#[path = "queue_io/idle_queue_tests.rs"]
mod presleep_tests;

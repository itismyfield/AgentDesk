use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

use crate::db::relay_dead_letter::{RelayDeadLetterRecord, record_detached_reporting};
use crate::services::turn_lifecycle::TurnLifecycleTarget;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, ChannelMailboxRegistry, Intervention, QueueIdentity,
};

pub(crate) const KIND_CANCEL_QUEUE_DISCARD: &str = "cancel_queue_discard";

#[derive(Clone, Debug, Default)]
pub struct CancelQueueCapture {
    items: Vec<QueueIdentity>,
    namespace: Option<String>,
    obligation_snapshot: Option<String>,
    observed: bool,
}

impl CancelQueueCapture {
    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct PurgeCounts {
    pub drained: usize,
    pub disk_files_removed: usize,
    pub(crate) own_files_removed: Option<usize>,
    pub queue_len_after: Option<usize>,
    pub refused_reason: Option<String>,
    pub(crate) loss: Option<CancelQueueLoss>,
}

impl From<crate::services::turn_orchestrator::PurgeQueueResult> for PurgeCounts {
    fn from(result: crate::services::turn_orchestrator::PurgeQueueResult) -> Self {
        Self {
            drained: result.drained,
            disk_files_removed: result.disk_files_removed,
            own_files_removed: result.own_files_removed,
            queue_len_after: Some(result.queue_len_after),
            refused_reason: None,
            loss: None,
        }
    }
}

pub enum CancelRemovalWitness {
    Preserve { disk_lost: Option<bool> },
    Purge(Option<PurgeCounts>),
}

pub(crate) fn disk_queue_lost(before: Option<bool>, after: Option<bool>) -> Option<bool> {
    before.zip(after).map(|(before, after)| before && !after)
}

#[derive(Clone, Debug, Default)]
pub struct CancelQueueLoss {
    pub dead_lettered_message_ids: Vec<u64>,
    pub(crate) unpreserved_message_ids: Vec<u64>,
    pub queue_depth_after: Option<usize>,
    pub(crate) proved_nothing_removed: bool,
}

impl CancelQueueLoss {
    pub fn loss_recorded(&self) -> Option<bool> {
        if !self.unpreserved_message_ids.is_empty() {
            return Some(false);
        }
        self.proved_nothing_removed.then_some(true)
    }
}

pub(crate) fn ownerless_empty(
    provider: &crate::services::provider::ProviderKind,
    channel: ChannelId,
) -> bool {
    use crate::services::turn_orchestrator::pending_queue_file_path;
    let Some(path) = pending_queue_file_path(provider, "", channel) else {
        return false;
    };
    let Some(dir) = path.parent() else {
        return false;
    };
    let absent = |path: &std::path::Path| {
        [path.to_path_buf(), path.with_extension("dispatch")]
            .iter()
            .all(|path| {
                std::fs::symlink_metadata(path)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            })
    };
    if !absent(&path) {
        return false;
    }
    match std::fs::read_dir(dir) {
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        Ok(entries) => entries.into_iter().all(|entry| {
            entry.is_ok_and(|entry| {
                entry.file_type().is_ok_and(|kind| {
                    !kind.is_symlink()
                        && (!kind.is_dir() || absent(&entry.path().join(path.file_name().unwrap())))
                })
            })
        }),
    }
}

pub async fn capture_queue_before_cancel(target: &TurnLifecycleTarget) -> CancelQueueCapture {
    let Some(channel_id) = target.channel_id else {
        return CancelQueueCapture::default();
    };
    let Some(handle) = ChannelMailboxRegistry::global_handle(channel_id) else {
        return CancelQueueCapture::default();
    };
    capture_queue_before_cancel_on(&handle).await
}

pub async fn capture_queue_before_cancel_on(handle: &ChannelMailboxHandle) -> CancelQueueCapture {
    handle.v2_request(|slot| {
        let Some(owner) = slot.as_ref() else {
            return Ok(CancelQueueCapture { observed: true, ..Default::default() });
        };
        if owner.pending.is_some() {
            return Ok(CancelQueueCapture::default());
        }
        let snapshot = &owner.snapshot;
        let items = snapshot.items.iter()
            .chain(snapshot.head_injection.iter().flat_map(|head| head.members()))
            .chain(snapshot.retained_inputs.iter().filter(|entry| entry.owed_to_owner()).flat_map(|entry| entry.input.members()))
            .map(crate::services::turn_orchestrator::queued_head::v2::sources::identity)
            .collect();
        let obligations = snapshot.head_injection.is_some()
            || snapshot.retained_inputs.iter().any(|entry| entry.owed_to_owner())
            || snapshot.effort_restart.is_some() || !snapshot.owed_drop_receipts.is_empty()
            || !snapshot.source_bindings.is_empty()
            || snapshot.admission_binds.iter().any(|bind| matches!(
                &bind.at, crate::services::turn_orchestrator::queued_head::v2_types::BindAt::Attempt { .. }
            ))
            || snapshot.closed.refusals().any(|entry| !entry.notice.enqueued)
            || snapshot.holds_input() && snapshot.items.is_empty();
        Ok(CancelQueueCapture {
            items,
            namespace: snapshot.namespace.clone(),
            obligation_snapshot: if obligations { Some(owner.fingerprint()?) } else { None },
            observed: true,
        })
    }).await.unwrap_or_default()
}

pub async fn record_queue_loss_after_cancel(
    target: &TurnLifecycleTarget,
    capture: &CancelQueueCapture,
    witness: CancelRemovalWitness,
) -> CancelQueueLoss {
    if let CancelRemovalWitness::Purge(counts) = witness {
        return counts.and_then(|counts| counts.loss).unwrap_or_default();
    }
    let CancelRemovalWitness::Preserve { disk_lost } = witness else {
        unreachable!()
    };
    let mut outcome = CancelQueueLoss::default();
    if !capture.observed || disk_lost != Some(false) {
        return outcome;
    }
    let Some(handle) = target
        .channel_id
        .and_then(ChannelMailboxRegistry::global_handle)
    else {
        return outcome;
    };
    let empty = target
        .provider
        .as_ref()
        .zip(target.channel_id)
        .is_some_and(|(provider, channel)| ownerless_empty(provider, channel));
    let capture = capture.clone();
    let observed = handle
        .v2_request(move |slot| {
            let Some(owner) = slot.as_ref() else {
                return Ok((
                    capture.namespace.is_none() && capture.is_empty() && empty,
                    None,
                ));
            };
            if owner.pending.is_some() {
                return Ok((false, None));
            }
            let kept: Vec<_> = owner
                .snapshot
                .items
                .iter()
                .chain(
                    owner
                        .snapshot
                        .head_injection
                        .iter()
                        .flat_map(|head| head.members()),
                )
                .chain(
                    owner
                        .snapshot
                        .retained_inputs
                        .iter()
                        .flat_map(|entry| entry.input.members()),
                )
                .map(crate::services::turn_orchestrator::queued_head::v2::sources::identity)
                .collect();
            let preserved = capture.namespace == owner.snapshot.namespace
                && capture.items.iter().all(|item| kept.contains(item))
                && capture.obligation_snapshot.as_ref().is_none_or(|expected| {
                    owner
                        .fingerprint()
                        .is_ok_and(|current| &current == expected)
                });
            Ok((preserved, Some(owner.waiting())))
        })
        .await;
    if let Ok((preserved, depth)) = observed {
        outcome.proved_nothing_removed = preserved;
        outcome.queue_depth_after = depth;
    }
    outcome
}

pub async fn record_cancelled_inputs(
    pool: Option<&PgPool>,
    channel_id: ChannelId,
    removed: &[&Intervention],
    reason: &'static str,
) -> Vec<u64> {
    let mut unrecorded = Vec::new();
    for item in removed {
        if !dead_letter(pool, channel_id.get(), item, reason).await {
            unrecorded.push(item.message_id.get());
        }
    }
    if !unrecorded.is_empty() {
        tracing::warn!(channel_id = channel_id.get(), reason, message_ids = ?unrecorded,
            "queued-input cancel left removed inputs without a cancel_queue_discard row");
    }
    unrecorded
}

#[cfg(unix)]
pub(crate) async fn record_purge_receipt_on(
    handle: &ChannelMailboxHandle,
    target: &TurnLifecycleTarget,
    receipt: &[Intervention],
    complete: bool,
    pool: Option<&PgPool>,
    reason: &'static str,
) -> CancelQueueLoss {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(channel) = target.channel_id {
        run_pre_record_probe_for_test(channel).await;
    }
    let depth = handle
        .v2_request(|slot| {
            Ok(slot
                .as_ref()
                .filter(|owner| owner.pending.is_none())
                .map(|owner| owner.waiting()))
        })
        .await
        .ok()
        .flatten();
    record_purge_receipt(target, receipt, complete, depth, pool, reason).await
}

pub(crate) async fn record_purge_receipt(
    target: &TurnLifecycleTarget,
    receipt: &[Intervention],
    complete: bool,
    depth: Option<usize>,
    pool: Option<&PgPool>,
    reason: &'static str,
) -> CancelQueueLoss {
    let mut outcome = CancelQueueLoss::default();
    let channel_id = target.channel_id.map_or(0, ChannelId::get);
    for item in receipt {
        let message_id = item.message_id.get();
        if dead_letter(pool, channel_id, item, reason).await {
            outcome.dead_lettered_message_ids.push(message_id);
        } else {
            outcome.unpreserved_message_ids.push(message_id);
        }
    }
    outcome.queue_depth_after = depth;
    outcome.proved_nothing_removed = complete && receipt.is_empty();
    report(target, &outcome, reason);
    outcome
}

#[cfg(all(any(test, feature = "test-support"), unix))]
type PreRecordProbe = Box<dyn FnOnce() -> futures::future::BoxFuture<'static, ()> + Send>;

#[cfg(all(any(test, feature = "test-support"), unix))]
static PRE_RECORD_PROBE_FOR_TESTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<ChannelId, PreRecordProbe>>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn set_pre_record_probe_for_test(channel: ChannelId, probe: PreRecordProbe) {
    PRE_RECORD_PROBE_FOR_TESTS
        .lock()
        .unwrap()
        .insert(channel, probe);
}

#[cfg(all(any(test, feature = "test-support"), unix))]
async fn run_pre_record_probe_for_test(channel: ChannelId) {
    let probe = PRE_RECORD_PROBE_FOR_TESTS.lock().unwrap().remove(&channel);
    if let Some(probe) = probe {
        probe().await;
    }
}

async fn dead_letter(
    pool: Option<&PgPool>,
    channel_id: u64,
    item: &Intervention,
    reason: &'static str,
) -> bool {
    let recorded = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = std::sync::Arc::clone(&recorded);
    let handle = record_detached_reporting(
        pool,
        RelayDeadLetterRecord {
            kind: KIND_CANCEL_QUEUE_DISCARD.to_string(),
            channel_id: channel_id.to_string(),
            author_id: Some(item.author_id.get().to_string()),
            message_id: Some(item.message_id.get().to_string()),
            content: item.text.clone(),
            reason: format!("{reason}: cancel removed a queued user message"),
        },
        move |landed| observed.store(landed, std::sync::atomic::Ordering::SeqCst),
    );
    if let Some(handle) = handle {
        let _ = handle.await;
    }
    recorded.load(std::sync::atomic::Ordering::SeqCst)
}

fn report(target: &TurnLifecycleTarget, outcome: &CancelQueueLoss, reason: &'static str) {
    let channel_id = target
        .channel_id
        .map(poise::serenity_prelude::ChannelId::get)
        .unwrap_or(0);
    if !outcome.unpreserved_message_ids.is_empty() {
        tracing::error!(
            channel_id,
            reason,
            message_ids = ?outcome.unpreserved_message_ids,
            "cancel destroyed queued user messages with no durable record (see #5176)"
        );
    } else if !outcome.dead_lettered_message_ids.is_empty() {
        tracing::warn!(
            channel_id,
            reason,
            message_ids = ?outcome.dead_lettered_message_ids,
            "cancel removed queued user messages; recorded them in relay_dead_letter (see #5176)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::health::HealthRegistry;
    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::{PendingQueueItem, QueuePersistenceContext, v2_queue};

    fn target(channel: ChannelId) -> TurnLifecycleTarget {
        TurnLifecycleTarget {
            provider: Some(ProviderKind::Claude),
            channel_id: Some(channel),
            tmux_name: String::new(),
        }
    }

    fn input(id: u64, channel: ChannelId) -> PendingQueueItem {
        serde_json::from_value(serde_json::json!({
            "author_id": 7, "message_id": id, "source_message_ids": [id], "channel_id": channel.get(),
            "queued_generation": 5, "text": format!("input {id}")
        })).unwrap()
    }

    async fn fixture(
        registry: &ChannelMailboxRegistry,
        channel: ChannelId,
        ids: &[u64],
    ) -> ChannelMailboxHandle {
        let handle = registry.handle(channel);
        let ctx = QueuePersistenceContext::new(&ProviderKind::Claude, "", None);
        let (path, namespace) = v2_queue(&ctx, channel).unwrap();
        handle.v2_adopt(path, namespace).await.unwrap();
        for &id in ids {
            handle
                .v2_admit_ticket(input(id, channel), format!("ticket-{id}"))
                .await
                .unwrap();
        }
        handle
    }

    async fn record(
        target: &TurnLifecycleTarget,
        capture: &CancelQueueCapture,
        disk_lost: Option<bool>,
    ) -> CancelQueueLoss {
        record_queue_loss_after_cancel(
            target,
            capture,
            CancelRemovalWitness::Preserve { disk_lost },
        )
        .await
    }

    #[tokio::test]
    async fn queue_truth_purge_requires_a_complete_no_removal_witness() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let registry = ChannelMailboxRegistry::default();
        for (index, mode) in ["empty", "memory", "foreign", "unsupported"]
            .into_iter()
            .enumerate()
        {
            let channel = ChannelId::new(6038760 + index as u64);
            let handle = registry.handle(channel);
            let target = target(channel);
            let capture = capture_queue_before_cancel(&target).await;
            if mode == "memory" {
                fixture(&registry, channel, &[42]).await;
            } else if mode != "empty" {
                let path = crate::services::turn_orchestrator::pending_queue_file_path(
                    &ProviderKind::Claude,
                    "other",
                    channel,
                )
                .unwrap();
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, b"[]").unwrap();
            }
            let purge = crate::services::queue::force_purge_channel_mailbox(
                None::<&std::sync::Arc<HealthRegistry>>,
                &target,
                None,
            )
            .await;
            let loss = record_queue_loss_after_cancel(
                &target,
                &capture,
                CancelRemovalWitness::Purge(purge),
            )
            .await;
            assert_eq!(
                loss.loss_recorded(),
                match mode {
                    "empty" => Some(true),
                    "memory" if cfg!(unix) => Some(false),
                    _ => None,
                }
            );
            if mode != "empty" && mode != "memory" {
                assert!(handle.v2_request(|slot| Ok(slot.is_none())).await.unwrap());
            }
            registry.remove_fixture_for_test(channel);
        }
    }

    #[test]
    fn queue_truth_disk_loss_needs_both_readings() {
        for (before, after, expected) in [
            (None, None, None),
            (None, Some(false), None),
            (None, Some(true), None),
            (Some(false), None, None),
            (Some(true), None, None),
            (Some(false), Some(false), Some(false)),
            (Some(false), Some(true), Some(false)),
            (Some(true), Some(false), Some(true)),
            (Some(true), Some(true), Some(false)),
        ] {
            assert_eq!(disk_queue_lost(before, after), expected);
        }
    }

    #[tokio::test]
    async fn queue_truth_preserved_capture_requires_measured_disk() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let registry = ChannelMailboxRegistry::default();
        let channel = ChannelId::new(6038768);
        fixture(&registry, channel, &[42]).await;
        let target = target(channel);
        let capture = capture_queue_before_cancel(&target).await;
        for (disk_lost, expected) in [(None, None), (Some(true), None), (Some(false), Some(true))] {
            let loss = record(&target, &capture, disk_lost).await;
            assert_eq!(loss.loss_recorded(), expected);
            assert!(loss.dead_lettered_message_ids.is_empty());
        }
    }

    async fn exact_removed(channel: ChannelId) -> (ChannelMailboxHandle, CancelQueueLoss) {
        let registry = ChannelMailboxRegistry::default();
        let handle = fixture(&registry, channel, &[9001]).await;
        let ctx = QueuePersistenceContext::new(&ProviderKind::Claude, "", None);
        #[cfg(unix)]
        let (receipt, depth) = {
            let capture = handle.try_capture_v2().await.unwrap().unwrap();
            let purged = handle
                .try_purge_queue_if_unchanged(ctx, capture)
                .await
                .unwrap();
            assert!(purged.failed.is_none());
            (purged.receipt, purged.queue_len_after)
        };
        #[cfg(not(unix))]
        let (receipt, depth) = {
            use poise::serenity_prelude::MessageId;
            let refused = handle.try_purge_queue(ctx.clone(), false).await.unwrap();
            assert!(refused.queued_head_refused);
            assert_eq!(refused.queue_len_after, 1);
            let removed = handle
                .cancel_queued_primary_message(MessageId::new(9001), ctx)
                .await;
            assert!(removed.persistence_error.is_none());
            (vec![removed.removed.unwrap()], Some(0))
        };
        let loss =
            record_purge_receipt(&target(channel), &receipt, true, depth, None, "test").await;
        (handle, loss)
    }

    #[tokio::test]
    async fn records_the_queued_message_a_cancel_removed() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let (_, loss) = exact_removed(ChannelId::new(5176301)).await;
        assert_eq!(loss.unpreserved_message_ids, [9001]);
        assert_eq!(loss.loss_recorded(), Some(false));
    }

    #[tokio::test]
    async fn the_guard_never_writes_to_the_mailbox() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let (handle, loss) = exact_removed(ChannelId::new(5176302)).await;
        assert_eq!(
            handle
                .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.len()))
                .await
                .unwrap(),
            0
        );
        assert_eq!(loss.unpreserved_message_ids, [9001]);
    }

    #[tokio::test]
    async fn the_promoted_message_is_not_recorded_as_lost() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let channel = ChannelId::new(5176303);
        let registry = ChannelMailboxRegistry::default();
        let handle = fixture(&registry, channel, &[70]).await;
        let capture = capture_queue_before_cancel(&target(channel)).await;
        handle.v2_arm_head_for_tests("active").await.unwrap();
        let loss = record(&target(channel), &capture, Some(false)).await;
        assert!(
            loss.unpreserved_message_ids.is_empty() && loss.dead_lettered_message_ids.is_empty()
        );
        assert_eq!(loss.loss_recorded(), Some(true));
    }

    #[tokio::test]
    async fn an_intact_queue_is_left_alone() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let channel = ChannelId::new(5176304);
        let registry = ChannelMailboxRegistry::default();
        let handle = fixture(&registry, channel, &[9003]).await;
        let capture = capture_queue_before_cancel(&target(channel)).await;
        handle
            .v2_admit_ticket(input(9004, channel), "late".into())
            .await
            .unwrap();
        let loss = record(&target(channel), &capture, Some(false)).await;
        assert_eq!(loss.loss_recorded(), Some(true));
        assert_eq!(
            handle
                .v2_request(|slot| Ok(slot
                    .as_ref()
                    .unwrap()
                    .snapshot
                    .items
                    .iter()
                    .map(|i| i.message_id)
                    .collect::<Vec<_>>()))
                .await
                .unwrap(),
            [9003, 9004]
        );
    }

    #[tokio::test]
    async fn an_unreadable_queue_reports_no_verdict() {
        let unknown = target(ChannelId::new(5176305));
        let capture = capture_queue_before_cancel(&unknown).await;
        assert_eq!(
            record(&unknown, &capture, Some(false))
                .await
                .loss_recorded(),
            None
        );
    }

    #[tokio::test]
    async fn a_disk_only_removal_is_not_reported_as_recorded() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let channel = ChannelId::new(5176306);
        let registry = ChannelMailboxRegistry::default();
        let _handle = registry.handle(channel);
        let capture = capture_queue_before_cancel(&target(channel)).await;
        assert!(capture.is_empty() && capture.observed);
        assert_eq!(
            record(&target(channel), &capture, Some(true))
                .await
                .loss_recorded(),
            None
        );
    }

    type BreakMailbox = fn(&ChannelMailboxRegistry, ChannelId);
    const DEAD_MAILBOXES: [(&str, BreakMailbox); 2] = [
        (
            "closed",
            ChannelMailboxRegistry::insert_unreachable_for_test,
        ),
        (
            "reply-dropping",
            ChannelMailboxRegistry::insert_reply_dropping_for_test,
        ),
    ];

    #[tokio::test]
    async fn a_dead_mailbox_capture_reports_no_verdict() {
        for (offset, (kind, kill)) in DEAD_MAILBOXES.into_iter().enumerate() {
            let channel = ChannelId::new(6038301 + offset as u64);
            kill(&ChannelMailboxRegistry::default(), channel);
            let capture = capture_queue_before_cancel(&target(channel)).await;
            assert!(!capture.observed, "{kind}");
            assert_eq!(
                record(&target(channel), &capture, Some(false))
                    .await
                    .loss_recorded(),
                None,
                "{kind}"
            );
        }
    }

    #[tokio::test]
    async fn a_mailbox_that_dies_after_capture_keeps_nothing_and_still_reports_failure() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        for (offset, (kind, kill)) in DEAD_MAILBOXES.into_iter().enumerate() {
            let channel = ChannelId::new(6038311 + offset as u64);
            let registry = ChannelMailboxRegistry::default();
            fixture(&registry, channel, &[9311]).await;
            let capture = capture_queue_before_cancel(&target(channel)).await;
            assert_eq!(capture.items[0].primary, 9311);
            kill(&registry, channel);
            let loss = record(&target(channel), &capture, Some(false)).await;
            assert_eq!(loss.queue_depth_after, None, "{kind}");
            assert!(
                loss.unpreserved_message_ids.is_empty()
                    && loss.dead_lettered_message_ids.is_empty(),
                "{kind}: no removal receipt"
            );
            assert_eq!(
                loss.loss_recorded(),
                None,
                "{kind}: unknown, not inferred loss"
            );
        }
    }
}

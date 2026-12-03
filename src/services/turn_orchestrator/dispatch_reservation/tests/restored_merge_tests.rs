//! A boot snapshot merged after its items left the queue file never brings them back,
//! while items the file still holds are restored as before.

use super::*;
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use crate::services::turn_orchestrator::{load_pending_queues, save_channel_queue};

const TOKEN: &str = "restored-merge";

fn ctx() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, TOKEN, None)
}

fn item(id: u64) -> Intervention {
    single_source_intervention(MessageId::new(id), &format!("input {id}"))
}

fn ids(queue: &[Intervention]) -> Vec<u64> {
    queue.iter().map(|item| item.message_id.get()).collect()
}

fn disk_ids(channel: ChannelId) -> Vec<u64> {
    ids(&load_channel_pending_queue(&ProviderKind::Claude, TOKEN, channel).0)
}

/// Leaves `items` in the queue file as a previous process did and reads them back with the boot
/// loader, as the boot restore does before its awaits.
fn boot_snapshot(channel: ChannelId, items: &[Intervention]) -> Vec<Intervention> {
    save_channel_queue(&ProviderKind::Claude, TOKEN, channel, items, None).unwrap();
    let mut queues = load_pending_queues(&ProviderKind::Claude, TOKEN).0;
    queues.remove(&channel).unwrap_or_default()
}

fn with_root<F: std::future::Future<Output = ()>>(test: impl FnOnce() -> F) {
    let _lock = lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    let _env = EnvGuard::set_root(tmp.path());
    run_async(test());
}

async fn memory(handle: &ChannelMailboxHandle) -> Vec<u64> {
    ids(&handle.snapshot().await.intervention_queue)
}

#[test]
fn a_boot_item_cleared_before_the_merge_stays_cleared() {
    with_root(|| async {
        let channel = ChannelId::new(6_258_001);
        let snapshot = boot_snapshot(channel, &[item(6_258_011)]);
        let handle = ChannelMailboxRegistry::default().handle(channel);
        handle.clear(ctx()).await;
        assert!(disk_ids(channel).is_empty(), "the clear emptied the file");

        let merged = handle.merge_restored_queue_items(snapshot, ctx()).await;
        assert_eq!((merged.absorbed, merged.persistence_error), (0, None));
        assert!(memory(&handle).await.is_empty(), "Q stays discarded");
        assert!(disk_ids(channel).is_empty(), "Q is not written back");
    });
}

#[test]
fn a_live_enqueue_before_the_merge_keeps_both_items() {
    with_root(|| async {
        let channel = ChannelId::new(6_258_009);
        let snapshot = boot_snapshot(channel, &[item(6_258_091)]);
        let handle = ChannelMailboxRegistry::default().handle(channel);
        assert!(handle.enqueue(item(6_258_092), ctx()).await.enqueued);

        let merged = handle.merge_restored_queue_items(snapshot, ctx()).await;
        assert_eq!(merged.persistence_error, None);
        assert_eq!(memory(&handle).await, [6_258_091, 6_258_092]);
        assert_eq!(disk_ids(channel), [6_258_091, 6_258_092]);
    });
}

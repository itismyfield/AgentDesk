//! After a clear, no actor of this process reads back a file the clear could not rewrite, and its
//! successors read back every write landed since; a restart may still read the old files.

use super::*;

fn other() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, "queued-head-other", None)
}

/// The purge a live process runs: the idle actor goes and its successor takes the same fence.
async fn recreated(registry: &ChannelMailboxRegistry, channel: ChannelId) -> ChannelMailboxHandle {
    let removed = registry.remove_idle_entry(channel).await;
    assert_eq!(removed, registry_purge::MailboxPurgeOutcome::Removed);
    registry.handle(channel)
}

async fn hydrated(handle: &ChannelMailboxHandle, persistence: QueuePersistenceContext) -> Vec<u64> {
    let hydrated = handle.hydrate_pending_queue_from_disk(persistence).await;
    assert_eq!(hydrated.persistence_error, None);
    ids(queued(handle).await)
}

/// Fails every removal and publish of the channel's next clear, so its old files all stay.
fn fail_every_clear_write(channel: ChannelId) {
    ChannelMailboxRegistry::fail_clear_removals(channel, false, 2, false);
    ChannelMailboxRegistry::fail_clear_removals(channel, true, 2, false);
    fail_queue_saves(channel, 2);
}

/// A queue and an Unknown head a failed clear left on disk are neither hydrated nor a claim
/// barrier for the successor; only a restart reads them.
#[test]
fn a_successor_reads_nothing_a_failed_clear_left_on_disk() {
    let _root = root();
    block_on(async {
        let channel = ChannelId::new(6_995_101);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel);
        let head = human(61, 7, "status?");
        assert!(handle.enqueue(head.clone(), ctx()).await.enqueued);
        let ticket = reserve(&handle, &head).await;
        assert_eq!(
            settle(&handle, ticket, HeadOutcome::Unconfirmed).await,
            "unknown"
        );
        assert!(handle.enqueue(human(62, 8, "b"), ctx()).await.enqueued);
        let before = std::fs::read(queue_path(channel)).unwrap();
        fail_every_clear_write(channel);

        let cleared = handle.clear(ctx()).await;

        let failed = ["queue_unlink", "marker_unlink", "queue_publish"];
        assert_eq!(cleared.persistence.failed, failed);
        let successor = recreated(&registry, channel).await;
        assert!(hydrated(&successor, ctx()).await.is_empty());
        assert_eq!(std::fs::read(queue_path(channel)).unwrap(), before);
        let order = TurnAdmissionOrder::BehindQueue;
        assert!(
            starts(&successor, 64, order).await,
            "the head left on disk holds no claim"
        );
        assert_eq!(
            restarted(channel).await,
            [61, 62],
            "a restart reads what stayed"
        );
    });
}

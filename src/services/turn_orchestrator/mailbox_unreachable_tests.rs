use std::sync::Arc;

use super::mailbox_fixture::reply_dropping_handle;
use super::test_support::{closed_handle, make_intervention};
use super::{
    ChannelMailboxHandle, MailboxUnreachable, QueuePersistenceContext, RecoveryDoneSignal,
    spawn_channel_mailbox,
};
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

async fn assert_turn_queries_unreachable(handle: &ChannelMailboxHandle) {
    assert_eq!(handle.has_active_turn().await, Err(MailboxUnreachable));
    assert_eq!(
        handle.has_blocking_active_turn().await,
        Err(MailboxUnreachable)
    );
    assert!(matches!(
        handle.cancel_token().await,
        Err(MailboxUnreachable)
    ));
}

#[tokio::test]
async fn measured_idle_is_distinct_from_unreachable_actor() {
    let live = spawn_channel_mailbox(
        ChannelId::new(6046),
        Default::default(),
        Default::default(),
        Arc::new(RecoveryDoneSignal::new()),
    );
    assert_eq!(live.has_active_turn().await, Ok(false));
    assert_eq!(live.has_blocking_active_turn().await, Ok(false));
    assert!(matches!(live.cancel_token().await, Ok(None)));

    assert_turn_queries_unreachable(&closed_handle()).await;
    assert_turn_queries_unreachable(&reply_dropping_handle()).await;
}

fn live_mailbox(channel_id: u64) -> ChannelMailboxHandle {
    spawn_channel_mailbox(
        ChannelId::new(channel_id),
        Default::default(),
        Default::default(),
        Arc::new(RecoveryDoneSignal::new()),
    )
}

/// A purge whose empty save failed rolls its queue back, and its reply must say so.
#[tokio::test]
async fn purge_reports_the_queue_it_rolled_back_after_a_failed_empty_save() {
    let temp = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
    let (channel_id, provider) = (6_038_203, ProviderKind::Claude);
    let flat = QueuePersistenceContext::new(&provider, "", None);
    let live = live_mailbox(channel_id);
    let item = make_intervention(6_038_204, "survives the purge", std::time::Instant::now());
    live.replace_queue(
        vec![item],
        QueuePersistenceContext::new(&provider, "tokB", None),
    )
    .await;
    super::pending_queue_persistence::save_fault::fail_next(ChannelId::new(channel_id));

    let purged = live.try_purge_queue(flat.clone(), true).await.unwrap();
    assert_eq!(
        (purged.drained, purged.disk_files_removed),
        (0, 1),
        "{purged:?}"
    );
    assert_eq!(
        purged.own_files_removed,
        Some(0),
        "a failed save unlinked nothing"
    );
    assert_eq!(
        purged.queue_len_after, 1,
        "the rolled-back item is still queued"
    );
    assert_eq!(live.snapshot().await.intervention_queue.len(), 1);

    let emptied = live.try_purge_queue(flat, true).await.unwrap();
    assert_eq!(
        (emptied.drained, emptied.queue_len_after),
        (1, 0),
        "{emptied:?}"
    );
}

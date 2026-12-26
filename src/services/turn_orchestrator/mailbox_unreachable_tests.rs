use std::sync::Arc;

use super::QueuePersistenceContext;
use super::mailbox_fixture::reply_dropping_handle;
use super::test_support::closed_handle;
use super::test_support::{admit_v2_fixture, make_intervention};
use super::{ChannelMailboxHandle, MailboxUnreachable, RecoveryDoneSignal, spawn_channel_mailbox};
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
        Arc::new(RecoveryDoneSignal::new()),
    )
}

#[tokio::test]
async fn purge_reports_the_queue_it_rolled_back_after_a_failed_empty_save() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (channel_id, provider) = (6_038_203, ProviderKind::Claude);
    let channel = ChannelId::new(channel_id);
    let ctx = QueuePersistenceContext::new(&provider, "tokB", None);
    let live = live_mailbox(channel_id);
    let item = make_intervention(6_038_204, "survives the purge", std::time::Instant::now());
    admit_v2_fixture(&live, channel, item, &ctx).await.unwrap();
    let path = super::pending_queue_file_path(&provider, "tokB", channel).unwrap();
    let before = std::fs::read(&path).unwrap();
    #[cfg(not(unix))]
    {
        let purged = live.try_purge_queue(ctx, false).await.unwrap();
        assert!(purged.queued_head_refused);
        assert_eq!(purged.queue_len_after, 1);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    #[cfg(unix)]
    {
        let captured = live.try_capture_v2().await.unwrap().unwrap();
        live.v2_request(|slot| {
            slot.as_mut().unwrap().fault = super::queued_head::v2::Fault::Before;
            Ok(())
        })
        .await
        .unwrap();
        let purged = live
            .try_purge_queue_if_unchanged(ctx.clone(), captured)
            .await
            .unwrap();
        assert_eq!(purged.queue_preserved(), Some(true));
        assert_eq!(purged.queue_len_after, Some(1));
        assert!(purged.receipt.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            live.snapshot().await.v2_queue.map(|(depth, _)| depth),
            Some(1)
        );
        live.v2_request(|slot| {
            slot.as_mut().unwrap().fault = super::queued_head::v2::Fault::None;
            Ok(())
        })
        .await
        .unwrap();
        let captured = live.try_capture_v2().await.unwrap().unwrap();
        let emptied = live
            .try_purge_queue_if_unchanged(ctx, captured)
            .await
            .unwrap();
        assert_eq!(
            (emptied.receipt.len(), emptied.queue_len_after),
            (1, Some(0))
        );
    }
}

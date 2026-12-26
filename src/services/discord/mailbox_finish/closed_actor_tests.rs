use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use futures::FutureExt;
use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use crate::services::discord::health::test_support::{FollowUp, isolated_runtime_root};
use crate::services::discord::{self as discord, SharedData};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::registry_purge::MailboxPurgeOutcome;
use crate::services::turn_orchestrator::{PendingQueueItem, RecoveryDoneSignal};

const QUEUED: u64 = 21;
const OFFERED: u64 = 22;

fn latched(signal: &RecoveryDoneSignal) -> bool {
    signal.wait().now_or_never().is_some()
}

async fn queued_behind_purge<'a, T>(
    shared: &SharedData,
    channel: ChannelId,
    wrapper: impl Future<Output = T> + 'a,
) -> Pin<Box<dyn Future<Output = T> + 'a>> {
    let purge = shared.mailboxes.remove_idle_entry(channel);
    tokio::pin!(purge);
    assert!(futures::poll!(purge.as_mut()).is_pending());
    let mut wrapper: Pin<Box<dyn Future<Output = T> + 'a>> = Box::pin(wrapper);
    assert!(futures::poll!(wrapper.as_mut()).is_pending());
    assert_eq!(purge.await, MailboxPurgeOutcome::Removed);
    wrapper
}

#[tokio::test]
async fn refused_wrapper_request_runs_no_follow_up() {
    let _root = isolated_runtime_root();
    let provider = ProviderKind::Claude;
    let shared = discord::make_shared_data_for_tests();
    let mut followed_up = Vec::new();
    for (index, case) in FollowUp::ALL.into_iter().enumerate() {
        let channel = ChannelId::new(5_951_601 + index as u64);
        let old = shared.mailbox(channel);
        let message = MessageId::new(QUEUED);
        let request = case.run(&shared, &provider, channel, message, None);
        let wrapper = queued_behind_purge(&shared, channel, request).await;
        let successor = shared.mailbox(channel);
        let kickoff = successor
            .recovery_kickoff(Arc::new(CancelToken::new()), UserId::new(1), None)
            .await;
        assert!(kickoff.activated_turn(), "{case:?}: {kickoff:?}");
        wrapper.await;
        let recovering = successor.snapshot().await.recovery_started_at.is_some();
        if latched(old.recovery_done()) || latched(successor.recovery_done()) || !recovering {
            followed_up.push(case);
        }
        discord::mailbox_finish_turn(&shared, &provider, channel).await;
    }
    assert!(
        followed_up.is_empty(),
        "a refused request still ran wrapper follow-up: {followed_up:?}"
    );
}

fn original(channel: ChannelId, id: u64) -> PendingQueueItem {
    serde_json::from_value(serde_json::json!({
        "author_id":7,"message_id":id,"channel_id":channel.get(),
        "source_message_ids":[id],"queued_generation":1,"text":format!("original {id}")
    }))
    .unwrap()
}

#[tokio::test]
async fn restitution_during_purge_lands_on_the_successor() {
    let _root = isolated_runtime_root();
    let provider = ProviderKind::Claude;
    let shared = discord::make_shared_data_for_tests();
    let channel = ChannelId::new(5_951_611);
    let old = shared.mailbox(channel);
    let persistence = shared.queue_persistence_context(&provider);
    let admitted = shared.mailboxes.with_current_mailbox(channel, |handle| {
        let persistence = persistence.clone();
        async move {
            handle
                .v2_ensure_channel(&persistence, channel)
                .await
                .unwrap();
            handle
                .v2_admit_ticket(original(channel, OFFERED), "offered".into())
                .await
                .unwrap();
        }
    });
    let wrapper = queued_behind_purge(&shared, channel, admitted).await;
    let successor = shared.mailbox(channel);
    successor
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
    successor
        .v2_admit_ticket(original(channel, QUEUED), "queued".into())
        .await
        .unwrap();
    wrapper.await;
    let ids = successor
        .v2_request(|slot| {
            Ok(slot
                .as_ref()
                .unwrap()
                .snapshot
                .items
                .iter()
                .map(|item| item.message_id)
                .collect::<Vec<_>>())
        })
        .await
        .unwrap();
    assert_eq!(ids, [QUEUED, OFFERED]);
    assert!(old.v2_request(|slot| Ok(slot.is_some())).await.is_err());
    let (path, _) = crate::services::turn_orchestrator::v2_queue(&persistence, channel).unwrap();
    let disk: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(
        disk["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["message_id"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        ids
    );
}

#[tokio::test]
async fn whole_queue_writes_keep_a_disk_only_queue() {
    let _root = isolated_runtime_root();
    let provider = ProviderKind::Claude;
    let shared = discord::make_shared_data_for_tests();
    let channel = ChannelId::new(5_951_651);
    let persistence = shared.queue_persistence_context(&provider);
    let (path, namespace) =
        crate::services::turn_orchestrator::v2_queue(&persistence, channel).unwrap();
    let mut owner =
        crate::services::turn_orchestrator::queued_head::v2::Owner::adopt(path.clone(), namespace)
            .unwrap();
    assert!(owner.enqueue_fixture(&original(channel, OFFERED)).unwrap());
    drop(owner);
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
    mailbox
        .v2_admit_ticket(original(channel, QUEUED), "queued".into())
        .await
        .unwrap();
    let drained = discord::mailbox_restart_drain_all(&shared, &provider).await;
    assert!(drained.persistence_errors.is_empty());
    assert_eq!(drained.queued_count, 2);
    let disk: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(
        disk["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["message_id"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [OFFERED, QUEUED]
    );
    assert_eq!(mailbox.snapshot().await.queue_depth(), 2);
}

#[tokio::test]
async fn unreadable_disk_queue_stops_whole_queue_writes() {
    let _root = isolated_runtime_root();
    let shared = discord::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let persistence = shared.queue_persistence_context(&provider);
    for (index, before) in [
        b"[{broken".as_slice(),
        b"[\xff]".as_slice(),
        b"[]".as_slice(),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = ChannelId::new(5_951_661 + index as u64);
        let (path, _) =
            crate::services::turn_orchestrator::v2_queue(&persistence, channel).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, before).unwrap();
        let mailbox = shared.mailbox(channel);
        assert!(
            mailbox
                .v2_ensure_channel(&persistence, channel)
                .await
                .is_err()
        );
        assert!(
            mailbox
                .v2_admit_ticket(original(channel, OFFERED), "offered".into())
                .await
                .is_err()
        );
        let result = mailbox.clear_or_refused(persistence.clone()).await.unwrap();
        assert!(result.persistence.count_unknown || !result.persistence.failed.is_empty());
        assert!(mailbox.snapshot().await.v2_queue.is_none());
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
}

#[tokio::test]
async fn refused_take_keeps_the_pending_catch_up_retry() {
    let _root = isolated_runtime_root();
    let shared = discord::make_shared_data_for_tests();
    let channel = ChannelId::new(5_951_631);
    discord::catch_up::retry_state::arm_catch_up_retry_for_tests(&shared, channel, 1);
    let old = shared.mailbox(channel);
    let stale = old.v2_request(|slot| Ok(slot.is_some()));
    let wrapper = queued_behind_purge(&shared, channel, stale).await;
    assert!(wrapper.await.is_err());
    assert!(shared.catch_up_retry_pending.contains_key(&channel));
}

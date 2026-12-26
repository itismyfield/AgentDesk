use super::*;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, PendingQueueItem, pending_queue_item_to_intervention,
};

fn original(channel: ChannelId, id: u64, marked: bool, bot: bool) -> PendingQueueItem {
    let uploads = vec![
        crate::services::cluster::attachment_transfer::uploads::Upload::from("attachment-a"),
        crate::services::cluster::attachment_transfer::uploads::Upload::from("attachment-b"),
    ];
    serde_json::from_value(serde_json::json!({
        "author_id":42,"author_is_bot":bot,"message_id":id,"channel_id":channel.get(),
        "queued_generation":91,"source_message_ids":[id],
        "source_message_queued_generations":[{"message_id":id,"queued_generation":91,"preserve_on_cancel":marked}],
        "text":"please continue","reply_context":"reply context","has_reply_boundary":true,
        "pending_uploads":uploads,
    })).unwrap()
}

async fn admit(mailbox: &ChannelMailboxHandle, original: PendingQueueItem) {
    let ticket = format!("source-{}", original.message_id);
    mailbox.v2_admit_ticket(original, ticket).await.unwrap();
}

async fn hold_front(mailbox: &ChannelMailboxHandle) {
    mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let front = owner.front().unwrap();
            assert!(owner.grant_front(&front)?);
            assert!(owner.claim_turn(front.1.message_id, &front).is_some());
            owner.hold_front(&front)
        })
        .await
        .unwrap();
}

async fn snapshot(mailbox: &ChannelMailboxHandle) -> Vec<Intervention> {
    mailbox
        .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.clone()))
        .await
        .unwrap()
        .into_iter()
        .map(|item| {
            pending_queue_item_to_intervention(
                item,
                std::time::SystemTime::now(),
                std::time::Instant::now(),
            )
        })
        .collect()
}

async fn mailbox(shared: &SharedData, channel: ChannelId) -> ChannelMailboxHandle {
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_ensure_channel(
            &shared.queue_persistence_context(&ProviderKind::Claude),
            channel,
        )
        .await
        .unwrap();
    mailbox
}

#[tokio::test]
async fn pre_submit_requeue_preserves_context_and_returns_enqueue_outcome() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(3_752_001);
    let message = 3_752_101;
    let mailbox = mailbox(&shared, channel).await;
    let original = original(channel, message, false, false);
    admit(&mailbox, original.clone()).await;
    hold_front(&mailbox).await;
    admit(&mailbox, original).await;
    let queued = snapshot(&mailbox).await;
    assert_eq!(queued.len(), 1);
    let intervention = &queued[0];
    assert_eq!(intervention.author_id, UserId::new(42));
    assert_eq!(intervention.message_id, MessageId::new(message));
    assert_eq!(intervention.queued_generation, 91);
    assert_eq!(intervention.source_message_ids, [MessageId::new(message)]);
    let source_generations: Vec<_> = intervention
        .source_message_queued_generations
        .iter()
        .map(|source| (source.message_id, source.queued_generation))
        .collect();
    assert_eq!(source_generations, [(MessageId::new(message), 91)]);
    assert_eq!(intervention.text, "please continue");
    assert_eq!(intervention.reply_context.as_deref(), Some("reply context"));
    assert!(intervention.has_reply_boundary && !intervention.merge_consecutive);
    assert_eq!(
        intervention.pending_uploads,
        vec![
            crate::services::cluster::attachment_transfer::uploads::Upload::from("attachment-a"),
            crate::services::cluster::attachment_transfer::uploads::Upload::from("attachment-b"),
        ]
    );
}

#[tokio::test]
async fn pre_submit_requeue_of_marked_followup_reconstructs_marked_intervention() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(3_752_003);
    let mailbox = mailbox(&shared, channel).await;
    admit(&mailbox, original(channel, 3_752_103, true, false)).await;
    hold_front(&mailbox).await;
    let queued = snapshot(&mailbox).await;
    assert_eq!(queued.len(), 1);
    assert!(!queued[0].source_message_queued_generations.is_empty());
    assert!(queued[0].preserve_on_cancel());
}

#[tokio::test]
async fn inflight_retry_restores_earlier_message_without_reversing_fifo_4797() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(4_797_001);
    let mailbox = mailbox(&shared, channel).await;
    let first = original(channel, 4_797_101, false, false);
    admit(&mailbox, first.clone()).await;
    hold_front(&mailbox).await;
    admit(&mailbox, original(channel, 4_797_102, false, true)).await;
    admit(&mailbox, first).await;
    let queued = snapshot(&mailbox).await;
    assert_eq!(
        queued
            .iter()
            .map(|item| item.message_id.get())
            .collect::<Vec<_>>(),
        [4_797_101, 4_797_102]
    );
    assert!(!queued[0].author_is_bot && queued[1].author_is_bot);
}

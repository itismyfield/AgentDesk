use super::*;
use crate::services::discord::queue_io::cancel_backstop_test_support as wakes;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};
use std::time::Duration;

fn runtime() -> Arc<SharedData> {
    let mut shared = make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().router_ports.owner_wake =
        |_, channel| wakes::record_owner_wake(channel);
    shared
}

async fn add(shared: &SharedData, channel: ChannelId, ids: &[u64]) -> ChannelMailboxHandle {
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_ensure_channel(
            &shared.queue_persistence_context(&ProviderKind::Claude),
            channel,
        )
        .await
        .unwrap();
    for id in ids {
        let item: PendingQueueItem = serde_json::from_value(serde_json::json!({
            "author_id":7,"message_id":id,"channel_id":channel.get(),
            "source_message_ids":[id],"queued_generation":1,"text":format!("original {id}")
        }))
        .unwrap();
        mailbox
            .v2_admit_ticket(item, format!("ticket-{id}"))
            .await
            .unwrap();
    }
    mailbox
}

async fn front_ids(mailbox: &ChannelMailboxHandle) -> Vec<u64> {
    mailbox
        .v2_request(|slot| {
            Ok(slot
                .as_ref()
                .unwrap()
                .snapshot
                .items
                .iter()
                .map(|item| item.message_id)
                .collect())
        })
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn session_transition_preserves_queued_head_order_until_release() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = runtime();
    let channel = ChannelId::new(4_794_200);
    let mailbox = add(&shared, channel, &[4_794_201, 4_794_202]).await;
    let transition = shared
        .session_transition_locks
        .lock(channel)
        .lock_owned()
        .await;
    let done = wakes::KickoffCompletion::install(channel);
    queue_io::kick_after_transition(
        &shared,
        &ProviderKind::Claude,
        channel,
        channel,
        "transition_release",
    );
    tokio::task::yield_now().await;
    assert_eq!(wakes::owner_wakes(channel), 0);
    assert_eq!(front_ids(&mailbox).await, [4_794_201, 4_794_202]);
    drop(transition);
    #[cfg(unix)]
    crate::test_support::wait::poll_within(
        async || {
            (wakes::owner_wakes(channel) == 1)
                .then_some(())
                .ok_or_else(|| "owner wake missing".into())
        },
        Duration::from_secs(1),
        "transition release",
    )
    .await
    .unwrap();
    done.processed(0, Duration::from_secs(1)).await;
    mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let front = owner.front().unwrap();
            assert_eq!(front.1.message_id, 4_794_201);
            assert!(owner.grant_front(&front)?);
            assert!(owner.claim_turn(front.1.message_id, &front).is_some());
            owner
                .complete_claimed_locally((&front, owner.claim_number()), 0)
                .map_err(String::from)
        })
        .await
        .unwrap();
    assert_eq!(front_ids(&mailbox).await, [4_794_202]);
}

#[tokio::test]
async fn queued_user_message_is_kickable_under_background_turn_and_cancels_token() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = runtime();
    let provider = ProviderKind::Claude;
    for (channel, kind, should_cancel) in [
        (ChannelId::new(3_167_900), ActiveTurnKind::Background, true),
        (
            ChannelId::new(3_167_901),
            ActiveTurnKind::UserOrAgent,
            false,
        ),
    ] {
        let token = Arc::new(CancelToken::new());
        assert!(
            mailbox_ops::mailbox_try_start_turn_kinded(
                &shared,
                channel,
                token.clone(),
                UserId::new(1),
                MessageId::new(1),
                kind
            )
            .await
        );
        let mailbox = add(&shared, channel, &[900]).await;
        queue_dispatch::kickoff::wake_owner(&shared, &provider, channel).await;
        assert_eq!(
            token.cancelled.load(std::sync::atomic::Ordering::Relaxed),
            should_cancel && cfg!(unix)
        );
        assert_eq!(front_ids(&mailbox).await, [900]);
        if should_cancel {
            assert_eq!(wakes::owner_wakes(channel), 0);
            let result = mailbox
                .finish_turn(shared.queue_persistence_context(&provider))
                .await;
            assert!(result.removed_token.is_some() && result.has_pending);
            queue_dispatch::kickoff::wake_owner(&shared, &provider, channel).await;
            assert_eq!(wakes::owner_wakes(channel), usize::from(cfg!(unix)));
        }
    }
}

#[tokio::test]
async fn residual_v1_marker_does_not_create_an_owner_or_wake() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = runtime();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(3_167_902);
    let marker = crate::services::turn_orchestrator::pending_queue_file_path(
        &provider,
        &shared.token_hash,
        channel,
    )
    .unwrap()
    .with_extension("dispatch");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    let raw = b"residual marker";
    std::fs::write(&marker, raw).unwrap();
    queue_dispatch::kickoff::wake_owner(&shared, &provider, channel).await;
    assert!(shared.mailbox_peek(channel).is_none());
    assert_eq!(wakes::owner_wakes(channel), 0);
    assert_eq!(std::fs::read(marker).unwrap(), raw);
}

#[tokio::test]
async fn local_completion_releases_claim_and_unblocks_next_head() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = runtime();
    let channel = ChannelId::new(3_167_903);
    let mailbox = add(&shared, channel, &[902, 903]).await;
    mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let front = owner.front().unwrap();
            assert_eq!(front.1.message_id, 902);
            assert!(owner.grant_front(&front)?);
            assert!(owner.claim_turn(902, &front).is_some());
            owner
                .complete_claimed_locally((&front, owner.claim_number()), 0)
                .map_err(String::from)?;
            assert!(!owner.front_outstanding());
            assert_eq!(owner.front().unwrap().1.message_id, 903);
            Ok(())
        })
        .await
        .unwrap();
    let (path, namespace) = crate::services::turn_orchestrator::v2_queue(
        &shared.queue_persistence_context(&ProviderKind::Claude),
        channel,
    )
    .unwrap();
    mailbox
        .v2_request(|slot| {
            slot.take();
            Ok(())
        })
        .await
        .unwrap();
    mailbox.v2_ensure(path, namespace).await.unwrap();
    assert_eq!(front_ids(&mailbox).await, [903]);
}

#[tokio::test]
async fn stale_success_cleanup_cannot_abandon_same_identity_successor_claim() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = runtime();
    let channel = ChannelId::new(4_797_904);
    let mailbox = add(&shared, channel, &[4_797_905]).await;
    mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let front = owner.front().unwrap();
            assert!(owner.grant_front(&front)?);
            assert!(owner.claim_turn(front.1.message_id, &front).is_some());
            let stale = owner.claim_number();
            owner.hold_front(&front)?;
            assert!(owner.grant_front(&front)?);
            assert!(owner.claim_turn(front.1.message_id, &front).is_some());
            let successor = owner.claim_number();
            assert_ne!(stale, successor);
            assert!(owner.complete_claimed_locally((&front, stale), 0).is_err());
            assert!(owner.owns_claim(&front, successor));
            assert_eq!(owner.snapshot.items.len(), 1);
            owner
                .complete_claimed_locally((&front, successor), 0)
                .map_err(String::from)
        })
        .await
        .unwrap();
    assert!(front_ids(&mailbox).await.is_empty());
}

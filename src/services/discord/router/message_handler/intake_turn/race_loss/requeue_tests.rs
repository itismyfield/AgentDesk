use super::*;
#[cfg(unix)]
use crate::services::discord::router::message_handler::OwnerTurn;

fn user_intervention(id: u64, text: &str) -> Intervention {
    Intervention {
        author_id: UserId::new(id),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: text.to_string(),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

#[tokio::test]
async fn owner_return_preserves_marker_rejects_wrong_lease_and_runs_once() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(8_091_301);
    let handle = shared.mailbox(channel);
    let context = shared.queue_persistence_context(&ProviderKind::Claude);
    handle.v2_ensure_channel(&context, channel).await.unwrap();
    let original = user_intervention(8_091_302, "owner return");
    let input = crate::services::discord::queue_io::input_owner::ingress::original(
        &ProviderKind::Claude,
        channel,
        None,
        &original,
    )
    .unwrap();
    assert!(matches!(
        input.admit(&handle).await,
        crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
    ));
    #[cfg(unix)]
    {
        let (old, old_result) = OwnerTurn::claimed_for_test(&shared, channel).await;
        let previous = old.front().clone();
        let front = previous.clone();
        handle
            .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
            .await
            .unwrap();
        let (current, result) = OwnerTurn::claimed_for_test(&shared, channel).await;
        let granted = current.front().clone();
        old.hold_before_submit("stale_claim").await;
        assert!(old_result.await.unwrap().unwrap_err().proof().no_key());
        assert_eq!(granted.1.message_id, previous.1.message_id);
        assert_eq!(granted.1.queued_generation, previous.1.queued_generation);
        current.complete_locally().await;
        assert_eq!(result.await.unwrap(), Ok(()));
    }
    #[cfg(not(unix))]
    {
        handle
            .v2_request(|slot| {
                let owner = slot.as_mut().unwrap();
                let original = owner.front().unwrap();
                assert!(owner.grant_front(&original)?);
                let old = owner.claim_turn(original.1.message_id, &original).unwrap();
                let old_number = owner.claim_number();
                owner.hold_front(&old)?;
                assert!(owner.grant_front(&original)?);
                let new = owner.claim_turn(original.1.message_id, &original).unwrap();
                let new_number = owner.claim_number();
                assert!(!owner.owns_claim(&old, old_number));
                assert!(owner.owns_claim(&new, new_number));
                assert_eq!(old.1.message_id, new.1.message_id);
                assert_eq!(old.1.queued_generation, new.1.queued_generation);
                assert!(
                    owner
                        .complete_claimed_locally((&old, old_number), 0)
                        .is_err()
                );
                assert!(owner.owns_claim(&new, new_number));
                assert!(
                    owner
                        .complete_claimed_locally((&new, new_number), 0)
                        .is_ok()
                );
                Ok(())
            })
            .await
            .unwrap();
    }
    assert!(
        handle
            .v2_request(|slot| Ok(slot.as_ref().unwrap().front().is_none()))
            .await
            .unwrap()
    );
    shared.mailboxes.remove_fixture_for_test(channel);
}

#[cfg(unix)]
#[tokio::test]
async fn a_race_lost_input_is_queued_once_without_a_placeholder() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(930_700_000_000_201);
    let handle = shared.mailbox(channel);
    let context = shared.queue_persistence_context(&ProviderKind::Claude);
    handle.v2_ensure_channel(&context, channel).await.unwrap();
    let original = user_intervention(channel.get() + 1, "race lost");
    let input = crate::services::discord::queue_io::input_owner::ingress::original(
        &ProviderKind::Claude,
        channel,
        None,
        &original,
    )
    .unwrap();
    assert!(matches!(
        input.admit(&handle).await,
        crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
    ));
    let (owner, result) = OwnerTurn::claimed_for_test(&shared, channel).await;
    owner.hold_before_submit("turn_claim_lost").await;
    assert!(result.await.unwrap().unwrap_err().proof().no_key());
    let items = handle
        .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.clone()))
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].message_id, original.message_id.get());
    assert_eq!(items[0].queued_generation, original.queued_generation);
    assert!(
        shared
            .turn_view_reconciler
            .ops()
            .iter()
            .all(|op| !op.add || op.emoji != '✅')
    );
    shared.mailboxes.remove_fixture_for_test(channel);
}

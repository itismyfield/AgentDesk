use super::*;
#[cfg(unix)]
use crate::services::chat::input::start::provider_dispatch::OwnerTurn;

fn user_intervention(id: u64, text: &str) -> Intervention {
    use crate::services::turn_orchestrator::test_support::queue_input;
    queue_input(
        id,
        id,
        crate::services::chat::runtime_store::process_generation(),
        text,
        Instant::now,
    )
}

#[tokio::test]
async fn clear_after_attachment_take_wins_over_a_deferred_start() {
    use crate::services::chat::{actions::clear_channel_session_state, outbound::channel::turn_io};
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let channel = ChannelId::new(930_700_000_000_203);
    let append = async |file: &'static str| {
        let mut core = shared.core.lock().await;
        core.session_entry(channel)
            .pending_uploads
            .push(file.into());
    };
    append("old").await;
    let mut input = ChannelInput::new(&shared, channel, Vec::new(), false);
    assert!(!input.take().await);
    let http = Arc::new(poise::serenity_prelude::Http::new(""));
    let io = turn_io(&http);
    clear_channel_session_state(io, &shared, &ProviderKind::Claude, channel, "/clear")
        .await
        .unwrap();
    append("new").await;
    input.deferred(&CancelToken::new(), None).await;
    let core = shared.core.lock().await;
    let session = &core.sessions[&channel];
    assert!(session.cleared);
    let expected: PendingUploads = vec!["new".into()];
    assert_eq!(session.pending_uploads, expected);
}

#[tokio::test]
async fn temporary_attachment_failure_restores_only_session_files() {
    use crate::services::cluster::attachment_transfer::uploads::{
        AttachmentMessageIdentity, BundleRef, Upload,
    };
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let channel = ChannelId::new(930_700_000_000_204);
    let attachment = Upload::Bundle(BundleRef {
        bundle_id: uuid::Uuid::new_v4(),
        identity: AttachmentMessageIdentity {
            provider: "claude".into(),
            channel_id: channel.to_string(),
            user_msg_id: "9307502".into(),
        },
        source_count: 1,
    });
    {
        let mut core = shared.core.lock().await;
        let session = core.session_entry(channel);
        session.pending_uploads.push(attachment.clone());
        session.cleared = true;
    }
    let mut input = ChannelInput::new(&shared, channel, vec!["queued".into()], true);
    input.take().await;
    assert!(matches!(
        input.prepare_uploads(None, &CancelToken::new()).await,
        Err(ReadError::Temporary(_))
    ));
    let core = shared.core.lock().await;
    let session = &core.sessions[&channel];
    assert_eq!(session.pending_uploads, [attachment]);
    assert!(session.cleared);
}

#[tokio::test]
async fn owner_return_preserves_marker_rejects_wrong_lease_and_runs_once() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let channel = ChannelId::new(8_091_301);
    let handle = shared.mailbox(channel);
    let context = shared.queue_persistence_context(&ProviderKind::Claude);
    handle.v2_ensure_channel(&context, channel).await.unwrap();
    let original = user_intervention(8_091_302, "owner return");
    let input = crate::services::chat::queue::input_owner::ingress::original(
        &ProviderKind::Claude,
        channel,
        None,
        &original,
    )
    .unwrap();
    assert!(matches!(
        input.admit(&handle).await,
        crate::services::chat::queue::input_owner::admission::Admission::Accepted(_)
    ));
    #[cfg(unix)]
    {
        let (old, old_result) = OwnerTurn::claimed_for_test(&shared, channel).await;
        let previous = old.claim().front().clone();
        let front = previous.clone();
        handle
            .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
            .await
            .unwrap();
        let (current, result) = OwnerTurn::claimed_for_test(&shared, channel).await;
        let granted = current.claim().front().clone();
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
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let channel = ChannelId::new(930_700_000_000_201);
    let handle = shared.mailbox(channel);
    let context = shared.queue_persistence_context(&ProviderKind::Claude);
    handle.v2_ensure_channel(&context, channel).await.unwrap();
    let original = user_intervention(channel.get() + 1, "race lost");
    let input = crate::services::chat::queue::input_owner::ingress::original(
        &ProviderKind::Claude,
        channel,
        None,
        &original,
    )
    .unwrap();
    assert!(matches!(
        input.admit(&handle).await,
        crate::services::chat::queue::input_owner::admission::Admission::Accepted(_)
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

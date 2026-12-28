use super::*;

fn episode(nonce: &str) -> Arc<CancelToken> {
    Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        nonce.to_owned(),
    )))
}

#[tokio::test(flavor = "current_thread")]
async fn a_turn_admitted_while_a_global_stop_lands_never_starts() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel_id = ChannelId::new(5_951_202);
    shared.mailbox(channel_id);
    let mut purge = std::pin::pin!(shared.mailboxes.remove_idle_entry(channel_id));
    assert!(futures::poll!(&mut purge).is_pending());
    let mut start = std::pin::pin!(mailbox_try_start_turn_behind_queue(
        &shared,
        channel_id,
        episode("late"),
        UserId::new(53),
        MessageId::new(303),
        None,
    ));
    assert!(futures::poll!(&mut start).is_pending());

    shared.restart.input_grants.set_stopped(true);
    let (_, started) = tokio::join!(purge, start);

    assert!(!started);
    let after = shared.mailbox(channel_id).snapshot().await;
    assert!(after.cancel_token.is_none());
}

#[tokio::test]
async fn restart_readmits_a_returned_dispatch_but_refuses_a_joined_message() {
    use crate::services::discord::{make_shared_data_for_tests, runtime_store::dispatched};

    let channel = ChannelId::new(5_951_203);
    let returned = MessageId::new(5_951_204);
    let joined = MessageId::new(5_951_205);
    let start = async |shared: &SharedData, message| {
        mailbox_try_start_turn_kinded_with_feedback(
            shared,
            channel,
            Arc::new(CancelToken::new()),
            UserId::new(53),
            message,
            ActiveTurnKind::UserOrAgent,
        )
        .await
    };
    let shared = make_shared_data_for_tests();
    assert!(start(&shared, returned).await);
    dispatched::record_joined(&shared.provider, channel, joined).unwrap();
    let persistence = queue_persistence_context(&shared, &shared.provider, channel);
    shared.mailbox(channel).finish_turn(persistence).await;
    drop(shared);

    let restarted = make_shared_data_for_tests();
    let known = dispatched::read(&restarted.provider, channel);
    assert!(known.contains(&returned.get()) && known.contains(&joined.get()));
    assert!(!start(&restarted, joined).await);
    assert!(start(&restarted, returned).await);
}

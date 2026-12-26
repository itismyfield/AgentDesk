use super::*;

pub(super) async fn absorb_and_claim(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    absorbed: &[MessageId],
    primary: MessageId,
) -> String {
    let mut intervention = queued_intervention(primary, 0);
    intervention.source_message_ids = absorbed.iter().copied().chain([primary]).collect();
    crate::services::discord::catch_up::seed_queue_for_tests(
        shared,
        provider,
        channel_id,
        intervention,
    )
    .await;
    let handle = shared.mailbox(channel_id);
    let front = handle
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            assert!(owner.grant_front(&front)?);
            owner
                .claim_turn(front.1.message_id, &front)
                .ok_or("front claim lost".into())
        })
        .await
        .unwrap();
    let token = Arc::new(crate::services::provider::CancelToken::new());
    let turn_nonce = token.turn_nonce().expect("live claim nonce").to_owned();
    let started = handle
        .try_start_owner_front(
            (token, serenity::UserId::new(HUMAN_ID)),
            front,
            shared.queue_persistence_context(provider),
        )
        .await;
    assert!(started.started);
    assert_eq!(started.absorbed_source_ids, absorbed);
    turn_nonce
}

const ABSORBED: Option<EnqueueRefusalReason> = Some(EnqueueRefusalReason::ClaimedSinceObservation);

async fn t_f1a_undelivered_absorbing_turn_does_not_lose_h_case(with_dispatch_evidence: bool) {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_603_543);
    let (checkpoint, h, x, p) = (id(1, 600), id(2, 200), id(3, 150), id(4, 120));
    fx.seed_checkpoint(channel_id, checkpoint);
    let history = vec![
        own_reply(channel_id, checkpoint),
        human(channel_id, h),
        human(channel_id, x),
        human(channel_id, p),
    ];
    let first = StrictApi::new(&fx.shared)
        .with_history(channel_id, history.clone())
        .with_hooks(h, &[Hook::AbsorbInto(p)])
        .with_hooks(x, &[Hook::Defer, Hook::Defer]);

    fx.sweep(&first).await;

    assert_eq!(first.enqueue_log()[0], (h.get(), false, ABSORBED));
    let held = (Some(checkpoint.get()), Some(checkpoint.get()));
    assert_eq!(fx.surfaces(channel_id), held);
    let retry = fx
        .pending(channel_id)
        .expect("the deferred X keeps a retry");
    assert!(
        retry.checkpoint < h.get(),
        "retry {} passed H {h}",
        retry.checkpoint
    );

    if with_dispatch_evidence {
        let handle = fx.shared.mailbox(channel_id);
        handle
            .v2_arm_head_for_tests("absorbed-delivery")
            .await
            .unwrap();
        handle
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let key = owner.active_attempt()?;
                owner.settle(&key, true, 1)
            })
            .await
            .unwrap();
    }
    discord::mailbox_finish_turn(&fx.shared, &fx.provider, channel_id).await;
    let second = StrictApi::new(&fx.shared).with_history(channel_id, history);
    fx.retry_sweep(&second, channel_id).await;
    let accepted = accepted(&second);
    assert!(
        !accepted.contains(&h.get()) && !accepted.contains(&p.get()),
        "no duplicate original"
    );
    let sources = crate::services::turn_orchestrator::v2_held_sources(
        &fx.provider,
        &fx.shared.token_hash,
        channel_id,
    );
    if with_dispatch_evidence {
        assert!(sources.delivered.contains(&h.get()) && sources.delivered.contains(&p.get()));
    } else {
        assert!(sources.owed.contains(&h.get()) && sources.owed.contains(&p.get()));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn t_f1a_undelivered_absorbing_turn_does_not_lose_h() {
    for with_dispatch_evidence in [false, true] {
        t_f1a_undelivered_absorbing_turn_does_not_lose_h_case(with_dispatch_evidence).await;
    }
}

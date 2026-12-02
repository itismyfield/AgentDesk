//! #6035 — ids a claimed merged head absorbed are held while its turn runs and
//! re-offered once it ends: an absorbing turn is neither evidence nor a leap.

use super::*;

/// A real merge (`absorbed` first, newer `primary` folds it in), then its claim.
/// Returns the claimed episode's turn nonce.
pub(super) async fn absorb_and_claim(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    absorbed: &[MessageId],
    primary: MessageId,
) -> String {
    merge_and_take(shared, provider, channel_id, absorbed, primary).await;
    let token = Arc::new(crate::services::provider::CancelToken::new());
    let turn_nonce = token
        .turn_nonce()
        .expect("a live claim has a nonce")
        .to_owned();
    let owner = serenity::UserId::new(HUMAN_ID);
    let started = discord::mailbox_try_start_turn(shared, channel_id, token, owner, primary);
    assert!(started.await, "the merged head claims the turn");
    turn_nonce
}

/// The merge alone: the head carrying `absorbed` is taken, not yet claimed.
pub(super) async fn merge_and_take(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    absorbed: &[MessageId],
    primary: MessageId,
) {
    for (index, message_id) in absorbed.iter().chain([&primary]).enumerate() {
        let mut intervention = queued_intervention(*message_id, index);
        intervention.merge_consecutive = true;
        let outcome =
            discord::mailbox_enqueue_intervention(shared, provider, channel_id, intervention);
        assert!(super::super::super::catch_up_enqueue_accepted(
            &outcome.await
        ));
    }
    let taken = discord::mailbox_take_next_soft_intervention(shared, provider, channel_id).await;
    let (head, _, _lease) = taken.into_intervention().expect("the merged head is taken");
    let mut sources = absorbed.to_vec();
    sources.push(primary);
    assert_eq!(
        (head.message_id, head.source_message_ids),
        (primary, sources)
    );
}

const ABSORBED: Option<EnqueueRefusalReason> = Some(EnqueueRefusalReason::AbsorbedByActiveTurn);

/// T-F1a: H < X < P. P's claim absorbs H before H's enqueue and X defers; H
/// stays below the retry, and once P ends undelivered the retry recovers H.
async fn t_f1a_undelivered_absorbing_turn_does_not_lose_h_case(with_dispatch_evidence: bool) {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_603_543);
    let _failure = (!with_dispatch_evidence).then(|| {
        crate::services::discord::inject_disposition::dispatched::fail_writes_for_tests(
            &fx.provider,
            channel_id,
        )
    });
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

    discord::mailbox_finish_turn(&fx.shared, &fx.provider, channel_id).await;
    let second = StrictApi::new(&fx.shared).with_history(channel_id, history);
    fx.retry_sweep(&second, channel_id).await;
    if with_dispatch_evidence {
        assert_eq!(
            accepted(&second)
                .into_iter()
                .filter(|id| *id == h.get())
                .collect::<Vec<_>>(),
            Vec::<u64>::new()
        );
    } else {
        assert!(
            accepted(&second).contains(&h.get()),
            "{:?}",
            second.enqueue_log()
        );
    }
    if with_dispatch_evidence {
        assert!(!accepted(&second).contains(&p.get()));
        assert!(
            !completed_turn_ledger::settled_user_msg_ids(&fx.provider, channel_id.get())
                .contains(&h.get())
        );
    }
}

/// Without durable dispatch evidence the original race/recovery expectation remains.
#[tokio::test(flavor = "current_thread")]
async fn t_f1a_undelivered_absorbing_turn_does_not_lose_h() {
    t_f1a_undelivered_absorbing_turn_does_not_lose_h_case(false).await;
}

/// Durable claim evidence prevents replay without proving delivery.
#[tokio::test(flavor = "current_thread")]
async fn t_f1a_undelivered_absorbing_turn_does_not_lose_h_with_dispatch_evidence_is_not_replayed() {
    t_f1a_undelivered_absorbing_turn_does_not_lose_h_case(true).await;
}

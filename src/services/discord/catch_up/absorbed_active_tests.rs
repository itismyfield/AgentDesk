//! #6035 — ids a claimed merged head absorbed are held while its turn runs and
//! re-offered once it ends: an absorbing turn is neither evidence nor a leap.

use super::*;
use crate::services::discord::recovery_known_ids::{
    RecoveryKnownIdArm, recovery_known_arms_and_ids,
};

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

async fn enqueue(
    fx: &Fixture,
    channel_id: ChannelId,
    message_id: MessageId,
) -> MailboxEnqueueOutcome {
    let intervention = queued_intervention(message_id, 9);
    discord::mailbox_enqueue_intervention(&fx.shared, &fx.provider, channel_id, intervention).await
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

/// T-F5 (r8 repro): P's first episode was delivered; its second absorbs H and
/// ends undelivered. The earlier ledger row must not settle H.
async fn t_f5_an_earlier_episode_row_does_not_settle_a_later_absorption_case(
    with_dispatch_evidence: bool,
) {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_603_546);
    let _failure = (!with_dispatch_evidence).then(|| {
        crate::services::discord::inject_disposition::dispatched::fail_writes_for_tests(
            &fx.provider,
            channel_id,
        )
    });
    let (checkpoint, h, p) = (id(1, 600), id(3, 150), id(4, 120));
    fx.seed_checkpoint(channel_id, checkpoint);
    let token = Arc::new(crate::services::provider::CancelToken::new());
    let owner = serenity::UserId::new(HUMAN_ID);
    assert!(discord::mailbox_try_start_turn(&fx.shared, channel_id, token, owner, p).await);
    completed_turn_ledger::append_completed_turn(&fx.provider, channel_id.get(), p.get());
    discord::mailbox_finish_turn(&fx.shared, &fx.provider, channel_id).await;
    absorb_and_claim(&fx.shared, &fx.provider, channel_id, &[h], p).await;
    discord::mailbox_finish_turn(&fx.shared, &fx.provider, channel_id).await;
    let history = vec![
        own_reply(channel_id, checkpoint),
        human(channel_id, h),
        human(channel_id, p),
    ];
    let api = StrictApi::new(&fx.shared).with_history(channel_id, history);

    fx.sweep(&api).await;

    if with_dispatch_evidence {
        assert_eq!(
            accepted(&api)
                .into_iter()
                .filter(|id| *id == h.get())
                .collect::<Vec<_>>(),
            Vec::<u64>::new()
        );
    } else {
        assert!(accepted(&api).contains(&h.get()), "{:?}", api.enqueue_log());
    }
    if with_dispatch_evidence {
        assert!(!accepted(&api).contains(&p.get()));
        assert!(
            !completed_turn_ledger::settled_user_msg_ids(&fx.provider, channel_id.get())
                .contains(&h.get())
        );
    }
}

/// A2: a long absorbing turn plus a repeatedly deferred N exhausts the rearm
/// budget; H is never leapt, and the periodic backstop recovers it afterwards.
async fn a2_exhausted_rearm_budget_leaves_h_to_the_periodic_backstop_case(
    with_dispatch_evidence: bool,
) {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_603_547);
    let _failure = (!with_dispatch_evidence).then(|| {
        crate::services::discord::inject_disposition::dispatched::fail_writes_for_tests(
            &fx.provider,
            channel_id,
        )
    });
    let (checkpoint, h, n, p) = (id(1, 600), id(2, 200), id(3, 150), id(4, 120));
    fx.seed_checkpoint(channel_id, checkpoint);
    absorb_and_claim(&fx.shared, &fx.provider, channel_id, &[h], p).await;
    let history = vec![
        own_reply(channel_id, checkpoint),
        human(channel_id, h),
        human(channel_id, n),
        human(channel_id, p),
    ];
    let defers = [Hook::Defer; 64];
    let api = StrictApi::new(&fx.shared)
        .with_history(channel_id, history.clone())
        .with_hooks(n, &defers);
    fx.sweep(&api).await;
    let mut retries = 0;
    while fx
        .pending(channel_id)
        .is_some_and(|state| !state.is_exhausted_hold())
    {
        retries += 1;
        assert!(
            retries <= 2 * CATCH_UP_RETRY_DEFERRED_REARM_LIMIT,
            "budget never exhausted"
        );
        fx.retry_sweep(&api, channel_id).await;
        let held = (Some(checkpoint.get()), Some(checkpoint.get()));
        assert_eq!(fx.surfaces(channel_id), held, "retry {retries} leapt H");
    }
    assert!(retries > 1, "the long turn outlived several retries");
    let hold = fx.pending(channel_id).expect("exhaustion retains a hold");
    assert!(hold.is_exhausted_hold());
    assert_eq!(hold.checkpoint, checkpoint.get());
    assert!(!collect_catch_up_retry_pending_channels(&fx.shared).contains(&channel_id));
    assert!(
        !accepted(&api).contains(&h.get()),
        "H ran twice during its turn"
    );

    discord::mailbox_finish_turn(&fx.shared, &fx.provider, channel_id).await;
    let backstop = StrictApi::new(&fx.shared).with_history(channel_id, history);
    fx.sweep(&backstop).await;
    assert_phase1_read(&backstop, after(checkpoint), &[h]);
    if with_dispatch_evidence {
        assert_eq!(
            accepted(&backstop)
                .into_iter()
                .filter(|id| *id == h.get())
                .collect::<Vec<_>>(),
            Vec::<u64>::new()
        );
    } else {
        assert!(
            accepted(&backstop).contains(&h.get()),
            "{:?}",
            backstop.enqueue_log()
        );
    }
    if with_dispatch_evidence {
        assert!(!accepted(&backstop).contains(&p.get()));
        assert!(
            !completed_turn_ledger::settled_user_msg_ids(&fx.provider, channel_id.get())
                .contains(&h.get())
        );
    }
}

/// Only the checkpoint reply is on the phase-1 page; `ids` reach phase 2 alone.
pub(super) fn phase2_only(fx: &Fixture, channel_id: ChannelId, ids: &[MessageId]) -> StrictApi {
    let checkpoint = MessageId::new(*fx.shared.last_message_ids.get(&channel_id).unwrap());
    let api = StrictApi::new(&fx.shared)
        .with_history(channel_id, vec![own_reply(channel_id, checkpoint)]);
    ids.iter()
        .fold(api, |api, id| api.arriving_at(1, human(channel_id, *id)))
}

/// An accepted X must not carry the checkpoint past an Open H; once the
/// absorbing turn ends undelivered, the retry re-offers H.
async fn assert_phase2_open_h_is_held_then_reoffered(
    fx: &Fixture,
    channel_id: ChannelId,
    (checkpoint, h): (MessageId, MessageId),
    ids: &[MessageId],
    with_dispatch_evidence: bool,
) {
    let held = (Some(checkpoint.get()), Some(checkpoint.get()));
    assert_eq!(
        fx.surfaces(channel_id),
        held,
        "X carried the checkpoint past H"
    );
    let retry = fx.pending(channel_id).expect("the open H keeps a retry");
    assert!(
        retry.checkpoint < h.get(),
        "retry {} passed H {h}",
        retry.checkpoint
    );

    discord::mailbox_finish_turn(&fx.shared, &fx.provider, channel_id).await;
    let mut history = vec![own_reply(channel_id, checkpoint)];
    history.extend(ids.iter().map(|id| human(channel_id, *id)));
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
        assert!(
            !completed_turn_ledger::settled_user_msg_ids(&fx.provider, channel_id.get())
                .contains(&h.get())
        );
    }
}

async fn phase2_absorbed_refusal_then_accepted_x_does_not_leap_h_case(
    with_dispatch_evidence: bool,
) {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_603_548);
    let _failure = (!with_dispatch_evidence).then(|| {
        crate::services::discord::inject_disposition::dispatched::fail_writes_for_tests(
            &fx.provider,
            channel_id,
        )
    });
    let (checkpoint, h, x, p) = (id(1, 400), id(2, 150), id(3, 130), id(4, 120));
    fx.seed_checkpoint(channel_id, checkpoint);
    let api = phase2_only(&fx, channel_id, &[h, x, p]).with_hooks(h, &[Hook::AbsorbInto(p)]);

    fx.sweep(&api).await;

    assert_eq!(
        api.enqueue_log()[..2],
        [(h.get(), false, ABSORBED), (x.get(), true, None)]
    );
    assert_phase2_open_h_is_held_then_reoffered(
        &fx,
        channel_id,
        (checkpoint, h),
        &[h, x, p],
        with_dispatch_evidence,
    )
    .await;
}

/// The membership-skip variant: P's merged head already absorbed H.
async fn phase2_absorbed_membership_then_accepted_x_does_not_leap_h_case(
    with_dispatch_evidence: bool,
) {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_603_549);
    let _failure = (!with_dispatch_evidence).then(|| {
        crate::services::discord::inject_disposition::dispatched::fail_writes_for_tests(
            &fx.provider,
            channel_id,
        )
    });
    let (checkpoint, h, x, p) = (id(1, 400), id(2, 150), id(3, 130), id(4, 120));
    fx.seed_checkpoint(channel_id, checkpoint);
    absorb_and_claim(&fx.shared, &fx.provider, channel_id, &[h], p).await;
    let api = phase2_only(&fx, channel_id, &[h, x, p]);

    fx.sweep(&api).await;

    assert_eq!(api.enqueue_log()[0], (x.get(), true, None));
    assert_phase2_open_h_is_held_then_reoffered(
        &fx,
        channel_id,
        (checkpoint, h),
        &[h, x, p],
        with_dispatch_evidence,
    )
    .await;
}

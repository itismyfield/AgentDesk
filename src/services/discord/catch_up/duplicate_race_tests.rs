//! Phase-2 duplicate commits raced in after the scan snapshot; the snapshot
//! membership path is covered in `classification_order_tests`.

use super::*;

/// Only the checkpoint reply is on the phase-1 page; `ids` reach phase 2 alone.
fn phase2_only(fx: &Fixture, channel_id: ChannelId, ids: &[MessageId]) -> StrictApi {
    let checkpoint = MessageId::new(*fx.shared.last_message_ids.get(&channel_id).unwrap());
    let api = StrictApi::new(&fx.shared)
        .with_history(channel_id, vec![own_reply(channel_id, checkpoint)]);
    ids.iter()
        .fold(api, |api, id| api.arriving_at(1, human(channel_id, *id)))
}

/// Phase 1 reads nothing past B; `m` and `n` reach the phase-2 page alone.
fn assert_phase2_page(api: &StrictApi, b: MessageId, page: &[MessageId]) {
    let reads: Vec<_> = (api.fetch_log().into_iter())
        .map(|(_, request, returned)| (request, returned))
        .collect();
    let page = page.iter().map(|id| id.get()).collect();
    let phase2 = (CatchUpFetchRequest::new(20), page);
    assert_eq!(reads, [(after(b), Vec::new()), phase2]);
}

/// T14: M is queued after the phase-2 snapshot, so the real enqueue refuses it
/// as `SourceIdAlreadyQueued`; N's defer must retry from B itself, not M − 1.
#[tokio::test(flavor = "current_thread")]
async fn t14_phase2_queued_race_refusal_keeps_the_retry_at_b() {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_605_114);
    let (b, m, n) = (id(1, 400), id(2, 150), id(3, 130));
    fx.seed_checkpoint(channel_id, b);
    let api = phase2_only(&fx, channel_id, &[m, n])
        .with_hooks(m, &[Hook::PreQueue])
        .with_hooks(n, &[Hook::Defer]);

    fx.sweep(&api).await;

    assert_phase2_page(&api, b, &[n, m, b]);
    let queued = (
        m.get(),
        false,
        Some(EnqueueRefusalReason::SourceIdAlreadyQueued),
    );
    let deferred = (n.get(), false, Some(EnqueueRefusalReason::ActorUnreachable));
    assert_eq!(api.enqueue_log(), [queued, deferred]);
    assert_eq!(fx.surfaces(channel_id), (Some(b.get()), Some(b.get())));
    let retry = fx.pending(channel_id).expect("the deferred N arms a retry");
    assert_eq!(retry.checkpoint, b.get(), "retry must stay at B (M = {m})");
}

#[tokio::test(flavor = "current_thread")]
async fn an_unanswered_input_both_scans_can_read_is_enqueued_once() {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_605_115);
    let (b, m) = (id(1, 400), id(2, 150));
    fx.seed_checkpoint(channel_id, b);
    let missed_by_phase1 = phase2_only(&fx, channel_id, &[m]);
    fx.sweep(&missed_by_phase1).await;
    let seen_by_both = StrictApi::new(&fx.shared).with_history(
        channel_id,
        vec![own_reply(channel_id, b), human(channel_id, m)],
    );
    fx.sweep(&seen_by_both).await;

    assert_eq!(accepted(&missed_by_phase1), [m.get()]);
    assert!(accepted(&seen_by_both).is_empty());
    let snapshot = discord::mailbox_snapshot(&fx.shared, channel_id).await;
    let queued: Vec<_> = (snapshot.intervention_queue.iter())
        .map(|item| item.message_id)
        .collect();
    assert_eq!(queued, [m]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_phase2_retry_does_not_reread_input_live_intake_already_passed() {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_605_116);
    let (b, mention, handled, deferred) = (id(1, 400), id(2, 250), id(3, 200), id(4, 100));
    (fx.shared.last_message_ids).insert(channel_id, handled.get());
    (fx.shared.catch_up_retry_pending).insert(channel_id, new_retry_state(handled.get()));
    let to_someone_else =
        discord_message(channel_id, mention, HUMAN_ID, false, "<@999999> your turn");
    let api = StrictApi::new(&fx.shared)
        .with_history(
            channel_id,
            vec![
                own_reply(channel_id, b),
                to_someone_else,
                human(channel_id, handled),
            ],
        )
        .arriving_at(1, human(channel_id, deferred))
        .with_hooks(deferred, &[Hook::Defer]);

    fx.retry_sweep(&api, channel_id).await;
    assert!(accepted(&api).is_empty());
    fx.retry_sweep(&api, channel_id).await;

    assert_eq!(accepted(&api), [deferred.get()]);
}

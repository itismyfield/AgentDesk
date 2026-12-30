use super::*;

#[tokio::test(flavor = "current_thread")]
async fn t14_queued_race_refusal_keeps_the_retry_at_b() {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_605_114);
    let (b, m, n) = (id(1, 400), id(2, 150), id(3, 130));
    fx.seed_checkpoint(channel_id, b);
    let api = StrictApi::new(&fx.shared)
        .with_history(channel_id, vec![human(channel_id, m), human(channel_id, n)])
        .with_hooks(m, &[Hook::PreQueue])
        .with_hooks(n, &[Hook::Defer]);

    fx.sweep(&api).await;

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
async fn a_message_after_an_empty_read_is_recovered_once_on_the_next_sweep() {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_605_115);
    let (b, m) = (id(1, 400), id(2, 150));
    fx.seed_checkpoint(channel_id, b);
    let api = StrictApi::new(&fx.shared)
        .arriving_at(1, human(channel_id, m))
        .arriving_at(1, own_reply(channel_id, id(3, 120)));
    fx.sweep(&api).await;
    assert_eq!(api.fetch_log(), [(channel_id, after(b), Vec::new())]);
    assert!(accepted(&api).is_empty());
    fx.sweep(&api).await;
    fx.sweep(&api).await;
    assert_eq!(accepted(&api), [m.get()]);
    let snapshot =
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&fx.shared, channel_id)
            .await;
    let queued: Vec<_> = (snapshot.iter()).map(|item| item.message_id).collect();
    assert_eq!(queued, [m]);
}

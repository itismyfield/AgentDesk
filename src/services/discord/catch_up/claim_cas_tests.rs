use super::absorbed_active_tests::absorb_and_claim;
use super::*;
use crate::services::turn_orchestrator::registry_purge::MailboxPurgeOutcome;

const CLAIMED: Option<EnqueueRefusalReason> = Some(EnqueueRefusalReason::ClaimedSinceObservation);

pub(super) async fn absorb_and_end(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    absorbed: MessageId,
    primary: MessageId,
) {
    absorb_and_claim(shared, provider, channel_id, &[absorbed], primary).await;
    discord::mailbox_finish_turn(shared, provider, channel_id).await;
}

async fn queued_ids(fx: &Fixture, channel_id: ChannelId) -> Vec<MessageId> {
    let snapshot =
        crate::services::discord::catch_up::queued_items_for_tests(&fx.shared, channel_id).await;
    let queue = snapshot.iter();
    queue
        .flat_map(|entry| entry.source_message_ids.iter().copied())
        .collect()
}

fn race_history(
    channel_id: ChannelId,
    ids: (MessageId, MessageId, MessageId),
) -> Vec<serenity::Message> {
    let (checkpoint, h, p) = ids;
    vec![
        own_reply(channel_id, checkpoint),
        human(channel_id, h),
        human(channel_id, p),
    ]
}

async fn assert_refused_then_reclassified(
    fx: &Fixture,
    api: &StrictApi,
    (channel_id, h, p): (ChannelId, MessageId, MessageId),
    rerun: &[MessageId],
) {
    assert!(
        api.enqueue_log()
            .iter()
            .any(|record| record.0 == h.get() && !record.1 && record.2 == CLAIMED)
    );
    assert_eq!(queued_ids(fx, channel_id).await, rerun);
    let history = race_history(channel_id, (id(1, 600), h, p));
    let retry = StrictApi::new(&fx.shared).with_history(channel_id, history);
    fx.retry_sweep(&retry, channel_id).await;
    assert_eq!(accepted(&retry), Vec::<u64>::new(), "offered twice");
}

#[tokio::test(flavor = "current_thread")]
async fn t_f2b_undelivered_race_is_recovered_from_a_fresh_snapshot() {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_603_562);
    let ids @ (checkpoint, h, p) = (id(1, 600), id(2, 200), id(3, 120));
    fx.seed_checkpoint(channel_id, checkpoint);
    let api = StrictApi::new(&fx.shared)
        .with_history(channel_id, race_history(channel_id, ids))
        .with_hooks(h, &[Hook::AbsorbAndEnd(p)]);

    fx.sweep(&api).await;

    assert_refused_then_reclassified(&fx, &api, (channel_id, h, p), &[h, p]).await;
}

async fn purge(shared: &Arc<SharedData>, channel_id: ChannelId) {
    let outcome = shared.mailboxes.remove_idle_entry(channel_id).await;
    assert!(
        matches!(outcome, MailboxPurgeOutcome::Removed),
        "{outcome:?}"
    );
}

async fn observed(fx: &Fixture, channel_id: ChannelId) -> ClaimObservation {
    discord::mailbox_snapshot(&fx.shared, channel_id)
        .await
        .claim_observation
}

async fn enqueue_seen(
    fx: &Fixture,
    channel_id: ChannelId,
    message_id: MessageId,
    seen: ClaimObservation,
) -> Option<EnqueueRefusalReason> {
    let intervention = queued_intervention(message_id, 7);
    let outcome = observed_enqueue(
        &fx.shared,
        &fx.provider,
        channel_id,
        intervention,
        Some(seen),
    );
    let outcome = outcome.await;
    assert_eq!(outcome.enqueued, outcome.refusal_reason.is_none());
    outcome.refusal_reason
}

#[tokio::test(flavor = "current_thread")]
async fn no_actor_observation_refuses_across_a_purge() {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_603_564);
    #[cfg(unix)]
    let _ready = crate::services::discord::catch_up::ready_for_recovery_tests(channel_id);
    let (p, x) = (id(3, 120), id(4, 100));
    let seen = observed(&fx, channel_id).await;
    assert!(
        discord::mailbox_try_start_turn(
            &fx.shared,
            channel_id,
            Arc::new(crate::services::provider::CancelToken::new()),
            serenity::UserId::new(HUMAN_ID),
            p
        )
        .await
    );
    discord::mailbox_finish_turn(&fx.shared, &fx.provider, channel_id).await;
    purge(&fx.shared, channel_id).await;
    #[cfg(not(unix))]
    open_recovery_queue(&fx.shared, &fx.provider, channel_id).await;

    assert_eq!(enqueue_seen(&fx, channel_id, x, seen).await, CLAIMED);
    let fresh = observed(&fx, channel_id).await;
    assert_eq!(enqueue_seen(&fx, channel_id, x, fresh).await, None);
}

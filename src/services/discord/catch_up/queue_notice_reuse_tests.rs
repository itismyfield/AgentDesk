//! A recovered message that already has this bot's queue-hold notice reply in the channel, which a
//! node on the same bot account may have posted, gets no second notice; any other recovery does.
use super::*;
use crate::services::discord::queue_io::input_admission::AdmissionTicket;
use crate::services::discord::queue_io::input_owner::ingress::{
    self as input_ingress, Hold, Original,
};

fn notice(channel_id: ChannelId, message_id: MessageId, to: MessageId) -> serenity::Message {
    let text = Hold::RestartRecovery.notice();
    let mut notice = discord_message(channel_id, message_id, CURRENT_BOT_ID, true, &text);
    notice.message_reference = Some(serenity::MessageReference::from((channel_id, to)));
    notice
}

async fn sweep(
    channel_id: ChannelId,
    checkpoint: MessageId,
    seen: Vec<serenity::Message>,
    claimed: bool,
) -> (Vec<EnqueueRecord>, Vec<u64>) {
    let fx = Fixture::new().await;
    let generation = crate::services::discord::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "7").unwrap();
    fx.seed_checkpoint(channel_id, checkpoint);
    let path = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude")
        .join(&fx.shared.token_hash)
        .join(format!("{channel_id}.json"));
    let handle = fx.shared.mailbox(channel_id);
    handle
        .v2_adopt(path, fx.shared.token_hash.clone())
        .await
        .unwrap();
    let restart = &fx.shared.restart.reconcile_done;
    restart.store(false, std::sync::atomic::Ordering::SeqCst);
    let rest = crate::services::discord::shared_state::test_rest::recording_mock;
    let (log, _rest) = rest(7_800_100, channel_id.get()).await;
    let history = std::iter::once(own_reply(channel_id, checkpoint)).chain(seen);
    let api = StrictApi::new(&fx.shared).with_history(channel_id, history.collect());
    fx.sweep(&api).await;
    let posts = || {
        log.lock()
            .unwrap()
            .iter()
            .filter(|(method, _)| method == "POST")
            .count()
    };
    assert_eq!(posts(), 0, "recovery admission does not publish a notice");
    let (ticket, item) = handle
        .v2_request(|slot| {
            slot.as_ref()
                .and_then(|owner| owner.front())
                .ok_or_else(|| "no recovered original".into())
        })
        .await
        .unwrap();
    assert_eq!(item.notice_claimed_for_test(), Some(claimed));
    let original = Original::with_ticket(item, AdmissionTicket::stored(&ticket.unwrap()));
    let held = || {
        input_ingress::held(
            &fx.shared,
            &handle,
            channel_id,
            &original,
            Hold::RestartRecovery,
        )
    };
    assert_eq!(held().await, !claimed);
    assert!(
        !held().await,
        "the same original never sends a second notice"
    );
    assert_eq!(posts(), usize::from(!claimed));
    let phase1 = api.fetch_log()[0].2.clone();
    (api.enqueue_log(), phase1)
}

#[tokio::test(flavor = "current_thread")]
async fn phase_one_recovery_reuses_this_bots_notice_reply_to_the_message() {
    let channel_id = ChannelId::new(7_800_101);
    let (checkpoint, q, posted) = (id(1, 400), id(2, 120), id(3, 100));
    let seen = vec![human(channel_id, q), notice(channel_id, posted, q)];
    let (enqueued, phase1) = sweep(channel_id, checkpoint, seen, true).await;
    assert_eq!(phase1, [posted.get(), q.get()], "phase 1 read both");
    assert_eq!(
        enqueued,
        [(q.get(), true, None)],
        "phase 1 recovers it once"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_notice_reply_to_another_message_does_not_silence_the_recovered_one() {
    let channel_id = ChannelId::new(7_800_103);
    let (checkpoint, q, posted) = (id(1, 400), id(2, 120), id(3, 100));
    let seen = vec![human(channel_id, q), notice(channel_id, posted, checkpoint)];
    let (enqueued, _) = sweep(channel_id, checkpoint, seen, false).await;
    assert_eq!(enqueued, [(q.get(), true, None)]);
}

#[tokio::test(flavor = "current_thread")]
async fn boot_checkpoint_holds_live_input_before_the_scan_and_recovers_older_input_first() {
    use discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests;
    let fx = Fixture::new().await;
    let channel = ChannelId::new(7_800_105);
    let legacy = ChannelId::new(channel.get() + 2);
    let (checkpoint, missed, live) = (id(1, 400), id(2, 120), id(3, 10));
    let (old, new) = (id(4, 125), id(5, 15));
    let generation = discord::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "7").unwrap();
    fx.seed_checkpoint(channel, checkpoint);
    fx.seed_checkpoint(legacy, checkpoint);
    let path = discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude")
        .join(&fx.shared.token_hash)
        .join(format!("{channel}.json"));
    let handle = fx.shared.mailbox(channel);
    handle
        .v2_adopt(path, fx.shared.token_hash.clone())
        .await
        .unwrap();
    let previous = set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
    let shared = fx.shared.clone();
    shared
        .restart
        .reconcile_done
        .store(false, Ordering::Release);
    let api = StrictApi::new(&shared)
        .with_history(
            channel,
            vec![own_reply(channel, checkpoint), human(channel, missed)],
        )
        .with_history(
            legacy,
            vec![own_reply(legacy, checkpoint), human(legacy, old)],
        );
    *api.before_scan.lock().unwrap() = Some(Box::pin(async move {
        assert!(!shared.catch_up_scan_in_progress.contains_key(&channel));
        assert!(input_ingress::restart_held(&shared, channel));
        assert!(!input_ingress::restart_held(
            &shared,
            ChannelId::new(channel.get() + 1)
        ));
        let request = live_request(channel, live, None);
        let held = input_ingress::intake(
            &shared,
            &ProviderKind::Claude,
            &request,
            Vec::new(),
            input_ingress::IntakeSource::Live,
        )
        .await;
        assert_eq!(held, Some(Intake::Accepted));
        assert!(input_ingress::restart_held(&shared, legacy));
        queue(&shared, &ProviderKind::Claude, legacy, new).await;
    }));
    let mut deps = CatchUpDeps::new(&api, &fx.shared, &fx.provider);
    deps.boot = Some(super::super::runtime_bootstrap::register_candidates);
    run_catch_up_sweep(deps).await;
    let state = snapshot(&fx, channel).await;
    set_owner_wake_for_tests(channel, previous);
    assert!(!fx.shared.restart.reconcile_done.load(Ordering::Acquire));
    assert!(!fx.shared.channel_restart_recovery_pending(channel));
    assert_eq!(state["items"].as_array().unwrap().len(), 2);
    assert_eq!(state["items"][0]["message_id"], missed.get());
    assert_eq!(state["items"][1]["message_id"], live.get());
    let queued = discord::mailbox_snapshot(&fx.shared, legacy)
        .await
        .intervention_queue;
    assert_eq!(
        queued
            .iter()
            .map(|item| item.message_id)
            .collect::<Vec<_>>(),
        [old, new]
    );
}

//! A merged head's durable alias settles its absorbed ids only when that same
//! episode (primary, turn nonce) is on the completed-turn ledger.

use super::absorbed_active_tests::absorb_and_claim;
use super::*;

fn history(channel_id: ChannelId, ids: [MessageId; 3]) -> Vec<serenity::Message> {
    let [checkpoint, h, p] = ids;
    vec![
        own_reply(channel_id, checkpoint),
        human(channel_id, h),
        human(channel_id, p),
    ]
}

/// A process restarted at `checkpoint` over the same runtime root.
async fn restarted(channel_id: ChannelId, checkpoint: MessageId) -> Arc<SharedData> {
    let shared = discord::make_shared_data_for_tests();
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allow_all_users = true;
    }
    shared.last_message_ids.insert(channel_id, checkpoint.get());
    shared
}

fn append_episode(fx: &Fixture, channel_id: ChannelId, primary: MessageId, nonce: &str) {
    let (provider, channel) = (&fx.provider, channel_id.get());
    completed_turn_ledger::append_completed_episode(provider, channel, primary.get(), Some(nonce));
}

/// P's episode absorbed H and was delivered, so the next scan settles H with no
/// enqueue and advances; a restart agrees only while the ledger survives.
async fn assert_restart_after_delivered_episode(
    channel_id: ChannelId,
    ledger_kept: bool,
    with_dispatch_evidence: bool,
) {
    let fx = Fixture::new().await;
    // Isolate delivery-ledger evidence; missing dispatch proof must still rescan.
    let _failure = (!with_dispatch_evidence).then(|| {
        crate::services::discord::inject_disposition::dispatched::fail_writes_for_tests(
            &fx.provider,
            channel_id,
        )
    });
    let (checkpoint, h, p) = (id(1, 600), id(2, 150), id(3, 120));
    fx.seed_checkpoint(channel_id, checkpoint);
    let nonce = absorb_and_claim(&fx.shared, &fx.provider, channel_id, &[h], p).await;
    let ledger = completed_turn_ledger::read_ledger(&fx.provider, channel_id.get());
    let aliased = ledger.map(|ledger| ledger.absorbed_by_episode(p.get(), &nonce));
    assert_eq!(
        aliased,
        Some(vec![h.get()]),
        "alias landed before the claim returned"
    );
    append_episode(&fx, channel_id, p, &nonce);
    discord::mailbox_finish_turn(&fx.shared, &fx.provider, channel_id).await;
    let history = history(channel_id, [checkpoint, h, p]);

    let api = StrictApi::new(&fx.shared).with_history(channel_id, history.clone());
    fx.sweep(&api).await;
    assert_eq!(api.enqueue_log(), Vec::<EnqueueRecord>::new());
    assert_eq!(fx.surfaces(channel_id), (Some(p.get()), Some(p.get())));
    assert_eq!(fx.pending(channel_id), None);

    // A crash before the advance persisted: the restart rescans H and P.
    fx.seed_checkpoint(channel_id, checkpoint);
    if !ledger_kept {
        let path = completed_turn_ledger::ledger_path(&fx.provider, channel_id.get());
        std::fs::remove_file(path.expect("ledger path")).expect("remove ledger");
    }
    let shared = restarted(channel_id, checkpoint).await;
    let api = StrictApi::new(&shared).with_history(channel_id, history);
    run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &fx.provider)).await;
    assert_phase1_read(&api, after(checkpoint), &[h, p]);
    if !ledger_kept && with_dispatch_evidence {
        assert_eq!(accepted(&api), Vec::<u64>::new());
        assert!(
            completed_turn_ledger::settled_user_msg_ids(&fx.provider, channel_id.get()).is_empty()
        );
        return;
    }
    if !ledger_kept {
        // Negative control: without the ledger evidence both ids are recovered.
        let recovered = accepted(&api);
        let both = recovered.contains(&h.get()) && recovered.contains(&p.get());
        assert!(both, "{:?}", api.enqueue_log());
        return;
    }
    assert_eq!(
        api.enqueue_log(),
        Vec::<EnqueueRecord>::new(),
        "restart re-runs nothing"
    );
    let memory = shared.last_message_ids.get(&channel_id).map(|id| *id);
    assert_eq!(memory, Some(p.get()));
}

#[tokio::test(flavor = "current_thread")]
async fn t_s1_a_delivered_episode_settles_what_it_absorbed() {
    assert_restart_after_delivered_episode(ChannelId::new(4_603_552), true, false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn t_s1_a_restart_without_the_ledger_recovers_h_and_p() {
    assert_restart_after_delivered_episode(ChannelId::new(4_603_560), false, false).await;
}

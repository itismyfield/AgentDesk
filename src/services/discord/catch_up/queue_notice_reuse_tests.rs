use super::*;
use crate::services::discord::queue_io::input_owner::ingress;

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
        assert!(ingress::restart_held(&shared, channel));
        assert!(!ingress::restart_held(
            &shared,
            ChannelId::new(channel.get() + 1)
        ));
        let request = live_request(channel, live, None);
        let held = ingress::intake(
            &shared,
            &ProviderKind::Claude,
            &request,
            Vec::new(),
            ingress::IntakeSource::Live,
        )
        .await;
        assert_eq!(held, Some(Intake::Accepted));
        assert!(ingress::restart_held(&shared, legacy));
        queue(&shared, &ProviderKind::Claude, legacy, new).await;
    }));
    let mut deps = CatchUpDeps::new(&api, &fx.shared, &fx.provider);
    deps.boot = Some(discord::runtime_bootstrap::register_candidates);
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

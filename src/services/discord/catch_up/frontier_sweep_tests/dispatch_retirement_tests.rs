use super::*;
use crate::db::turns::{
    TerminalOutcome, TurnReceipt, discord_delivery_origin, discord_turn_id, record_turn_receipt,
};
use crate::services::discord::catch_up::scan_progress::{self as progress, Origin};

#[tokio::test(flavor = "current_thread")]
async fn shared_delivery_receipts_preserve_catch_up_frontiers_pg() {
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "catch_up_shared_delivery",
        "cross-node catch-up delivery",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let connection_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(500))
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    for phase2 in [false, true] {
        let mut fx = Fixture::new().await;
        fx.shared = discord::make_shared_data_for_tests_with_storage(Some(connection_pool.clone()));
        {
            let mut settings = fx.shared.settings.write().await;
            settings.owner_user_id = Some(OWNER_ID);
            settings.allow_all_users = true;
        }
        let channel = ChannelId::new(8_518_041 + u64::from(phase2));
        let checkpoint = id(1, 800);
        let completed = id(2, 700);
        let unproven = id(3, 60);
        let merged = id(4, 25);
        let mut receipt = TurnReceipt {
            turn_id: &discord_turn_id(channel.get(), completed.get()),
            channel_id: &channel.to_string(),
            agent_id: None,
            provider: fx.provider.as_str(),
            session_key: None,
            started_at: None,
            consumed_origin_ids: &[],
            outcome: TerminalOutcome::Cancelled,
            confirmed_at: chrono::Utc::now(),
        };
        record_turn_receipt(&pool, &receipt).await.unwrap();
        let delivery =
            [completed, merged].map(|id| discord_delivery_origin(channel.get(), id.get()));
        receipt.consumed_origin_ids = &delivery;
        receipt.outcome = TerminalOutcome::Completed;
        record_turn_receipt(&pool, &receipt).await.unwrap();
        let unproven_turn = discord_turn_id(channel.get(), unproven.get());
        receipt.turn_id = &unproven_turn;
        receipt.consumed_origin_ids = &[];
        record_turn_receipt(&pool, &receipt).await.unwrap();

        let visible_from = usize::from(phase2);
        fx.seed_checkpoint(channel, checkpoint);
        let mut api =
            StrictApi::new(&fx.shared).with_history(channel, vec![own_reply(channel, checkpoint)]);
        for message in [completed, unproven, merged] {
            api = api.arriving_at(visible_from, human(channel, message));
        }
        fx.sweep(&api).await;
        let fetches = api.fetch_log();
        assert!(fetches[visible_from].2.contains(&merged.get()));
        assert!(!phase2 || !fetches[0].2.contains(&merged.get()));
        assert_eq!(api.enqueue_log(), [(unproven.get(), true, None)]);
        assert_eq!(
            fx.surfaces(channel),
            (Some(merged.get()), Some(merged.get()))
        );

        // Exhaust the scan's connection pool while keeping the same mailbox and retry state.
        let held_connection = connection_pool.acquire().await.unwrap();
        let late = id(5, 10);
        let clock = Later(Duration::from_secs(if phase2 { 390 } else { 0 }));
        let api = StrictApi::new(&fx.shared)
            .with_history(channel, vec![own_reply(channel, checkpoint)])
            .arriving_at(visible_from, human(channel, late));
        let deps = CatchUpDeps::new(&api, &fx.shared, &fx.provider).with_clock(&clock);
        run_catch_up_sweep(deps).await;
        assert!(api.enqueue_log().is_empty());
        assert_eq!(
            fx.surfaces(channel),
            (Some(merged.get()), Some(merged.get()))
        );
        let retry = fx
            .pending(channel)
            .expect("unread delivery evidence must arm a retry");
        assert_eq!(
            retry.checkpoint,
            if phase2 { late.get() - 1 } else { merged.get() }
        );
        drop(held_connection);

        let api = StrictApi::new(&fx.shared).with_history(
            channel,
            vec![own_reply(channel, checkpoint), human(channel, late)],
        );
        let pending = HashSet::from([channel]);
        let deps = CatchUpDeps::new(&api, &fx.shared, &fx.provider).with_clock(&clock);
        run_catch_up_sweep(deps.with_pending_retry_channels(&pending)).await;
        assert_eq!(api.enqueue_log(), [(late.get(), true, None)]);
        assert!(fx.pending(channel).is_none());
    }
    connection_pool.close().await;
    pool.close().await;
    db.drop().await;
}

struct Later(Duration);

impl super::super::super::clock::CatchUpClock for Later {
    fn sample(&self) -> (chrono::DateTime<chrono::Utc>, Instant) {
        (chrono::Utc::now() + self.0, Instant::now() + self.0)
    }
}

#[tokio::test(flavor = "current_thread")]
async fn i7441a2_failed_dispatch_is_retired_without_settlement_pg() {
    let case = "provider_error_or_empty";
    let mut fx = Fixture::new().await;
    let db =
        crate::dispatch::test_support::DispatchPostgresTestDb::create("dispatch_retirement", case)
            .await;
    let pool = db.connect_and_migrate().await;
    fx.shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    {
        let mut settings = fx.shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allow_all_users = true;
    }
    for (index, (first_boot, age)) in [(false, 30), (true, 30), (false, 400), (true, 400)]
        .into_iter()
        .enumerate()
    {
        let channel = ChannelId::new(7_441_300 + index as u64);
        let message = id(2, age);
        let checkpoint = checkpoint_path(fx.root.path(), &fx.provider, channel);
        std::fs::create_dir_all(checkpoint.parent().unwrap()).unwrap();
        std::fs::write(&checkpoint, message.get().to_string()).unwrap();
        fx.shared.last_message_ids.insert(channel, message.get());
        assert!(!progress::has_file(&fx.provider, channel));
        if !first_boot {
            progress::advance(
                &fx.provider,
                channel,
                message.get() - 1,
                Origin::ObservedFrontier,
            );
        }
        assert!(
            discord::mailbox_try_start_turn(
                &fx.shared,
                channel,
                Arc::new(discord::CancelToken::new()),
                serenity::UserId::new(HUMAN_ID),
                message
            )
            .await
        );
        let persistence = discord::queue_persistence_context(&fx.shared, &fx.provider, channel);
        fx.shared.mailbox(channel).finish_turn(persistence).await;
        let api = StrictApi::new(&fx.shared).with_history(channel, vec![human(channel, message)]);
        fx.sweep(&api).await;
        assert!(
            accepted(&api).is_empty(),
            "case={case} first_boot={first_boot} age={age}"
        );
        assert!(
            completed_turn_ledger::settled_user_msg_ids(&fx.provider, channel.get()).is_empty(),
            "dispatch cannot prove a delivered body"
        );
        assert!(progress::read(&fx.provider, channel).is_some_and(|after| after >= message.get()));
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM relay_dead_letter")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "ended inputs must not become TooOld losses");
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn i7441a2_failed_or_corrupt_dispatch_proof_rescans() {
    use crate::services::discord::inject_disposition::dispatched;
    let fx = Fixture::new().await;
    for corrupt in [false, true] {
        let channel = ChannelId::new(if corrupt { 7_441_322 } else { 7_441_321 });
        let (before, message) = (id(1, 700), id(2, 30));
        fx.seed_checkpoint(channel, before);
        fx.shared.last_message_ids.insert(channel, message.get());
        let failure = (!corrupt).then(|| dispatched::fail_writes_for_tests(&fx.provider, channel));
        assert!(
            discord::mailbox_try_start_turn(
                &fx.shared,
                channel,
                Arc::new(discord::CancelToken::new()),
                serenity::UserId::new(HUMAN_ID),
                message
            )
            .await
        );
        discord::mailbox_finish_turn(&fx.shared, &fx.provider, channel).await;
        drop(failure);
        if corrupt {
            let path = discord::runtime_store::last_message_root()
                .unwrap()
                .join(fx.provider.as_str())
                .join("dispatched_inputs.json");
            std::fs::write(path, b"torn{").unwrap();
        }
        assert!(dispatched::read(&fx.provider, channel).is_empty());
        let api = StrictApi::new(&fx.shared).with_history(channel, vec![human(channel, message)]);
        fx.sweep(&api).await;
        assert_eq!(accepted(&api), vec![message.get()]);
        assert!(
            completed_turn_ledger::settled_user_msg_ids(&fx.provider, channel.get()).is_empty()
        );
    }
}

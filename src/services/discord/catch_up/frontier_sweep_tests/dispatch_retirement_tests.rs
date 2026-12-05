use super::*;
use crate::config::{TestEnvVarGuard, TestRuntimeRootGuard};
use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
use crate::services::discord::catch_up::scan_progress::{self as progress, Origin};

async fn shared_completion_prevents_requeue(phase2: bool) {
    // Keep the environment lock through database teardown and config restoration.
    let fx;
    let root = TestRuntimeRootGuard::new();
    let _config = TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG");
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "catch_up_shared_completion",
        "cross-node catch-up completion",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(8_518_041);
    let (checkpoint, pending, completed) = (id(1, 120), id(2, 60), id(3, 30));
    {
        let primary_root = tempfile::tempdir().unwrap();
        let _primary_env = TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            primary_root.path(),
        );
        let primary = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let primary_pool = primary.pg_pool.as_ref().unwrap();
        record_turn_receipt(
            primary_pool,
            &TurnReceipt {
                turn_id: &format!("discord:{channel}:{completed}"),
                channel_id: &channel.to_string(),
                agent_id: None,
                provider: provider.as_str(),
                session_key: None,
                started_at: None,
                consumed_origin_ids: &[],
                outcome: TerminalOutcome::Completed,
                confirmed_at: chrono::Utc::now(),
            },
        )
        .await
        .unwrap();
        completed_turn_ledger::append_completed_turn(&provider, channel.get(), completed.get());
        assert!(
            completed_turn_ledger::settled_user_msg_ids(&provider, channel.get())
                .contains(&completed.get())
        );
        sqlx::query("INSERT INTO worker_nodes(instance_id, status, last_heartbeat_at, capabilities) VALUES ('preferred', 'offline', NOW() - INTERVAL '200 seconds', '{}')")
            .execute(primary_pool)
            .await
            .unwrap();
    }
    let shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allowed_user_ids = vec![HUMAN_ID];
    }
    fx = Fixture {
        root,
        shared,
        provider,
    };
    assert!(completed_turn_ledger::settled_user_msg_ids(&fx.provider, channel.get()).is_empty());
    fx.seed_checkpoint(channel, checkpoint);
    super::super::super::tenure_gate::begin(&fx.shared, Some("preferred"));
    let api =
        StrictApi::new(&fx.shared).with_history(channel, vec![own_reply(channel, checkpoint)]);
    let visible_from = usize::from(phase2);
    let api = api
        .arriving_at(visible_from, human(channel, pending))
        .arriving_at(visible_from, human(channel, completed));
    fx.sweep(&api).await;

    let fetches = api.fetch_log();
    assert_eq!(fetches[0].1, after(checkpoint));
    assert_eq!(fetches[1].1, CatchUpFetchRequest::new(20));
    assert_eq!(fetches[0].2.contains(&completed.get()), !phase2);
    assert!(fetches[visible_from].2.contains(&completed.get()));
    assert_eq!(api.enqueue_log(), [(pending.get(), true, None)]);
    assert_eq!(
        fx.surfaces(channel),
        (Some(completed.get()), Some(completed.get()))
    );
    assert!(fx.pending(channel).is_none());
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn phase1_shared_completion_prevents_requeue_pg() {
    shared_completion_prevents_requeue(false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn phase2_shared_completion_prevents_requeue_pg() {
    shared_completion_prevents_requeue(true).await;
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

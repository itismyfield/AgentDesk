use super::*;
use crate::db::turns::TerminalOutcome;
use crate::services::discord::catch_up::scan_progress::{self as progress, Origin};

async fn shared_completion_prevents_requeue(phase2: bool) {
    let root = crate::config::TestRuntimeRootGuard::new();
    let isolated_config =
        crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG");
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "catch_up_shared_completion",
        "cross-node catch-up completion",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(8_518_041);
    let (checkpoint, pending, completed, merged) = (id(1, 120), id(2, 60), id(3, 30), id(4, 25));
    let kept = id(7, 27);
    {
        let primary_root = tempfile::tempdir().unwrap();
        let _primary_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            primary_root.path(),
        );
        let primary = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let primary_pool = primary.pg_pool.as_ref().unwrap();
        let row = |message: MessageId| {
            crate::services::discord::inflight::InflightTurnState::new(
                provider.clone(),
                channel.get(),
                None,
                HUMAN_ID,
                message.get(),
                0,
                "request".into(),
                None,
                None,
                None,
                None,
                0,
            )
        };
        let settle = crate::services::discord::receipt_settle::record;
        // The preferred node's owner claimed queued `merged` behind `completed` and ran both.
        let item = |message: MessageId| -> crate::services::turn_orchestrator::pending_queue_persistence::PendingQueueItem {
            serde_json::from_value(serde_json::json!({"author_id": HUMAN_ID, "channel_id": channel.get(),
                "message_id": message.get(), "source_message_ids": [message.get()],
                "queued_generation": 5, "text": "request"}))
            .unwrap()
        };
        let at = (std::time::SystemTime::now(), std::time::Instant::now());
        let join =
            crate::services::turn_orchestrator::pending_queue_persistence::joined_intervention;
        let joined = join(item(completed), &[item(merged)], at);
        let mut state = row(completed);
        state.source_message_ids = joined
            .source_message_ids
            .iter()
            .map(|id| id.get())
            .collect();
        let outcome = TerminalOutcome::Completed;
        assert!(settle(Some(primary_pool), &state, outcome, chrono::Utc::now()).await);
        // `kept` answered while PG refused its receipt; its row stays until a later admission.
        let kept_row = row(kept);
        crate::services::discord::inflight::save_inflight_state(&kept_row).unwrap();
        let blocked = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(50))
            .connect_lazy("postgres://agentdesk@127.0.0.1:1/blocked")
            .unwrap();
        let stamp = crate::services::discord::receipt_settle::record_or_stamp;
        assert!(!stamp(Some(&blocked), &kept_row, TerminalOutcome::Completed).await);
        let settle_kept = crate::services::discord::receipt_settle::settle_marked_row;
        assert!(settle_kept(&primary, &provider, channel.get()).await);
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
    let fx = Fixture {
        root,
        shared,
        provider,
    };
    // Restore AGENTDESK_CONFIG before `fx.root` releases the env lock.
    let _isolated_config = isolated_config;
    assert!(completed_turn_ledger::settled_user_msg_ids(&fx.provider, channel.get()).is_empty());
    fx.seed_checkpoint(channel, checkpoint);
    super::super::super::tenure_gate::begin(&fx.shared, Some("preferred"));
    let api =
        StrictApi::new(&fx.shared).with_history(channel, vec![own_reply(channel, checkpoint)]);
    let visible_from = usize::from(phase2);
    let api = api
        .arriving_at(visible_from, human(channel, pending))
        .arriving_at(visible_from, human(channel, completed))
        .arriving_at(visible_from, human(channel, kept))
        .arriving_at(visible_from, human(channel, merged));
    fx.sweep(&api).await;

    let fetches = api.fetch_log();
    assert_eq!(fetches[0].1, after(checkpoint));
    assert_eq!(fetches[1].1, CatchUpFetchRequest::new(20));
    assert_eq!(fetches[0].2.contains(&completed.get()), !phase2);
    assert!(fetches[visible_from].2.contains(&merged.get()));
    assert_eq!(api.enqueue_log(), [(pending.get(), true, None)]);
    assert_eq!(
        fx.surfaces(channel),
        (Some(merged.get()), Some(merged.get()))
    );
    assert!(fx.pending(channel).is_none());

    // An unreadable receipt keeps the new input for a retry aged from this scan.
    let late = id(5, 10);
    sqlx::query("DROP TABLE turns_archive CASCADE")
        .execute(&pool)
        .await
        .unwrap();
    let api = StrictApi::new(&fx.shared)
        .with_history(channel, vec![own_reply(channel, checkpoint)])
        .arriving_at(visible_from, human(channel, late));
    fx.sweep(&api).await;
    assert!(api.enqueue_log().is_empty());
    assert_eq!(
        fx.surfaces(channel),
        (Some(merged.get()), Some(merged.get()))
    );
    let retry = fx.pending(channel).expect("unread receipt arms a retry");
    assert_eq!(
        retry.checkpoint,
        if phase2 { late.get() - 1 } else { merged.get() }
    );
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
async fn cancelled_merge_leaves_follower_unsettled_pg() {
    use crate::services::discord::inflight::InflightTurnState;
    use crate::services::discord::receipt_settle::record;

    let (checkpoint, front, follower) = (id(1, 120), id(2, 30), id(3, 25));
    let channel = ChannelId::new(8_518_042);
    let root = scoped_runtime_root();
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "catch_up_cancelled_merge",
        "cross-node catch-up after a cancelled merge",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let provider = ProviderKind::Claude;
    let mut row = InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        HUMAN_ID,
        front.get(),
        0,
        "M2".into(),
        None,
        None,
        None,
        None,
        0,
    );
    assert!(
        record(
            Some(&pool),
            &row,
            TerminalOutcome::Completed,
            chrono::Utc::now()
        )
        .await
    );

    // The standby's inflight row names both claimed inputs when it stops before answering.
    row.source_message_ids = vec![front.get(), follower.get()];
    assert!(
        record(
            Some(&pool),
            &row,
            TerminalOutcome::Cancelled,
            chrono::Utc::now()
        )
        .await
    );

    let shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allowed_user_ids = vec![HUMAN_ID];
    }
    let fx = Fixture {
        root,
        shared,
        provider,
    };
    fx.seed_checkpoint(channel, checkpoint);
    let api = StrictApi::new(&fx.shared).with_history(
        channel,
        vec![
            own_reply(channel, checkpoint),
            human(channel, front),
            human(channel, follower),
        ],
    );
    fx.sweep(&api).await;
    pool.close().await;
    db.drop().await;
    assert_eq!(api.enqueue_log(), [(follower.get(), true, None)]);
}

async fn ended_dispatch(case: &str) {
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
        let _owner = (case == "o_delivery").then(|| {
            crate::services::tui_o::cutover::test_override::force_channels(&[(
                channel.get(),
                crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
            )])
        });
        let token = Arc::new(discord::CancelToken::new());
        assert!(
            discord::mailbox_try_start_turn(
                &fx.shared,
                channel,
                token.clone(),
                serenity::UserId::new(HUMAN_ID),
                message
            )
            .await
        );
        if case == "cancelled" {
            token
                .cancelled
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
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
async fn i7441a2_cancelled_dispatch_is_retired_without_settlement_pg() {
    ended_dispatch("cancelled").await;
}
#[tokio::test(flavor = "current_thread")]
async fn i7441a2_o_dispatch_is_retired_without_settlement_pg() {
    ended_dispatch("o_delivery").await;
}
#[tokio::test(flavor = "current_thread")]
async fn i7441a2_failed_dispatch_is_retired_without_settlement_pg() {
    ended_dispatch("provider_error_or_empty").await;
}

#[tokio::test(flavor = "current_thread")]
async fn i7441a2_unowned_and_inaccessible_remove_sidecars() {
    let fx = Fixture::new().await;
    for (index, (unowned, recent_only, error)) in [
        (true, false, ""),
        (false, false, "Missing Access"),
        (false, false, "Unknown Channel"),
        (false, true, "Missing Access"),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = ChannelId::new(7_441_310 + index as u64);
        let before = id(1, 700);
        fx.seed_checkpoint(channel, before);
        progress::advance(
            &fx.provider,
            channel,
            before.get(),
            Origin::ObservedFrontier,
        );
        let mut api = StrictApi::new(&fx.shared);
        api.unowned = unowned;
        api.fetch_failure = (!unowned).then(|| (recent_only, error.to_string()));
        fx.sweep(&api).await;
        let checkpoint = checkpoint_path(fx.root.path(), &fx.provider, channel);
        assert!(!checkpoint.exists());
        assert!(
            !checkpoint.with_extension("sweep.json").exists(),
            "case={index}"
        );
        assert!(
            !checkpoint.with_extension("sweep.json.lock").exists(),
            "case={index}"
        );
        assert!(
            !super::super::super::collect_catch_up_channel_candidates(
                checkpoint.parent().unwrap(),
                &fx.provider
            )
            .contains_key(&channel.get())
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn i7441a2_dispatch_ring_is_scoped_and_serializes_writers() {
    use crate::services::discord::inject_disposition::dispatched;
    let fx = Fixture::new().await;
    let channel = ChannelId::new(7_441_320);
    let mut writers = Vec::new();
    for sequence in 1..=12 {
        let provider = fx.provider.clone();
        writers.push(std::thread::spawn(move || {
            dispatched::record(
                &provider,
                channel,
                MessageId::new(sequence),
                &[MessageId::new(sequence + 100), MessageId::new(1)],
            )
            .unwrap();
        }));
    }
    for writer in writers {
        writer.join().unwrap();
    }
    let ids = dispatched::read(&fx.provider, channel);
    assert_eq!(ids.len(), 24);
    assert!(dispatched::read(&fx.provider, ChannelId::new(channel.get() + 1)).is_empty());
    assert!(dispatched::read(&ProviderKind::Codex, channel).is_empty());
    assert!(completed_turn_ledger::settled_user_msg_ids(&fx.provider, channel.get()).is_empty());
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

use super::*;
use crate::db::turns::TerminalOutcome;
use crate::services::discord::catch_up::scan_progress::{self as progress, Origin};
use crate::services::discord::inflight::{InflightTurnState, save_inflight_state};
use crate::services::discord::receipt_settle;
use crate::services::turn_orchestrator::pending_queue_persistence::{
    PendingQueueItem, joined_intervention,
};

#[tokio::test(flavor = "current_thread")]
async fn shared_completion_prevents_requeue_pg() {
    for phase2 in [false, true] {
        check_shared_completion(phase2).await;
    }
}

async fn check_shared_completion(phase2: bool) {
    let mut fx = Fixture::new().await;
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "catch_up_shared_completion",
        "cross-node catch-up completion",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    fx.shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    {
        let mut settings = fx.shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allowed_user_ids = vec![HUMAN_ID];
    }
    let channel = ChannelId::new(8_518_041);
    let (checkpoint, pending, completed, merged) = (id(1, 120), id(2, 60), id(3, 30), id(4, 25));
    let (retried, kept) = (id(6, 28), id(7, 27));
    let row = |message: MessageId| {
        InflightTurnState::new(
            fx.provider.clone(),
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
    let item = |message: MessageId| -> PendingQueueItem {
        serde_json::from_value(serde_json::json!({
            "author_id": HUMAN_ID, "channel_id": channel.get(), "message_id": message.get(),
            "source_message_ids": [message.get()], "queued_generation": 5, "text": "request"
        }))
        .unwrap()
    };
    let at = (std::time::SystemTime::now(), Instant::now());
    let joined = joined_intervention(item(completed), &[item(merged)], at);
    let mut state = row(completed);
    state.source_message_ids = joined
        .source_message_ids
        .iter()
        .map(|id| id.get())
        .collect();
    let done = TerminalOutcome::Completed;
    assert!(receipt_settle::record(Some(&pool), &state, done, chrono::Utc::now()).await);
    for outcome in [TerminalOutcome::Cancelled, done] {
        assert!(
            receipt_settle::record(Some(&pool), &row(retried), outcome, chrono::Utc::now()).await
        );
    }

    let kept_row = row(kept);
    save_inflight_state(&kept_row).unwrap();
    let blocked = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(50))
        .connect_lazy("postgres://agentdesk@127.0.0.1:1/blocked")
        .unwrap();
    assert!(!receipt_settle::record_or_stamp(Some(&blocked), &kept_row, done).await);
    assert!(receipt_settle::settle_marked_row(&fx.shared, &fx.provider, channel.get()).await);

    assert!(completed_turn_ledger::settled_user_msg_ids(&fx.provider, channel.get()).is_empty());
    fx.seed_checkpoint(channel, checkpoint);
    let visible_from = usize::from(phase2);
    let mut api =
        StrictApi::new(&fx.shared).with_history(channel, vec![own_reply(channel, checkpoint)]);
    for message in [pending, completed, retried, kept, merged] {
        api = api.arriving_at(visible_from, human(channel, message));
    }
    fx.sweep(&api).await;

    let fetches = api.fetch_log();
    assert_eq!(fetches[0].1, after(checkpoint));
    assert_eq!(fetches[1].1, CatchUpFetchRequest::new(20));
    assert!(!phase2 || !fetches[0].2.contains(&merged.get()));
    assert!(fetches[visible_from].2.contains(&merged.get()));
    assert_eq!(api.enqueue_log(), [(pending.get(), true, None)]);
    assert_eq!(
        fx.surfaces(channel),
        (Some(merged.get()), Some(merged.get()))
    );
    assert!(fx.pending(channel).is_none());

    // At 400s old, the phase-2 input still qualifies under the window that first saw it.
    let late = id(5, 10);
    let later = Later(if phase2 { 390 } else { 0 });
    sqlx::query("ALTER TABLE turns_archive RENAME TO turns_archive_unread")
        .execute(&pool)
        .await
        .unwrap();
    let api = StrictApi::new(&fx.shared)
        .with_history(channel, vec![own_reply(channel, checkpoint)])
        .arriving_at(visible_from, human(channel, late));
    run_catch_up_sweep(CatchUpDeps::new(&api, &fx.shared, &fx.provider).with_clock(&later)).await;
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

    sqlx::query("ALTER TABLE turns_archive_unread RENAME TO turns_archive")
        .execute(&pool)
        .await
        .unwrap();
    let api = StrictApi::new(&fx.shared).with_history(
        channel,
        vec![own_reply(channel, checkpoint), human(channel, late)],
    );
    let pending_retry = HashSet::from([channel]);
    let deps = CatchUpDeps::new(&api, &fx.shared, &fx.provider).with_clock(&later);
    run_catch_up_sweep(deps.with_pending_retry_channels(&pending_retry)).await;
    assert_eq!(api.enqueue_log(), [(late.get(), true, None)]);
    pool.close().await;
    db.drop().await;
}

struct Later(u64);

impl super::super::super::clock::CatchUpClock for Later {
    fn sample(&self) -> (chrono::DateTime<chrono::Utc>, Instant) {
        let ahead = Duration::from_secs(self.0);
        (chrono::Utc::now() + ahead, Instant::now() + ahead)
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

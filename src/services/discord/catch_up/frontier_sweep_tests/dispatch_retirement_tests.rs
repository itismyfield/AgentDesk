use super::*;
use crate::db::turns::{
    TerminalOutcome, TurnReceipt, discord_delivery_origin, discord_turn_id, record_turn_receipt,
};
use crate::services::discord::catch_up::retry_state::clear_channel_discarding_catch_up_backlog;
use crate::services::discord::catch_up::scan_progress::{self as progress, Origin};
use crate::test_support::wait::{WAIT_CAP, await_within};

#[tokio::test(flavor = "current_thread")]
async fn shared_delivery_receipts_preserve_catch_up_frontiers_pg() {
    for phase2 in [false, true] {
        check_shared_delivery_frontier(phase2).await;
    }
}

async fn check_shared_delivery_frontier(phase2: bool) {
    let mut fx = Fixture::new().await;
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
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
    let delivery = [completed, merged].map(|id| discord_delivery_origin(channel.get(), id.get()));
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
    connection_pool.close().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn phase2_pg_retries_preserve_retirement_and_recover_both_unread_pages_pg() {
    let mut fx = Fixture::new().await;
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "catch_up_phase2_retirement",
        "Phase 2 retry across shared receipt outages",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let scan_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(500))
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    fx.shared = discord::make_shared_data_for_tests_with_storage(Some(scan_pool.clone()));
    {
        let mut settings = fx.shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allow_all_users = true;
    }
    let channel = ChannelId::new(8_518_043);
    let before = id(1, 86_420);
    let too_old = id(2, 86_410);
    let discarded = id(3, 120);
    fx.seed_checkpoint(channel, before);
    let mut history = vec![own_reply(channel, before), human(channel, too_old)];
    fx.sweep(&StrictApi::new(&fx.shared).with_history(channel, history.clone()))
        .await;
    assert_eq!(progress::read(&fx.provider, channel), Some(too_old.get()));
    history.push(human(channel, discarded));
    fx.queue(channel, discarded).await;
    clear_channel_discarding_catch_up_backlog(&fx.shared, &fx.provider, channel).await;
    assert_eq!(progress::read(&fx.provider, channel), Some(discarded.get()));

    let held = scan_pool.acquire().await.unwrap();
    let unread = [id(4, 100), id(5, 80)];
    let clock = Later(Duration::from_secs(230));
    let mut pending = HashSet::new();
    for id in unread {
        // The recent page sees an input that Phase 1's After request missed.
        let api = StrictApi::new(&fx.shared)
            .with_history(channel, history.clone())
            .arriving_at(1, human(channel, id));
        let deps = CatchUpDeps::new(&api, &fx.shared, &fx.provider).with_clock(&clock);
        run_catch_up_sweep(deps.with_pending_retry_channels(&pending)).await;
        assert!(api.enqueue_log().is_empty());
        pending.insert(channel);
    }
    drop(held);

    history.extend(unread.map(|id| human(channel, id)));
    let recovered = StrictApi::new(&fx.shared).with_history(channel, history);
    let deps = CatchUpDeps::new(&recovered, &fx.shared, &fx.provider).with_clock(&clock);
    run_catch_up_sweep(deps.with_pending_retry_channels(&pending)).await;
    assert_eq!(accepted(&recovered), unread.map(MessageId::get));
    let losses: Vec<String> = sqlx::query_scalar(
        "SELECT message_id FROM relay_dead_letter WHERE kind = $1 AND channel_id = $2",
    )
    .bind(crate::db::relay_dead_letter::KIND_CATCH_UP_TOO_OLD)
    .bind(channel.to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(losses, [too_old.to_string()]);
    scan_pool.close().await;
    pool.close().await;
    db.drop().await;
}

async fn set_receipt_scan_pool(fx: &mut Fixture, pool: &sqlx::PgPool) {
    fx.shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let mut settings = fx.shared.settings.write().await;
    settings.owner_user_id = Some(OWNER_ID);
    settings.allow_all_users = true;
}

#[tokio::test(flavor = "current_thread")]
async fn phase2_receipt_retry_keeps_phase1_retirement_and_discard_pg() {
    let mut fx = Fixture::new().await;
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "catch_up_phase2_consumed_retry",
        "receipt outages around a successful Phase 1 retry",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let scan_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(500))
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    set_receipt_scan_pool(&mut fx, &scan_pool).await;
    fx.shared
        .settings
        .write()
        .await
        .allowed_bot_ids
        .push(INFO_BOT_ID);
    let channel = ChannelId::new(8_518_045);
    let (before, discarded, too_old, late) = (id(1, 700), id(2, 340), id(3, 320), id(4, 60));
    fx.seed_checkpoint(channel, before);
    let initial = StrictApi::new(&fx.shared)
        .with_history(channel, vec![own_reply(channel, before)])
        .arriving_at(1, human(channel, discarded));
    let held = scan_pool.acquire().await.unwrap();
    fx.sweep(&initial).await;
    assert!(accepted(&initial).is_empty());
    drop(held);

    let mut history = vec![
        own_reply(channel, before),
        human(channel, discarded),
        discord_message(channel, too_old, INFO_BOT_ID, true, "automated input"),
    ];
    let interrupted = StrictApi::new(&fx.shared)
        .with_history(channel, history.clone())
        .arriving_at(1, human(channel, late));
    let outage = Arc::new(Mutex::new(None));
    let connection = outage.clone();
    let (shared, provider, receipt_pool) =
        (fx.shared.clone(), fx.provider.clone(), scan_pool.clone());
    *interrupted.before_recent.lock().unwrap() = Some(Box::pin(async move {
        let cleared = clear_channel_discarding_catch_up_backlog(&shared, &provider, channel).await;
        assert_eq!(
            cleared
                .discarded_message_ids
                .into_iter()
                .collect::<HashSet<_>>(),
            HashSet::from([discarded])
        );
        let held = receipt_pool.acquire().await.unwrap();
        *connection.lock().unwrap() = Some(held);
    }));
    await_within(fx.retry_sweep(&interrupted, channel), WAIT_CAP).await;
    assert_eq!(accepted(&interrupted), [discarded.get()]);
    assert_eq!(progress::read(&fx.provider, channel), Some(too_old.get()));
    drop(outage.lock().unwrap().take().unwrap());

    history.push(human(channel, late));
    let recovered = StrictApi::new(&fx.shared).with_history(channel, history);
    fx.retry_sweep(&recovered, channel).await;
    assert_eq!(accepted(&recovered), [late.get()]);
    let retired: Vec<String> = sqlx::query_scalar(
        "SELECT message_id FROM relay_dead_letter WHERE kind = $1 AND channel_id = $2",
    )
    .bind(crate::db::relay_dead_letter::KIND_CATCH_UP_TOO_OLD)
    .bind(channel.to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(retired, [too_old.to_string()]);
    scan_pool.close().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn phase1_receipt_retry_respects_concurrent_discard_pg() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;

    let mut fx = Fixture::new().await;
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "catch_up_phase1_clear",
        "clear during Phase 1 receipt lookup",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let lookup_entered = Arc::new(Notify::new());
    let pause_lookup = Arc::new(AtomicBool::new(false));
    let (entered, pause) = (lookup_entered.clone(), pause_lookup.clone());
    let scan_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(500))
        .before_acquire(move |_, _| {
            let pause = pause.swap(false, Ordering::SeqCst);
            let entered = entered.clone();
            Box::pin(async move {
                if pause {
                    entered.notify_one();
                    return std::future::pending().await;
                }
                Ok(true)
            })
        })
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    set_receipt_scan_pool(&mut fx, &scan_pool).await;
    let channel = ChannelId::new(8_518_046);
    let (before, discarded, late) = (id(1, 700), id(2, 80), id(3, 60));
    fx.seed_checkpoint(channel, before);
    fx.queue(channel, discarded).await;
    let history = vec![
        own_reply(channel, before),
        human(channel, discarded),
        human(channel, late),
    ];
    let interrupted = StrictApi::new(&fx.shared).with_history(channel, history.clone());
    pause_lookup.store(true, Ordering::SeqCst);
    await_within(
        async {
            tokio::join!(fx.sweep(&interrupted), async {
                lookup_entered.notified().await;
                let cleared =
                    clear_channel_discarding_catch_up_backlog(&fx.shared, &fx.provider, channel)
                        .await;
                assert_eq!(
                    cleared
                        .discarded_message_ids
                        .into_iter()
                        .collect::<HashSet<_>>(),
                    HashSet::from([discarded])
                );
            });
        },
        WAIT_CAP,
    )
    .await;
    assert!(accepted(&interrupted).is_empty());
    assert_eq!(progress::read(&fx.provider, channel), Some(discarded.get()));

    let recovered = StrictApi::new(&fx.shared).with_history(channel, history);
    fx.retry_sweep(&recovered, channel).await;
    assert_eq!(accepted(&recovered), [late.get()]);
    scan_pool.close().await;
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn quiet_sweep_retries_shared_o_delivery_for_the_whole_episode_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::outbound::o_delivery_evidence::tests::Fixture as OFixture;
    use crate::services::tui_o::cutover::test_override::force_channels;

    let mut fx = Fixture::new().await;
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "catch_up_quiet_o_delivery",
        "quiet O shared delivery retry",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let scan_pool = sqlx::PgPool::connect_with(
        (*pool.connect_options())
            .clone()
            .options([("lock_timeout", "500ms")]),
    )
    .await
    .unwrap();
    fx.shared = discord::make_shared_data_for_tests_with_storage(Some(scan_pool.clone()));
    let channel = ChannelId::new(8_518_044);
    let _o = force_channels(&[(channel.get(), RuntimeHandoffKind::ClaudeTui)]);
    let o = OFixture::new(channel.get(), fx.provider.clone(), &["answer"]).await;
    let (_http, _http_guard) = o.http().await;
    let mut turn = o.turn.clone();
    let primary = MessageId::new(turn.user_msg_id);
    let alias = id(2, 410);
    turn.turn_nonce = Some(
        absorbed_active_tests::absorb_and_claim(
            &fx.shared,
            &fx.provider,
            channel,
            &[alias],
            primary,
        )
        .await,
    );
    assert!(
        turn.source_message_ids.is_empty(),
        "only the ledger knows the alias"
    );
    // The transcript is temporarily unavailable when the turn context is captured.
    let rotated = o.source.path.with_extension("rotated");
    std::fs::rename(&o.source.path, &rotated).unwrap();
    completed_turn_ledger::o_pending::store_for_tests(&fx.provider, &turn)
        .await
        .unwrap();
    discord::mailbox_finish_turn(&fx.shared, &fx.provider, channel).await;
    std::fs::rename(rotated, &o.source.path).unwrap();

    let before = id(1, 500);
    let reply = MessageId::new(o.port.messages.lock().unwrap()[0].id);
    fx.seed_checkpoint(channel, before);
    let history = vec![
        own_reply(channel, before),
        human(channel, alias),
        human(channel, primary),
        own_reply(channel, reply),
    ];
    let keys = [primary, alias].map(|id| discord_turn_id(channel.get(), id.get()));
    let key_refs = keys.each_ref().map(String::as_str);
    // Keep receipt reads available while the worker's write times out.
    let mut blocked = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE turns IN SHARE MODE")
        .execute(&mut *blocked)
        .await
        .unwrap();
    fx.sweep(&StrictApi::new(&fx.shared).with_history(channel, history.clone()))
        .await;
    assert_eq!(progress::read(&fx.provider, channel), Some(reply.get()));
    assert!(
        completed_turn_ledger::settled_user_msg_ids(&fx.provider, channel.get())
            .contains(&primary.get())
    );
    assert!(
        crate::db::turns::delivered_discord_turn_ids(&scan_pool, &key_refs)
            .await
            .unwrap()
            .is_empty()
    );
    // Once local delivery was proved, a later rotation must not strand its shared receipt.
    std::fs::remove_file(&o.source.path).unwrap();
    blocked.rollback().await.unwrap();

    let quiet = StrictApi::new(&fx.shared).with_history(channel, history);
    fx.sweep(&quiet).await;
    assert_phase1_read(&quiet, after(reply), &[]);
    let delivered = crate::db::turns::delivered_discord_turn_ids(&pool, &key_refs)
        .await
        .unwrap();
    assert!(
        delivered.contains(&keys[0]),
        "quiet sweep must publish the O receipt"
    );
    assert!(
        delivered.contains(&keys[1]),
        "O receipt must include the ledger-only alias"
    );
    scan_pool.close().await;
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
        crate::db::dispatch_test_db::DispatchPostgresTestDb::create("dispatch_retirement", case)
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

#[tokio::test(flavor = "current_thread")]
async fn agy_receipt_retry_without_progress_does_not_replay_old_input_pg() {
    if !crate::services::tui_o::cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::agy_receipt_retry_without_progress_does_not_replay_old_input_pg"
    )) {
        return;
    }
    let mut fx = Fixture::new().await;
    fx.provider = ProviderKind::Antigravity;
    let channel = ChannelId::new(10_203_005);
    write_role_map(fx.root.path(), &fx.provider, channel);
    let _boot = agy_boot(channel.get(), "book");
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "agy_retry_history",
        "untrusted retry offset",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let scan_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(500))
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    set_receipt_scan_pool(&mut fx, &scan_pool).await;
    let old = id(1, 3600);
    let api = StrictApi::new(&fx.shared).with_history(channel, vec![human(channel, old)]);
    let busy = scan_pool.acquire().await.unwrap();
    fx.sweep(&api).await;
    assert!(fx.pending(channel).is_some());
    assert!(accepted(&api).is_empty());
    drop(busy);
    fx.retry_sweep(&api, channel).await;
    assert!(api.fetch_log().iter().any(|(_, request, ids)| matches!(
        request.cursor,
        Some(CatchUpFetchCursor::After(_))
    ) && ids.contains(&old.get())));
    assert!(
        accepted(&api).is_empty(),
        "replayed historical input {:?}",
        accepted(&api)
    );
    assert_eq!(progress::read(&fx.provider, channel), Some(old.get()));
    scan_pool.close().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn agy_new_thread_keeps_24h_window_after_first_input_defers() {
    if !crate::services::tui_o::cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::agy_new_thread_keeps_24h_window_after_first_input_defers"
    )) {
        return;
    }
    let mut fx = Fixture::new().await;
    fx.provider = ProviderKind::Antigravity;
    let channel = ChannelId::new(id(1, 7200).get());
    let parent = 10_203_006;
    write_role_map(fx.root.path(), &fx.provider, ChannelId::new(parent));
    let _boot = agy_boot(parent, "book");
    let (http, server) = active_agy_thread(parent, channel).await;
    let held = id(2, 3600);
    let mut api = StrictApi::new(&fx.shared)
        .with_history(channel, vec![human(channel, held)])
        .with_hooks(held, &[Hook::Defer]);
    api.discovery_http = Some(http);
    fx.sweep(&api).await;
    assert_eq!(
        api.enqueue_log(),
        [(
            held.get(),
            false,
            Some(EnqueueRefusalReason::ActorUnreachable)
        )]
    );
    assert!(accepted(&api).is_empty());
    fx.retry_sweep(&api, channel).await;
    server.abort();
    assert_eq!(accepted(&api), [held.get()]);
}

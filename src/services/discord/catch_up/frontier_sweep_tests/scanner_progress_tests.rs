use super::*;
use crate::services::discord::catch_up::scan_progress::{self as progress};

#[tokio::test(flavor = "current_thread")]
async fn phase1_open_retry_pages_past_terminal_noise_to_new_inputs() {
    let fx = Fixture::new().await;
    let channel = ChannelId::new(8_006_001);
    let (before, open, fresh) = (id(1, 700), id(2, 200), id(100, 30));
    fx.seed_checkpoint(channel, before);
    fx.queue(channel, open).await;
    let mut history = vec![human(channel, open)];
    history.extend((3..100).map(|seq| {
        let mid = id(seq, 200 - seq);
        if seq % 2 == 0 {
            own_reply(channel, mid)
        } else {
            foreign_bot(channel, mid)
        }
    }));
    history.push(human(channel, fresh));
    history.extend((101..125).map(|seq| own_reply(channel, id(seq, 20))));
    let api = StrictApi::new(&fx.shared).with_history(channel, history);
    fx.sweep(&api).await;
    assert!(accepted(&api).is_empty(), "B is outside both initial pages");
    for _ in 0..2 {
        fx.retry_sweep(&api, channel).await;
    }
    assert_eq!(accepted(&api), [fresh.get()], "B is recovered only once");
    let fetches = api.fetch_log();
    assert!(
        fetches.iter().any(|(_, request, ids)| {
            matches!(request.cursor, Some(CatchUpFetchCursor::After(after)) if after > open.get())
                && ids.contains(&fresh.get())
        }),
        "the After query advances beyond the Open's first page"
    );
    assert_eq!(progress::read(&fx.provider, channel), Some(before.get()));
    assert!(fx.pending(channel).unwrap().checkpoint < open.get());
    assert_eq!(
        fetches
            .iter()
            .filter(|(_, request, ids)| { request.cursor.is_some() && ids.contains(&open.get()) })
            .count(),
        3,
        "each sweep rereads Open once through its retry cursor"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn i7441_upgrade_does_not_seed_scanner_from_legacy_intake() {
    let fx = Fixture::new().await;
    let channel = ChannelId::new(7_441_110);
    let (before, missed, intake) = (id(1, 700), id(2, 60), id(3, 30));
    write_role_map(fx.root.path(), &fx.provider, channel);
    let path = checkpoint_path(fx.root.path(), &fx.provider, channel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, intake.to_string()).unwrap();
    fx.shared.last_message_ids.insert(channel, intake.get());
    let api = StrictApi::new(&fx.shared).with_history(
        channel,
        vec![own_reply(channel, before), human(channel, missed)],
    );
    fx.sweep(&api).await;
    assert_phase1_read(&api, CatchUpFetchRequest::new(50), &[before, missed]);
    assert_eq!(accepted(&api), vec![missed.get()]);
    assert_eq!(progress::read(&fx.provider, channel), Some(missed.get()));
}

fn saved_after(root: &std::path::Path, provider: &ProviderKind, channel: ChannelId) -> u64 {
    let path = checkpoint_path(root, provider, channel).with_extension("sweep.json");
    serde_json::from_slice::<serde_json::Value>(
        &std::fs::read(path).expect("scanner progress must persist"),
    )
    .unwrap()["after"]
        .as_u64()
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn i7441_scanner_progress_survives_restart_and_newer_intake_checkpoint() {
    let fx = Fixture::new().await;
    let channel = ChannelId::new(7_441_100);
    let old = id(1, 700);
    write_role_map(fx.root.path(), &fx.provider, channel);
    let api = StrictApi::new(&fx.shared).with_history(channel, vec![own_reply(channel, old)]);
    fx.sweep(&api).await;
    assert_eq!(
        saved_after(fx.root.path(), &fx.provider, channel),
        old.get()
    );
    // Windows timestamp updates require a writable file handle.
    let checkpoint = checkpoint_path(fx.root.path(), &fx.provider, channel);
    for path in [checkpoint.with_extension("sweep.json"), checkpoint] {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60))
            .unwrap();
    }
    let fresh = id(2, 30);
    let shared = discord::make_shared_data_for_tests();
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allow_all_users = true;
    }
    // Intake advanced its checkpoint but lost the input before queue commit or admission.
    shared.last_message_ids.insert(channel, fresh.get());
    let api = StrictApi::new(&shared).with_history(
        channel,
        vec![own_reply(channel, old), human(channel, fresh)],
    );
    run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &fx.provider)).await;
    assert_phase1_read(&api, after(old), &[fresh]);
    assert_eq!(accepted(&api), vec![fresh.get()]);
}

#[tokio::test(flavor = "current_thread")]
async fn transferred_checkpoint_thread_is_retired_by_either_sweep_phase() {
    use super::super::super::{
        SweepContext, SweepState, collect_catch_up_channel_candidates, phase1_sweep, phase2_sweep,
    };

    let fx = Fixture::new().await;
    let parent = ChannelId::new(8_808_100);
    write_role_map(fx.root.path(), &ProviderKind::Antigravity, parent);
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| async move {
        let id = uri.path().rsplit('/').next().unwrap();
        axum::Json(if id == parent.to_string() {
            serde_json::json!({"id": id, "type": 0, "guild_id": "8808000", "name": "parent"})
        } else {
            serde_json::json!({
                "id": id, "type": 11, "guild_id": "8808000",
                "parent_id": parent.to_string(), "name": "thread"
            })
        })
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(format!("http://{address}"))
            .ratelimiter_disabled(true)
            .build(),
    );

    let bindings = discord::settings::list_registered_channel_bindings();
    let foreign = crate::services::channel_roles::channels_owned_by_other_providers(
        &bindings,
        fx.provider.as_str(),
    );
    let mut results = Vec::new();
    for (phase, raw) in [(1, 8_808_101), (2, 8_808_102)] {
        let channel = ChannelId::new(raw);
        let checkpoint = id(1, 120);
        fx.seed_checkpoint(channel, checkpoint);
        progress::advance(
            &fx.provider,
            channel,
            checkpoint.get(),
            progress::Origin::ObservedFrontier,
        );
        let retry = new_retry_state(checkpoint.get());
        fx.shared.catch_up_retry_pending.insert(channel, retry);
        let retries = HashMap::from([(channel, retry)]);
        if phase == 2 {
            fx.shared
                .catch_up_scan_in_progress
                .insert(channel, (false, Some(retry)));
        }
        let mut api = StrictApi::new(&fx.shared).with_history(
            channel,
            vec![own_reply(channel, checkpoint), human(channel, id(2, 30))],
        );
        api.binding_http = Some(Arc::clone(&http));
        let path = checkpoint_path(fx.root.path(), &fx.provider, channel);
        let candidates = collect_catch_up_channel_candidates(
            path.parent().unwrap(),
            &fx.provider,
            bindings.clone(),
        );
        let mut state = SweepState::default();
        let context = SweepContext {
            deps: CatchUpDeps::new(&api, &fx.shared, &fx.provider).with_retry_checkpoints(&retries),
            scan_wall_time: chrono::Utc::now(),
            scan_instant: Instant::now(),
            max_age: Duration::from_secs(300),
            current_bot_user_id: Some(CURRENT_BOT_ID),
            foreign_channels: foreign.clone(),
        };
        if phase == 1 {
            phase1_sweep::run(&context, &candidates, &mut state).await;
        } else {
            phase2_sweep::run(&context, &candidates, &mut state).await;
        }
        results.push((
            discord::resolve_runtime_channel_binding_status(&http, &fx.provider, channel).await,
            api.enqueue_log().len(),
            api.fetch_log().len(),
            fx.surfaces(channel),
            path.with_extension("sweep.json").exists(),
            fx.pending(channel).is_some(),
        ));
    }
    server.abort();
    assert_eq!(
        results,
        [(
            RuntimeChannelBindingStatus::Unowned,
            0,
            0,
            (None, None),
            false,
            false
        ); 2],
        "both sweep phases must retire the transferred thread before fetching history"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn transferred_checkpoint_files_do_not_bypass_candidate_routing() {
    use super::super::super::{CatchUpChannelCandidate, o_threads};

    let fx = Fixture::new().await;
    let settings = fx.shared.settings.read().await;
    let foreign_parent = ChannelId::new(8_808_200);
    let thread = ChannelId::new(8_808_202);
    discord::session_runtime::remember_thread_parent_for_tests(thread, foreign_parent);
    discord::agentdesk_config::write_bindings_for_test(
        fx.root.path(),
        serde_json::json!([
            {"id": "moved", "name": "Moved", "provider": "antigravity",
             "channels": {"antigravity": {"id": foreign_parent.to_string()}}},
            {"id": "moved-sweep", "name": "Moved sweep", "provider": "antigravity",
             "channels": {"antigravity": {"id": "8808201"}}},
            {"id": "local", "name": "Local", "provider": "claude",
             "channels": {"claude": {"id": "8808203"}}}
        ]),
    );
    let foreign = crate::services::channel_roles::channels_owned_by_other_providers(
        &discord::settings::list_registered_channel_bindings(),
        fx.provider.as_str(),
    );
    let mut results = Vec::new();
    for (raw, has_txt) in [
        (foreign_parent.get(), true),
        (8_808_201, false),
        (thread.get(), true),
        (8_808_203, true),
        (8_808_204, false),
    ] {
        let channel_id = ChannelId::new(raw);
        let checkpoint = id(1, 120).get();
        if !has_txt {
            progress::advance(
                &fx.provider,
                channel_id,
                checkpoint,
                progress::Origin::ObservedFrontier,
            );
        }
        let candidate = CatchUpChannelCandidate {
            thread_created_at: None,
            channel_id,
            fallback_name: None,
            checkpoint_path: None,
            disk_checkpoint: has_txt.then_some(checkpoint),
        };
        results.push(o_threads::candidate_allowed(
            &settings,
            &fx.provider,
            &candidate,
            &foreign,
        ));
    }
    assert_eq!(
        results,
        [false, false, false, true, true],
        "checkpoint files cannot bypass registration ownership"
    );
}

#[test]
fn transferred_checkpoint_retries_cannot_reintroduce_candidates() {
    use super::super::super::insert_retry_candidates;

    let shared = discord::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let api = StrictApi::new(&shared);
    let keys = [8_808_301, 8_808_302, 8_808_303, 8_808_304, 8_808_305].map(ChannelId::new);
    let retry = new_retry_state(9001);
    let handed = HashMap::from([(keys[0], retry), (keys[4], retry)]);
    let pending = HashSet::from([keys[1]]);
    let mut exhausted = retry;
    exhausted.deferred_rearms = super::super::super::CATCH_UP_RETRY_DEFERRED_REARM_LIMIT + 1;
    shared.catch_up_retry_pending.insert(keys[2], exhausted);
    shared
        .catch_up_scan_in_progress
        .insert(keys[3], (true, Some(retry)));
    let deps = CatchUpDeps::new(&api, &shared, &provider)
        .with_retry_checkpoints(&handed)
        .with_pending_retry_channels(&pending);
    let foreign = keys[..4].iter().map(|id| id.get()).collect();
    let mut candidates = Default::default();
    insert_retry_candidates(&deps, &foreign, &mut candidates);
    assert_eq!(
        candidates.keys().copied().collect::<Vec<_>>(),
        [keys[4].get()],
        "retry sources cannot reintroduce transferred channels"
    );
}

#[tokio::test]
async fn i10742_guild_and_forum_lists_wait_for_a_discord_request_slot_pg() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    use adk_runtime::services::discord_http::admitted;
    use poise::serenity_prelude::{self as serenity, ChannelId, GuildId};
    use tokio::sync::Semaphore;

    use crate::config::decisions::DecisionsConfig;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::catch_up::o_threads::discovery_guilds;
    use crate::services::discord::decision_forums::resolve_or_create;

    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let serve = move |uri: axum::http::Uri| {
        seen.fetch_add(1, SeqCst);
        async move {
            let mut forum = serenity::GuildChannel::default();
            forum.id = ChannelId::new(700);
            forum.name = "decision".into();
            forum.kind = serenity::ChannelType::Forum;
            forum.parent_id = Some(ChannelId::new(600));
            let forums = if uri.path().ends_with("/channels") {
                vec![forum]
            } else {
                Vec::new()
            };
            axum::Json(forums)
        }
    };
    let app = axum::Router::new().fallback(axum::routing::any(serve));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = serenity::HttpBuilder::new("fixture")
        .proxy(origin)
        .ratelimiter_disabled(true)
        .build();
    let http = Arc::new(http);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;

    let (started, answers) = (Semaphore::new(0), Semaphore::new(0));
    let in_flight = (0..10).map(|_| {
        admitted(async {
            started.add_permits(1);
            answers.acquire().await.unwrap().forget();
        })
    });
    let lists = async {
        started.acquire_many(10).await.unwrap().forget();
        let (guild, category) = (GuildId::new(500), ChannelId::new(600));
        let config = DecisionsConfig::default();
        tokio::join!(
            discovery_guilds(&http, Vec::new()),
            resolve_or_create(&pool, &http, &config, guild, category, "decision", None),
        )
    };
    let release = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let sent_past_the_cap = requests.load(SeqCst);
        answers.add_permits(10);
        sent_past_the_cap
    };
    let (_, (_, forum), sent_past_the_cap) =
        tokio::join!(futures::future::join_all(in_flight), lists, release);

    assert_eq!(forum.unwrap().id, 700);
    assert_eq!(requests.load(SeqCst), 2);
    assert_eq!(sent_past_the_cap, 0);
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn blocked_input_says_it_will_run_and_runs_once_when_unblocked() {
    use crate::services::cluster::intake_turn::{IntakePromptOrigin, TurnKind};
    use crate::services::discord::router::{self, boot_probe};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let routing = |mode: &str| {
        crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "ADK_INTAKE_ROUTING_MODE",
            std::ffi::OsStr::new(mode),
        )
    };
    let fx = Fixture::new().await;
    let channel = ChannelId::new(7_651_400);
    let (old, input) = (id(1, 700), human(channel, id(2, 30)));
    fx.seed_checkpoint(channel, old);
    let (http, server, posts) = recording_agy_thread(7_651_401, channel).await;
    let deps = router::IntakeDeps {
        http: &http,
        cache: None,
        ctx_for_chained_dispatch: None,
        shared: &fx.shared,
        token: "fixture",
    };
    let request = router::IntakeRequest {
        intake_outbox_id: None,
        channel_id: channel,
        user_msg_id: input.id,
        source_message_ids: Vec::new(),
        busy_followup_retry_user_msg_id: input.id,
        request_owner: input.author.id,
        request_owner_name: "requester".into(),
        user_text: input.content.clone(),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: false,
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: TurnKind::Foreground,
        prompt_origin: IntakePromptOrigin::DiscordHuman,
        preserve_on_cancel: false,
    };
    let _blocked = routing("enforce");
    boot_probe::dispatch_boot_live_for_tests(&deps, request, || {})
        .await
        .unwrap();
    let notices = posts.lock().unwrap().clone();
    let refusals: Vec<_> = notices.iter().filter(|t| t.starts_with("⛔")).collect();
    assert_eq!(refusals.len(), 1, "{notices:?}");
    assert!(
        refusals[0].contains("다시 보내지 않으셔도 됩니다"),
        "the server runs this input itself: {notices:?}"
    );

    let api = StrictApi::new(&fx.shared)
        .with_history(channel, vec![own_reply(channel, old), input.clone()]);
    fx.sweep(&api).await;
    let queued = discord::mailbox_snapshot(&fx.shared, channel).await;
    assert_eq!(queued.intervention_queue.len(), 1);

    let _open = routing("disabled");
    let runs = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(tokio::sync::Notify::new());
    let _probe = boot_probe::boot_input_effect_probe_for_tests(runs.clone(), done);
    let take = || discord::mailbox_take_next_soft_intervention(&fx.shared, &fx.provider, channel);
    let taken = take().await;
    let head = taken.intervention.expect("the blocked input was kept");
    assert_eq!(head.message_id, input.id);
    let disposition = router::admit_queued_intake(
        &deps,
        fx.provider.clone(),
        channel,
        &head,
        head.author_id,
        "requester".into(),
        false,
        false,
        "blocked_input_test",
        taken.dispatch_lease,
    )
    .await;
    let router::QueuedAdmissionDisposition::Admitted(admitted) = disposition else {
        panic!("the unblocked input must be admitted");
    };
    router::finish_admitted_queued_intake(&deps, admitted)
        .await
        .unwrap();
    server.abort();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(
        take().await.intervention.is_none(),
        "it is queued only once"
    );
}

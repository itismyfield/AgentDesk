use super::*;
use crate::services::chat::catch_up::boot_catch_up_with_api;
use crate::services::chat::catch_up::scan_progress::{self as progress};
use crate::services::chat::outbound::channel::turn_io;
use crate::services::chat::recovery::boot::queued::register_candidates;
#[cfg(unix)]
use crate::services::chat::test_fixtures::GatewayEvent;

#[tokio::test(flavor = "current_thread")]
async fn restart_after_provider_change_resumes_at_the_channels_last_read_message() {
    let mut fx = Fixture::new().await;
    let channel = ChannelId::new(id(1, 3600).get());
    let (read, missed) = (id(2, 1800), id(3, 900));
    write_role_map(fx.root.path(), &fx.provider, channel);
    let first = StrictApi::new(&fx.shared).with_history(channel, vec![own_reply(channel, read)]);
    boot(&fx, &first, &gateway(&[(channel, Some(read))], &[])).await;
    assert_eq!(progress::read(channel), Some(read.get()));

    fx.provider = ProviderKind::Codex;
    write_role_map(fx.root.path(), &fx.provider, channel);
    fx.restart().await;
    #[cfg(unix)]
    let _host = chat::status::HostedReadyChannel::codex(channel.get());
    let next = StrictApi::new(&fx.shared).with_history(
        channel,
        vec![foreign_bot(channel, read), human(channel, missed)],
    );
    boot(&fx, &next, &gateway(&[(channel, Some(missed))], &[])).await;
    assert_phase1_read(&next, after(read), &[missed]);
    assert_eq!(accepted(&next), [missed.get()]);
}

#[tokio::test(flavor = "current_thread")]
async fn busy_channel_resumes_past_the_page_budget_without_losing_the_oldest_input() {
    let mut fx = Fixture::new().await;
    let channel = ChannelId::new(id(1, 3600).get());
    write_role_map(fx.root.path(), &fx.provider, channel);
    let ids: Vec<_> = (1..=221).map(|n| id(n, 1800 - n)).collect();
    let history = || {
        ids.iter()
            .map(|&mid| {
                if mid == ids[0] || mid == ids[220] {
                    human(channel, mid)
                } else {
                    own_reply(channel, mid)
                }
            })
            .collect()
    };
    let first = StrictApi::new(&fx.shared).with_history(channel, history());
    fx.sweep(&first).await;
    let through = progress::read(channel);
    fx.restart().await;
    let next = StrictApi::new(&fx.shared).with_history(channel, history());
    fx.sweep(&next).await;

    assert_eq!(accepted(&first), [ids[0].get()]);
    assert_eq!(through, Some(ids[199].get()));
    assert_phase1_read(&next, after(ids[199]), &[ids[200], ids[220]]);
    assert_eq!(accepted(&next), [ids[220].get()]);
    assert_eq!(progress::read(channel), Some(ids[220].get()));
}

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
    let arrivals = history.split_off(40);
    let api = arrivals.into_iter().fold(
        StrictApi::new(&fx.shared).with_history(channel, history),
        |api, message| api.arriving_at(1, message),
    );
    fx.sweep(&api).await;
    assert!(
        accepted(&api).is_empty(),
        "B arrives after the initial sweep"
    );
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
    assert_eq!(progress::read(channel), Some(before.get()));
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
    assert_eq!(progress::read(channel), Some(missed.get()));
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
    let shared = chat::discord_fixture::make_shared_data_for_tests();
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allow_all_users = true;
    }
    shared.last_message_ids.insert(channel, fresh.get());
    let api = StrictApi::new(&shared).with_history(
        channel,
        vec![own_reply(channel, old), human(channel, fresh)],
    );
    run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &fx.provider)).await;
    assert_phase1_read(&api, after(old), &[fresh]);
    assert_eq!(accepted(&api), vec![fresh.get()]);
}

async fn thread_binding_http(
    parent: ChannelId,
) -> (Arc<serenity::Http>, tokio::task::JoinHandle<()>) {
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

    (http, server)
}

#[tokio::test(flavor = "current_thread")]
async fn transferred_checkpoint_thread_is_retired_before_reading_history() {
    let fx = Fixture::new().await;
    let parent = ChannelId::new(8_808_100);
    write_role_map(fx.root.path(), &ProviderKind::Antigravity, parent);
    let (http, server) = thread_binding_http(parent).await;
    let channel = ChannelId::new(8_808_101);
    let checkpoint = id(1, 120);
    fx.seed_checkpoint(channel, checkpoint);
    let retry = new_retry_state(checkpoint.get());
    fx.shared.catch_up_retry_pending.insert(channel, retry);
    let mut api = StrictApi::new(&fx.shared).with_history(
        channel,
        vec![own_reply(channel, checkpoint), human(channel, id(2, 30))],
    );
    api.binding_http = Some(http);
    fx.retry_sweep(&api, channel).await;
    server.abort();
    assert!(api.enqueue_log().is_empty());
    assert!(api.fetch_log().is_empty());
    assert_eq!(fx.surfaces(channel), (None, None));
    assert_eq!(progress::read(channel), Some(checkpoint.get()));
    assert!(fx.pending(channel).is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn transferred_checkpoint_files_do_not_bypass_candidate_routing() {
    use super::super::super::{CatchUpChannelCandidate, o_threads};

    let fx = Fixture::new().await;
    let settings = fx.shared.settings.read().await;
    let foreign_parent = ChannelId::new(8_808_200);
    let thread = ChannelId::new(8_808_202);
    chat::session_runtime::remember_thread_parent_for_tests(thread, foreign_parent);
    chat::agentdesk_config::write_bindings_for_test(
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
        &chat::settings::list_registered_channel_bindings(),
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

    let shared = chat::discord_fixture::make_shared_data_for_tests();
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
    let mut deps = CatchUpDeps::new(&api, &shared, &provider).with_pending_retry_channels(&pending);
    deps.retry_checkpoints = &handed;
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
    use crate::services::chat::catch_up::o_threads::discovery_guilds;
    use crate::services::chat::decision_forums::resolve_or_create;

    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let (arrived, mut arrivals) = tokio::sync::mpsc::unbounded_channel();
    let serve = move |uri: axum::http::Uri| {
        seen.fetch_add(1, SeqCst);
        let _ = arrived.send(());
        async move {
            let mut forum = serenity::GuildChannel::default();
            forum.id = ChannelId::new(700);
            forum.guild_id = GuildId::new(500);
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
        let config = DecisionsConfig {
            quiet_categories: vec![category.to_string()],
            ..Default::default()
        };
        tokio::join!(
            discovery_guilds(&http, Vec::new()),
            resolve_or_create(
                &pool,
                &http,
                &config,
                guild,
                Some(category),
                "decision",
                None
            ),
        )
    };
    let release = async {
        assert!(
            tokio::time::timeout(Duration::from_secs(1), arrivals.recv())
                .await
                .is_err(),
            "a list request bypassed the occupied slots"
        );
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
fn live_request(input: &serenity::Message) -> chat::input::IntakeRequest {
    use crate::services::chat::input;
    use crate::services::cluster::intake_turn::{IntakePromptOrigin, TurnKind};

    input::IntakeRequest {
        intake_outbox_id: None,
        channel_id: ids::channel_id(input.channel_id),
        user_msg_id: ids::message_id(input.id),
        source_message_ids: Vec::new(),
        request_owner: ids::user_id(input.author.id),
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
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn blocked_input_says_it_will_run_and_runs_once_when_unblocked() {
    use crate::services::chat::input::{self, boot_probe};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fx = Fixture::new().await;
    let channel = ChannelId::new(7_651_400);
    let (old, input) = (id(1, 700), human(channel, id(2, 30)));
    fx.seed_checkpoint(channel, old);
    let (http, server, posts) = recording_thread(7_651_401, channel, None).await;
    let _rest = crate::services::chat::state::test_rest::install(http.clone());
    let deps = input::IntakeDeps {
        io: turn_io(&http),
        cache: None,
        ctx_for_chained_dispatch: None,
        shared: &fx.shared,
        token: "fixture",
    };
    let request = live_request(&input);
    let _blocked = fx.root.set_value("ADK_INTAKE_ROUTING_MODE", "enforce");
    boot_probe::dispatch_boot_live_for_tests(&deps, request, || {})
        .await
        .unwrap();
    let notices = posts.lock().unwrap().clone();
    let held: Vec<_> = notices
        .iter()
        .filter(|t| t.contains("준비되면 자동으로 전달해요."))
        .collect();
    assert_eq!(held.len(), 1, "{notices:?}");
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        held[0].contains("/clear로 지운 글만 다시 보내 주세요."),
        "the server runs this input itself: {notices:?}"
    );

    let api = StrictApi::new(&fx.shared)
        .with_history(channel, vec![own_reply(channel, old), input.clone()]);
    fx.sweep(&api).await;
    let queued =
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&fx.shared, channel)
            .await;
    assert_eq!(queued.len(), 1);

    let _open = fx.root.set_value("ADK_INTAKE_ROUTING_MODE", "disabled");
    let runs = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(tokio::sync::Notify::new());
    let _probe = boot_probe::boot_input_effect_probe_for_tests(runs.clone(), done.clone());
    let _ready = crate::services::chat::status::HostedReadyChannel::claude(channel.get());
    let token = &fx.shared.http.cached_bot_token;
    token.set("fixture".into()).unwrap();
    crate::services::chat::input::wake_installed_owner(&fx.shared, channel).await;
    tokio::time::timeout(Duration::from_secs(5), done.notified())
        .await
        .unwrap();
    crate::test_support::wait::poll_within(
        async || {
            crate::services::chat::catch_up::fixtures::queued_items_for_tests(&fx.shared, channel)
                .await
                .is_empty()
                .then_some(())
                .ok_or_else(|| "owner has not settled input".into())
        },
        Duration::from_secs(5),
        "actual owner settled",
    )
    .await
    .unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    let sweep = StrictApi::new(&fx.shared)
        .with_history(channel, vec![own_reply(channel, old), input.clone()]);
    fx.sweep(&sweep).await;
    assert!(
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&fx.shared, channel)
            .await
            .is_empty()
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    server.abort();
}

#[cfg(unix)]
pub async fn restart_forwards_registered_thread_history_once_in_order_pg(handle: GatewayEvent) {
    use crate::db::dispatched_sessions::hosted_execution::{external, test_support};
    use crate::db::intake_outbox as outbox;
    use crate::domain::channel::ChannelInfo;
    use crate::services::chat::recovery::boot::owner_execution;
    use crate::services::cluster::intake_router_hook::owner_record::{
        OwnerIdentity, cleanup, snapshot,
    };
    use crate::services::tui_o::{channel_policy::BootChannels, cutover};
    use crate::test_support::wait::poll_within;

    for (parent, provider, live, late) in [
        (8_620_530, ProviderKind::Claude, true, false),
        (8_620_540, ProviderKind::Codex, true, false),
        (8_620_510, ProviderKind::Claude, false, false),
        (8_620_520, ProviderKind::Claude, false, true),
    ] {
        let mut fx = Fixture::new().await;
        let _instance = fx.root.set_value("AGENTDESK_INSTANCE_ID", "mac-a");
        fx.provider = provider;
        let name = fx.provider.as_str();
        let channel = ChannelId::new(parent + 1);
        let nodes = snapshot::tests::Fixture::new(&parent.to_string()).await;
        let pool = &nodes.pool;
        nodes
            .home(
                &OwnerIdentity::new(name, &parent.to_string()),
                Some("mac-b"),
            )
            .await;
        fx.shared =
            chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut fx.shared).unwrap().provider = fx.provider.clone();
        fx.shared.settings.write().await.owner_user_id = Some(OWNER_ID);
        fx.shared.settings.write().await.allow_all_users = true;
        fx.shared
            .http
            .cached_bot_token
            .set("fixture".into())
            .unwrap();
        let bot = live.then_some(chat::test_fixtures::BOT_ID);
        let (http, server, _) = recording_thread(parent, channel, bot).await;
        let _rest = chat::state::test_rest::install(http.clone());
        let mut owner = test_support::owner(&channel.to_string());
        owner.provider = name.into();
        owner.owner_node = "mac-b".into();
        owner.discord_token_hash = fx.shared.token_hash.clone();
        let mut tx = pool.begin().await.unwrap();
        external::register(
            &mut tx,
            &owner,
            "remote:thread",
            "/work",
            "native-thread",
            async { Ok(()) },
        )
        .await
        .unwrap()
        .unwrap();
        tx.commit().await.unwrap();
        let config = serde_json::from_value(serde_json::json!({
            "server": {}, "cluster": {"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-a"},
            "agents":[{"id":"custody-agent","name":"fixture","channels":{(name):{"id":parent.to_string(),"runtime":"tui"}}}],
            "tui_o":{"writer":{"all_tui":true}}
        })).unwrap();
        let _boot = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
        assert!(cutover::record_thread_child(&ChannelInfo::thread_for_test(
            channel.get(),
            parent
        )));
        let discover = || {
            owner_execution::refresh_on(&fx.provider, Some(pool), |channel| {
                chat::queue::input_owner::closed::wake_waiting_owner(&fx.shared, channel)
            })
        };
        let claim = || outbox::claim_pending_for_target(pool, "mac-b", name, "worker");
        let logs = LogWriter::capture();
        if !late {
            discover().await;
        }
        let (old, first, second) = (id(1, 90), id(2, 40), id(3, 30));
        fx.seed_checkpoint(channel, old);
        let api = StrictApi::new(&fx.shared).with_history(
            channel,
            vec![
                own_reply(channel, old),
                human(channel, first),
                human(channel, second),
            ],
        );
        let cache = gateway(&[], &[(channel, Some(second))]);
        let recover = boot_catch_up_with_api(
            &http,
            &cache,
            &fx.shared,
            &fx.provider,
            register_candidates,
            &api,
            std::future::ready(()),
        );
        if live {
            use chat::terminal::relay_e2e::discord_mock;
            use chat::test_fixtures::gateway_context_for_test;
            write_role_map(fx.root.path(), &fx.provider, parent.into());
            fx.shared.settings.write().await.allowed_channel_ids = vec![parent];
            let (_, url, gateway) =
                discord_mock::start(discord_mock::DiscordMockState::new()).await;
            let ctx = gateway_context_for_test(http.clone(), url).await;
            let data = chat::Data {
                shared: fx.shared.clone(),
                token: "fixture".into(),
                provider: fx.provider.clone(),
            };
            for (message, status) in [(first, "offline"), (second, "online")] {
                sqlx::query("UPDATE worker_nodes SET status=$1 WHERE instance_id='mac-b'")
                    .bind(status)
                    .execute(pool)
                    .await
                    .unwrap();
                let mut new_message = human(channel, message);
                new_message.guild_id = Some(serenity::GuildId::new(42));
                let event = serenity::FullEvent::Message { new_message };
                let send = handle(&ctx, &event, &data);
                tokio::time::timeout(Duration::from_secs(5), send)
                    .await
                    .expect("a standalone bound thread has no parent starter to wait for")
                    .unwrap();
                if status == "offline" {
                    assert!(claim().await.unwrap().is_none());
                }
            }
            gateway.abort();
            use chat::finish::test_support::native_turn::exit_notices;
            let notices = exit_notices(pool, channel.get()).await;
            assert!(notices.iter().any(|s| s.contains("컴퓨터")), "{notices:?}");
            assert!(notices.iter().any(|s| s.contains("원래 창")), "{notices:?}");
        } else {
            recover.await;
            assert_eq!(accepted(&api), [first.get(), second.get()]);
        }
        if late {
            assert!(claim().await.unwrap().is_none());
            discover().await;
        }
        let started = std::time::Instant::now();
        let time_left = || Duration::from_secs(5).saturating_sub(started.elapsed());
        for expected in [first, second] {
            cleanup::advance_pending(pool, name).await.unwrap();
            let receive = async || {
                claim().await.unwrap().ok_or_else(|| {
                    format!("{name} thread {channel} missing {expected}, live={live} late={late}")
                })
            };
            let row = poll_within(receive, time_left(), "remote thread delivery")
                .await
                .unwrap();
            assert_eq!(row.channel_id, channel.to_string());
            assert_eq!(row.user_msg_id, expected.to_string());
            assert_eq!(row.user_text, human(channel, expected).content);
            assert!(outbox::mark_accepted(pool, row.id, "worker").await.unwrap());
            assert!(outbox::mark_spawned(pool, row.id, "worker").await.unwrap());
            assert!(outbox::mark_done(pool, row.id, "worker").await.unwrap());
        }
        let drained = poll_within(
            async || {
                let remaining = chat::mailbox_snapshot(&fx.shared, channel)
                    .await
                    .queue_depth();
                (remaining == 0)
                    .then_some(())
                    .ok_or_else(|| format!("{remaining} inputs still at gateway"))
            },
            time_left(),
            "gateway queue drain",
        )
        .await;
        assert!(drained.is_ok(), "late={late} {drained:?} {}", logs.finish());
        run_catch_up_sweep(CatchUpDeps::new(&api, &fx.shared, &fx.provider)).await;
        cleanup::advance_pending(pool, name).await.unwrap();
        assert!(claim().await.unwrap().is_none());
        server.abort();
        nodes.finish().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn released_thread_recovers_only_unanswered_input_after_a_remote_followup_pg() {
    use crate::config::TestEnvVarGuard;
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, external, test_support};
    use crate::services::chat::finish::test_support::native_turn as turn;
    use crate::services::chat::outbound::bot_http::test_outbound;
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    use crate::services::cluster::intake_router_hook::owner_record::{OwnerIdentity, plan};
    use serde_json::json;

    let mut fx = Fixture::new().await;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = id(1, 900).get();
    let thread = ChannelId::new(channel);
    let raw = thread.to_string();
    let (first, second, missed) = (id(2, 120), id(3, 100), id(6, 30));
    {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        let _worker_root =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", &path);
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&path).unwrap();
        let worker = turn::r3_boot(&path, &authority, &pool, 1);
        worker
            .turn_view_reconciler
            .record_test_reactions(test_outbound(Arc::new(serenity::Http::new(""))));
        let mut owner = test_support::owner(&raw);
        owner.discord_token_hash = worker.token_hash.clone();
        owner.runtime_root = path.display().to_string();
        owner.logical_key = "fixture-pane".into();
        let session = "worker:thread";
        let mut tx = pool.begin().await.unwrap();
        external::register(&mut tx, &owner, session, "/work", "native", async {
            Ok(())
        })
        .await
        .unwrap()
        .unwrap();
        tx.commit().await.unwrap();

        let bound = test_support::record(&owner, turn::NONCE, HostedState::Bound);
        let hosted = Some(test_support::wire(&bound));
        test_support::seed_session_row_hashed(&pool, session, channel, &worker.token_hash, hosted)
            .await;
        let target = turn::target(&path, &owner.logical_key, turn::NONCE);
        let file = path.join("runtime/input.json");
        let (input, _, _) =
            turn::effect_fixture_at(&worker, &file, channel, first.get(), true, target).await;
        turn::b2b_active(&input, &worker).await;
        let mut log = turn::primary_rows(&input, false);
        let mut capture = turn::SupplyCapture::new(&input, &path.join("writer"), true);
        capture.poll(&worker).await;
        let mut source = input.ticket.source.clone().unwrap();
        source.offset = log.metadata().unwrap().len();
        let (attempt, key) =
            turn::reserve_receipt(&worker, channel, second.get(), &source, "follow up", false)
                .await;
        turn::r3_keyed(&worker, channel, &attempt, &key).await;
        let (prompt, answer, close) = (
            turn::user("next", "follow up"),
            turn::answer("reply", "second answer"),
            turn::CLOSE,
        );
        writeln!(log, "{close}\n{prompt}\n{answer}\n{close}").unwrap();
        capture.poll(&worker).await;
        capture.poll(&worker).await;
        while let Some(piece) = capture.owed.pop_front() {
            capture.writer.deliver(&piece).await;
        }
        let replies = capture.posts.to(channel).join(" ");
        assert!(
            replies.contains("the native answer") && replies.contains("second answer"),
            "{replies}"
        );
        external::request_release(&pool, &raw).await.unwrap();
        assert!(
            plan::release_thread(&pool, OwnerIdentity::new("claude", &raw), "released")
                .await
                .unwrap()
        );
    }

    fx.shared = chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    fx.shared.settings.write().await.owner_user_id = Some(OWNER_ID);
    fx.shared.settings.write().await.allow_all_users = true;
    let parent = channel - 1;
    write_role_map(fx.root.path(), &fx.provider, ChannelId::new(parent));
    fx.seed_checkpoint(thread, id(1, 200));
    let archived = json!({"id":thread.to_string(),"type":11,"parent_id":parent.to_string(),
        "guild_id":"42","name":"thread","thread_metadata":{"archived":true,"locked":false,
        "auto_archive_duration":60,"archive_timestamp":chrono::Utc::now()}});
    let discord =
        MockDiscord::start_with(Arc::new(move |_, _| Some((200, archived.clone())))).await;
    let _rest = chat::state::test_rest::install(discord.http.clone());
    let mut api = StrictApi::new(&fx.shared).with_history(
        thread,
        vec![
            discord_message(thread, first, HUMAN_ID, false, turn::FRAME),
            discord_message(thread, second, HUMAN_ID, false, "follow up"),
            own_reply(thread, id(4, 80)),
            own_reply(thread, id(5, 70)),
        ],
    );
    api.binding_http = Some(discord.http.clone());
    fx.sweep(&api).await;
    assert!(fetched(&api).contains(&thread));
    assert_eq!(api.enqueue_log(), []);
    assert!(discord.every_write().is_empty());

    let api = api.with_history(thread, vec![human(thread, missed)]);
    fx.sweep(&api).await;
    pool.close().await;
    db.drop().await;
    assert_eq!(api.enqueue_log(), [(missed.get(), true, None)]);
}

#[cfg(unix)]
async fn retired_external_thread(pool: &sqlx::PgPool, thread: ChannelId) {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};

    let raw = thread.to_string();
    let nonce = format!("{thread:0>32}");
    let root = crate::config::runtime_root().unwrap();
    let sid = uuid::Uuid::new_v4().to_string();
    let transcript = root.join(format!("{sid}.jsonl"));
    std::fs::write(&transcript, "{}\n").unwrap();
    let mut owner = test_support::owner(&raw);
    owner.runtime_root = root.display().to_string();
    owner.logical_key = format!("AgentDesk-claude-ops-t{raw}");
    let retired = test_support::record(&owner, &nonce, HostedState::Retired);
    let record = test_support::externally_owned(&retired, &transcript, &sid);
    test_support::insert_session(pool, &record).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn permanently_refused_input_is_told_once_and_not_recovered_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::domain::channel::ChannelInfo;
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::chat::input::{self, boot_probe};
    use crate::services::cluster::attachment_transfer::uploads::{
        AttachmentMessageIdentity, StagedBundle, Upload,
    };
    use crate::services::tui_o::{cutover, ownership::execution};

    let mut fx = Fixture::new().await;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let restart = async || {
        let shared =
            chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allow_all_users = true;
        drop(settings);
        shared
    };
    fx.shared = restart().await;
    let _enforce = fx.root.set_value("ADK_INTAKE_ROUTING_MODE", "enforce");
    let [unbound, unrecorded, attachment] = [1, 2, 3].map(|n| ChannelId::new(8_620_100 + n));
    retired_external_thread(&pool, unbound).await;
    retired_external_thread(&pool, unrecorded).await;
    let unwritable = done_ledger::ledger_path(&fx.provider, unrecorded.get()).unwrap();
    std::fs::create_dir_all(unwritable).unwrap();

    let parent = 8_620_100;
    let boot = cutover::test_override::force_channels(&[(parent, ClaudeTui)]);
    let thread = ChannelInfo::thread_for_test(unbound.get(), parent);
    assert!(cutover::record_thread_child(&thread));
    let observation = execution::read_observation(&pool, "claude", unbound.get(), "local").await;
    cutover::boot_snapshot()
        .unwrap()
        .install_execution_observation(unbound.get(), observation);
    let (http, server, posts) = recording_thread(parent, unbound, None).await;
    let _rest = crate::services::chat::state::test_rest::install(http.clone());
    let deps = input::IntakeDeps {
        io: turn_io(&http),
        cache: None,
        ctx_for_chained_dispatch: None,
        shared: &fx.shared,
        token: "fixture",
    };
    let (old, told_unrecorded) = (id(1, 700), id(4, 30));
    for channel in [unbound, unrecorded, attachment] {
        fx.seed_checkpoint(channel, old);
    }
    let mut history = Vec::new();
    let unbound_notice = "대화 연결이 끊겼어요. 채널에 다시 쓰거나 연결을 복구해 주세요.";
    for (channel, message, refusal) in [
        (unbound, id(2, 40), unbound_notice),
        (unbound, id(3, 30), unbound_notice),
        (unrecorded, told_unrecorded, unbound_notice),
        (
            attachment,
            id(5, 30),
            "파일 크기와 보관 기한을 확인하고 원본을 다시 첨부해 주세요.",
        ),
    ] {
        let input = human(channel, message);
        let missing = Upload::Staged(StagedBundle {
            staged_attachment: AttachmentMessageIdentity {
                provider: "claude".into(),
                channel_id: channel.to_string(),
                user_msg_id: message.to_string(),
            },
            source_count: 1,
            digest: [0; 32],
        });
        let uploads = Vec::from_iter((channel == attachment).then_some(missing));
        posts.lock().unwrap().clear();
        let mut finished = false;
        boot_probe::dispatch_boot_payload_for_tests(&deps, live_request(&input), uploads, || {
            finished = true
        })
        .await
        .unwrap();
        let notices = posts.lock().unwrap().clone();
        if channel == unbound {
            assert!(finished, "refused message left unread: {notices:?}");
            assert!(
                !chat::mailbox_snapshot(&fx.shared, channel)
                    .await
                    .holds_input()
            );
        }
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(notices[0], refusal, "{notices:?}");
        history.push(input);
    }
    let lost = human(unbound, id(6, 20));
    for (status, code, gone) in [
        (403, 50001, false),
        (404, 10008, false),
        (500, 10003, false),
        (404, 10003, true),
    ] {
        use chat::test_fixtures::discord_http::MockDiscord;
        let error = serde_json::json!({"code":code,"message":"Unknown Channel"});
        let mock =
            MockDiscord::start_with(Arc::new(move |_, _| Some((status, error.clone())))).await;
        let _failed = chat::state::test_rest::install(mock.http.clone());
        let mut finished = false;
        boot_probe::dispatch_boot_live_for_tests(&deps, live_request(&lost), || finished = true)
            .await
            .unwrap();
        assert_eq!(finished, gone, "HTTP {status} Discord {code}");
    }
    history.push(lost);
    drop(boot);
    fx.shared = restart().await;
    posts.lock().unwrap().clear();
    let deps = input::IntakeDeps {
        shared: &fx.shared,
        io: turn_io(&http),
        cache: None,
        ctx_for_chained_dispatch: None,
        token: "fixture",
    };
    let mut api = StrictApi::new(&fx.shared);
    for input in history {
        let channel = ids::channel_id(input.channel_id);
        if channel == unbound {
            let request = live_request(&input);
            boot_probe::dispatch_boot_payload_for_tests(&deps, request, Vec::new(), || {})
                .await
                .unwrap();
        }
        api = api.with_history(channel, vec![input]);
    }
    fx.sweep(&api).await;

    server.abort();
    assert_eq!(
        accepted(&api),
        [told_unrecorded.get()],
        "only the refusal the ledger could not record is recovered"
    );
    assert!(posts.lock().unwrap().is_empty());
    pool.close().await;
    db.drop().await;
}

pub(super) fn gateway(
    channels: &[(ChannelId, Option<MessageId>)],
    threads: &[(ChannelId, Option<MessageId>)],
) -> serenity::cache::Cache {
    let listed = |kind: u8, entries: &[(ChannelId, Option<MessageId>)]| {
        entries
            .iter()
            .map(|(channel, last)| {
                serde_json::json!({
                    "id": channel.to_string(), "guild_id": "42000", "type": kind,
                    "name": "listed", "position": 0, "permission_overwrites": [],
                    "last_message_id": last.map(|id| id.to_string()),
                })
            })
            .collect::<Vec<_>>()
    };
    let mut guild = serde_json::to_value(serenity::model::guild::Guild::default()).unwrap();
    guild["id"] = serde_json::json!("42000");
    guild["channels"] = listed(0, channels).into();
    guild["threads"] = listed(11, threads).into();
    let mut event: serenity::model::event::GuildCreateEvent =
        serde_json::from_value(guild).unwrap();
    let cache = serenity::cache::Cache::new();
    cache.update(&mut event);
    cache
}

async fn boot(fx: &Fixture, api: &StrictApi, gateway: &serenity::cache::Cache) {
    let http = Arc::new(serenity::Http::new("Bot test-token"));
    let restored = std::future::ready(());
    boot_catch_up_with_api(
        &http,
        gateway,
        &fx.shared,
        &fx.provider,
        register_candidates,
        api,
        restored,
    )
    .await;
}

fn fetched(api: &StrictApi) -> HashSet<ChannelId> {
    api.fetch_log().into_iter().map(|entry| entry.0).collect()
}

async fn settled_channels(
    provider: ProviderKind,
    channels: &[ChannelId],
) -> (Fixture, MessageId, MessageId) {
    let mut fx = Fixture::new().await;
    fx.provider = provider;
    fx.restart().await;
    let (first, last) = (id(1, 200), id(2, 100));
    let mut api = StrictApi::new(&fx.shared);
    for &channel in channels {
        fx.seed_checkpoint(channel, first);
        api = api.with_history(
            channel,
            vec![own_reply(channel, first), own_reply(channel, last)],
        );
    }
    boot(&fx, &api, &gateway(&[], &[])).await;
    assert_eq!(fetched(&api), channels.iter().copied().collect());
    fx.restart().await;
    (fx, first, last)
}

#[tokio::test(flavor = "current_thread")]
async fn restart_fetches_only_channels_whose_gateway_number_moved_or_is_missing() {
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let [idle, thread, changed, moved_thread, unnumbered] =
            [1, 2, 3, 4, 5].map(|n| ChannelId::new(10_968_000 + n));
        let all = [idle, thread, changed, moved_thread, unnumbered];
        let (fx, first, last) = settled_channels(provider, &all).await;
        let (missed, missed_in_thread) = (id(3, 40), id(4, 30));
        let mut api = StrictApi::new(&fx.shared);
        for channel in all {
            api = api.with_history(
                channel,
                vec![own_reply(channel, first), own_reply(channel, last)],
            );
        }
        api = api
            .with_history(changed, vec![human(changed, missed)])
            .with_history(moved_thread, vec![human(moved_thread, missed_in_thread)]);
        let gateway = gateway(
            &[
                (idle, Some(last)),
                (changed, Some(missed)),
                (unnumbered, None),
            ],
            &[(thread, Some(last)), (moved_thread, Some(missed_in_thread))],
        );

        boot(&fx, &api, &gateway).await;

        assert_eq!(
            fetched(&api),
            HashSet::from([changed, moved_thread, unnumbered])
        );
        let mut inputs = accepted(&api);
        inputs.sort_unstable();
        assert_eq!(inputs, [missed.get(), missed_in_thread.get()]);
        assert!(!fx.shared.channel_restart_recovery_pending(idle));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn restart_recovers_thread_input_while_another_channel_waits_for_discord() {
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use tokio::sync::oneshot;
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        let [slow, thread] = [8_471_201, 8_471_202].map(ChannelId::new);
        let (fx, _, last) = settled_channels(provider, &[slow, thread]).await;
        let (a, b) = (id(3, 40), id(4, 30));
        let api = StrictApi::new(&fx.shared)
            .with_history(slow, vec![own_reply(slow, last), human(slow, a)])
            .with_history(thread, vec![own_reply(thread, last), human(thread, b)]);
        let (entered, blocked) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        *api.before_fetch.lock().unwrap() = Some((
            slow,
            Box::pin(async move {
                entered.send(()).unwrap();
                await_within(resume, WAIT_CAP).await.unwrap();
            }),
        ));
        let cache = gateway(&[], &[(thread, None)]);
        let verify = async {
            await_within(blocked, WAIT_CAP).await.unwrap();
            poll_within(
                async || {
                    (accepted(&api) == [b.get()])
                        .then_some(())
                        .ok_or_else(|| "thread input still waiting".into())
                },
                std::time::Duration::from_secs(3),
                "independent thread recovery",
            )
            .await
            .unwrap();
            release.send(()).unwrap();
        };
        tokio::join!(boot(&fx, &api, &cache), verify);
        let mut recovered = accepted(&api);
        recovered.sort_unstable();
        assert_eq!(recovered, [a.get(), b.get()]);
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn periodic_sweeps_read_only_new_gateway_messages_and_recover_each_once() {
    use chat::terminal::relay_e2e::discord_mock;
    use chat::test_fixtures::{LogSink, gateway_context_for_test};
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let [channel, thread] = [8_620_501, 8_620_502].map(ChannelId::new);
        let (fx, _, last) = settled_channels(provider, &[channel, thread]).await;
        let (offline, dropped) = (id(3, 50), id(4, 1));
        let api = StrictApi::new(&fx.shared)
            .with_history(channel, vec![own_reply(channel, last)])
            .with_history(thread, vec![human(thread, offline)])
            .arriving_at(2, human(channel, dropped));
        let cache = Arc::new(gateway(
            &[(channel, Some(last))],
            &[(thread, Some(offline))],
        ));
        let (_, url, server) = discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let mut ctx =
            gateway_context_for_test(Arc::new(serenity::Http::new("Bot test-token")), url).await;
        ctx.cache = cache.clone();
        fx.shared
            .http
            .gateway
            .set(chat::outbound::bot_http::connection(ctx))
            .unwrap();
        let log = LogSink::default();
        crate::logging::test_capture::pin_callsite_interest();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(log.clone())
            .finish();
        let _capture = tracing::subscriber::set_default(subscriber);
        boot(&fx, &api, &cache).await;
        let sweep =
            || chat::catch_up::catch_up_missed_messages_with_api(&api, &fx.shared, &fx.provider);
        sweep().await;
        assert_eq!(
            api.fetch_log(),
            [(thread, after(last), vec![offline.get()])]
        );
        assert_eq!(accepted(&api), [offline.get()]);

        let announce = |mut message: serenity::Message| {
            message.guild_id = Some(serenity::GuildId::new(42000));
            let mut event: serenity::model::event::MessageCreateEvent =
                serde_json::from_value(serde_json::to_value(message).unwrap()).unwrap();
            cache.update(&mut event);
        };
        announce(human(channel, dropped));
        sweep().await;
        assert_eq!(api.fetch_log().len(), 2);
        assert_eq!(accepted(&api), [offline.get()]);
        sweep().await;
        assert_eq!(accepted(&api), [offline.get(), dropped.get()]);
        sweep().await;
        assert_eq!(
            api.fetch_log(),
            [
                (thread, after(last), vec![offline.get()]),
                (channel, after(last), Vec::new()),
                (channel, after(last), vec![dropped.get()]),
            ]
        );
        assert_eq!(accepted(&api), [offline.get(), dropped.get()]);

        let replies: Vec<_> = (1..=51)
            .map(|n| own_reply(channel, MessageId::new(dropped.get() + n)))
            .collect();
        announce(replies.last().unwrap().clone());
        let mut busy = StrictApi::new(&fx.shared).with_history(channel, replies);
        busy.fetch_failure = Some("503 Service Unavailable".into());
        chat::catch_up::catch_up_missed_messages_with_api(&busy, &fx.shared, &fx.provider).await;
        busy.fetch_failure = None;
        chat::catch_up::catch_up_missed_messages_with_api(&busy, &fx.shared, &fx.provider).await;
        server.abort();
        assert_eq!(busy.fetch_log().len(), 2);
        let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        let summaries: Vec<_> = log
            .lines()
            .filter(|line| line.contains("periodic catch-up sweep"))
            .map(|line| {
                let count = |key: &str| {
                    line.split_ascii_whitespace()
                        .find_map(|field| field.strip_prefix(key))
                        .unwrap_or_else(|| panic!("missing {key} in {line}"))
                        .parse::<usize>()
                        .unwrap()
                };
                (count("read_requests="), count("skipped="))
            })
            .collect();
        assert_eq!(summaries, [(0, 2), (1, 1), (1, 1), (0, 2), (1, 1), (2, 1)]);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn periodic_sweeps_skip_archived_threads_until_reopened_and_keep_unlisted_channels() {
    let [parent, thread, unlisted] = [8_620_511, 8_620_512, 8_620_513].map(ChannelId::new);
    let (fx, _, last) = settled_channels(ProviderKind::Claude, &[parent, thread, unlisted]).await;
    write_role_map(fx.root.path(), &fx.provider, parent);
    let (http, server) = thread_binding_http(parent).await;
    assert_eq!(
        chat::resolve_runtime_channel_binding_status(&turn_io(&http), &fx.provider, thread).await,
        RuntimeChannelBindingStatus::Owned
    );
    server.abort();
    let mut failed = StrictApi::new(&fx.shared);
    failed.fetch_failure = Some("503 Service Unavailable".into());
    let listed = gateway(&[(parent, Some(last)), (unlisted, Some(last))], &[]);
    boot(&fx, &failed, &listed).await;
    assert_eq!(*failed.bindings.lock().unwrap(), [thread]);

    let cache = gateway(&[(parent, Some(last))], &[]);
    let (archived, missed) = (id(3, 50), id(4, 30));
    let api = StrictApi::new(&fx.shared)
        .with_history(unlisted, vec![own_reply(unlisted, last)])
        .with_history(
            thread,
            vec![own_reply(thread, last), human(thread, archived)],
        )
        .arriving_at(2, human(thread, missed));
    let sweep = || async {
        let pending = chat::catch_up::collect_catch_up_retry_pending_channels(&fx.shared);
        let mut deps = CatchUpDeps::new(&api, &fx.shared, &fx.provider);
        deps.gateway = Some(&cache);
        run_catch_up_sweep(deps.with_pending_retry_channels(&pending)).await;
    };
    sweep().await;
    assert_eq!(fetched(&api), HashSet::from([thread, unlisted]));
    assert!(
        api.fetch_log()
            .contains(&(thread, after(last), vec![archived.get()]))
    );
    assert_eq!(accepted(&api), [archived.get()]);
    sweep().await;
    assert_eq!(api.fetch_log().len(), 3);
    assert_eq!(api.fetch_log()[2], (unlisted, after(last), Vec::new()));
    assert_eq!(accepted(&api), [archived.get()]);
    let mut opened: serenity::model::event::ThreadUpdateEvent =
        serde_json::from_value(serde_json::json!({
            "id": thread.to_string(), "guild_id": "42000", "parent_id": parent.to_string(),
            "name": "reopened", "type": 11, "position": 0, "permission_overwrites": [],
            "last_message_id": missed.to_string()
        }))
        .unwrap();
    cache.update(&mut opened);
    sweep().await;
    sweep().await;
    assert_eq!(
        api.fetch_log()
            .iter()
            .filter(|(ch, _, _)| *ch == thread)
            .count(),
        2
    );
    assert_eq!(accepted(&api), [archived.get(), missed.get()]);
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn boot_uses_the_authenticated_ready_bot_without_an_extra_rest_lookup() {
    let channel = ChannelId::new(8_620_504);
    let (fx, _, last) = settled_channels(ProviderKind::Claude, &[channel]).await;
    let fresh = id(3, 40);
    let api = StrictApi::new(&fx.shared).with_history(
        channel,
        vec![own_reply(channel, last), human(channel, fresh)],
    );
    *api.before_scan.lock().unwrap() = Some(Box::pin(async {
        panic!("an authenticated READY user must not require another GET current user");
    }));
    let cache = serenity::cache::Cache::new();
    let mut ready: serenity::ReadyEvent = serde_json::from_value(serde_json::json!({
        "v": 10,
        "user": crate::services::chat::test_fixtures::discord_user_json(CURRENT_BOT_ID, "catch-up-bot", true),
        "guilds": [],
        "session_id": "catch-up-8620",
        "resume_gateway_url": "wss://example.invalid",
        "shard": [0, 1],
        "application": {"id": CURRENT_BOT_ID.to_string(), "flags": 0}
    })).unwrap();
    cache.update(&mut ready);
    boot(&fx, &api, &cache).await;
    assert_eq!(accepted(&api), [fresh.get()]);
}

#[tokio::test(flavor = "current_thread")]
async fn restart_rescans_when_progress_is_damaged_a_retry_is_owed_or_the_last_boot_failed() {
    let [damaged, owed, limited] = [1, 2, 3].map(|n| ChannelId::new(10_968_100 + n));
    let (mut fx, first, last) =
        settled_channels(ProviderKind::Claude, &[damaged, owed, limited]).await;
    let missed = id(3, 40);
    let progress = checkpoint_path(fx.root.path(), &fx.provider, damaged)
        .with_file_name(format!("{damaged}.sweep.json"));
    assert_eq!(progress::read(damaged), Some(last.get()));
    std::fs::write(progress, "{").unwrap();
    let gateway = gateway(
        &[
            (damaged, Some(last)),
            (owed, Some(last)),
            (limited, Some(missed)),
        ],
        &[],
    );
    let mut refused = StrictApi::new(&fx.shared);
    refused.fetch_failure = Some("429 Too Many Requests".into());
    boot(&fx, &refused, &gateway).await;
    assert!(accepted(&refused).is_empty());

    fx.restart().await;
    fx.shared
        .catch_up_retry_pending
        .insert(owed, new_retry_state(first.get()));
    let mut api = StrictApi::new(&fx.shared);
    for channel in [damaged, owed, limited] {
        api = api.with_history(
            channel,
            vec![own_reply(channel, first), own_reply(channel, last)],
        );
    }
    let api = api.with_history(limited, vec![human(limited, missed)]);
    boot(&fx, &api, &gateway).await;

    assert_eq!(fetched(&api), HashSet::from([damaged, owed, limited]));
    assert_eq!(accepted(&api), [missed.get()]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_fully_read_quiet_channel_is_read_again_only_after_a_new_message() {
    let [trimmed, emptied, blank] = [1, 2, 3].map(|n| ChannelId::new(8_620_300 + n));
    let all = [trimmed, emptied, blank];
    let (mut fx, first, last) = settled_channels(ProviderKind::Claude, &[trimmed]).await;
    fx.seed_checkpoint(emptied, first);
    write_role_map(fx.root.path(), &fx.provider, blank);
    let deleted = id(3, 60);
    let history = [own_reply(trimmed, first), own_reply(trimmed, last)];
    let quiet = gateway(
        &[(trimmed, Some(deleted)), (blank, None)],
        &[(emptied, Some(deleted))],
    );
    for expected in [HashSet::from(all), HashSet::new()] {
        let api = StrictApi::new(&fx.shared).with_history(trimmed, history.to_vec());
        boot(&fx, &api, &quiet).await;
        assert_eq!(fetched(&api), expected);
        assert!(accepted(&api).is_empty());
        fx.restart().await;
    }

    let missed = [id(4, 40), id(5, 30), id(6, 20)];
    let mut api = StrictApi::new(&fx.shared).with_history(trimmed, history.to_vec());
    for (channel, message) in all.into_iter().zip(missed) {
        api = api.with_history(channel, vec![human(channel, message)]);
    }
    let moved = gateway(
        &[(trimmed, Some(missed[0])), (blank, Some(missed[2]))],
        &[(emptied, Some(missed[1]))],
    );
    boot(&fx, &api, &moved).await;

    let mut inputs = accepted(&api);
    inputs.sort_unstable();
    assert_eq!(inputs, missed.map(MessageId::get));
}

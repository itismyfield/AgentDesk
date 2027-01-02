use super::thread_child_tests::{booted, install, stored, stored_threads};
use super::*;
use crate::services::chat::dl_turn_finalizer_unix_test_host::native_root_tests::{
    bound_thread_exchange, reserve_bound_input,
};
use crate::services::chat::outbound::bot_http;
use crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_thread_sessions_retiring_pg;
use crate::services::session_host::SessionPresence;
use crate::services::tui_o::store::thread_children::ChildStore;

async fn stale_thread_row(pool: &sqlx::PgPool, key: &str, child: u64) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedState,
        test_support::{TOKEN, owner, record, wire},
    };
    sqlx::query(
        "INSERT INTO sessions (
             session_key, provider, identity_kind, discord_token_hash, channel_id,
             status, thread_channel_id, last_heartbeat, hosted_execution
         ) VALUES ($1, 'claude', 'discord_channel', $3, $2,
                   'idle', $2, NOW() - INTERVAL '2 hours', $4)",
    )
    .bind(key)
    .bind(child.to_string())
    .bind(TOKEN)
    .bind(wire(&record(
        &owner(&child.to_string()),
        "retired",
        HostedState::Retired,
    )))
    .execute(pool)
    .await
    .unwrap();
}

async fn refresh(shared: &Arc<SharedData>) {
    crate::services::chat::recovery::boot::owner_cleanup::refresh_writers(
        shared,
        &shared.provider,
        Some(&TuiOConfig::default()),
    )
    .await;
}

async fn hosted(shared: &Arc<SharedData>, child: u64) -> bool {
    refresh(shared).await;
    let accepts = async {
        while !host::channel_accepts(child) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(12), accepts)
        .await
        .is_ok()
}

#[tokio::test]
async fn thread_child_store_retires_only_after_its_rows_gc_delete_and_its_next_input_resumes_it_pg()
{
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::thread_child_store_retires_only_after_its_rows_gc_delete_and_its_next_input_resumes_it_pg"
    )) {
        return;
    }
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    let root = crate::config::runtime_root().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child) = (73_369_631, 733_696_320_000_001_u64);
    booted(&root, parent, child);
    let (_registry, shared) = runtime(&pool, ProviderKind::Claude, parent, "gateway").await;
    let state = discord_mock::DiscordMockState::new();
    state.allow_channel(parent);
    state.allow_channel(child);
    let (proxy, gateway, _server) = discord_mock::start(state).await;
    let context = discord_mock::serenity_context(proxy, gateway).await;
    assert!(
        shared
            .http
            .gateway
            .set(bot_http::connection(context))
            .is_ok()
    );
    crate::services::tui_o::ownership::gate("claude").acquired();
    crate::services::chat::recovery::boot::owner_execution::prepare(
        &ProviderKind::Claude,
        Some(&pool),
    )
    .await;
    assert!(hosted(&shared, child).await);
    let ready = host::process_readiness();
    let mut first = ready.hosted_by(child).unwrap();
    let parent_writer = ready.hosted_by(parent).unwrap();
    let child_dir = root.join("o_store").join(child.to_string());
    let mark = || -> Option<Value> {
        let bytes = std::fs::read(child_dir.join("child_lifecycle")).ok()?;
        Some(serde_json::from_slice(&bytes).unwrap())
    };
    let init = std::fs::read(child_dir.join("init")).unwrap();
    let key = format!("test-host:AgentDesk-claude-retire-t{child}");
    stale_thread_row(&pool, &key, child).await;
    let children = host::ChildStores;

    let heartbeat = |hours: i32| {
        let pool = pool.clone();
        let sql = "UPDATE sessions SET last_heartbeat = NOW() - make_interval(hours => $1)";
        async move { sqlx::query(sql).bind(hours).execute(&pool).await.unwrap() }
    };
    let touched = || async {
        heartbeat(0).await;
        SessionPresence::Missing
    };
    let kept = gc_stale_thread_sessions_retiring_pg(&pool, |_| touched(), &children).await;
    assert!(kept.is_empty());
    assert_eq!((ready.hosted_by(child), mark()), (Some(first), None));
    heartbeat(2).await;

    let reassign = |thread: u64| {
        let pool = pool.clone();
        async move {
            sqlx::query("UPDATE sessions SET thread_channel_id = $1")
                .bind(thread.to_string())
                .execute(&pool)
                .await
                .unwrap();
            SessionPresence::Missing
        }
    };
    let kept =
        gc_stale_thread_sessions_retiring_pg(&pool, |_| reassign(child + 1), &children).await;
    assert!(kept.is_empty());
    assert_eq!((ready.hosted_by(child), mark()), (Some(first), None));
    reassign(child).await;

    let pinned = children.pin(child).expect("an active hosted child pins");
    assert_eq!(
        for_input_placement("claude", child).await,
        IntakeRoute::Gateway
    );
    let late = children.retire(pinned, Box::pin(async { Ok(false) })).await;
    assert!(late.is_err(), "{late:?}");
    assert_eq!((ready.hosted_by(child), mark()), (Some(first), None));
    assert!(host::channel_accepts(child));

    for answer in [Ok(true), Err("unreadable".to_owned())] {
        let pinned = children.pin(child).unwrap();
        let refused = children.retire(pinned, Box::pin(async { answer })).await;
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(mark(), None);
        assert!(hosted(&shared, child).await);
        assert_ne!(ready.hosted_by(child), Some(first));
        first = ready.hosted_by(child).unwrap();
    }

    let deleted = gc_stale_thread_sessions_retiring_pg(
        &pool,
        |_| async { SessionPresence::Missing },
        &children,
    )
    .await;
    assert_eq!(deleted, vec![key]);
    assert_eq!(ready.hosted_by(child), None, "the child writer was joined");
    assert_eq!(
        mark(),
        Some(json!({"schema":1,"generation":1,"retired":true}))
    );
    assert_eq!(std::fs::read(child_dir.join("init")).unwrap(), init);
    assert_eq!(ready.hosted_by(parent), Some(parent_writer));
    assert!(host::channel_accepts(parent));
    assert!(
        !root
            .join("o_store")
            .join(parent.to_string())
            .join("child_lifecycle")
            .exists()
    );
    refresh(&shared).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!ready.is_hosted(child));
    assert!(matches!(
        crate::services::tui_o::cutover::intake_route::route("claude", child),
        IntakeRoute::Hold(_)
    ));
    assert_eq!(
        cutover::peek_o_owns_tui_output_for_channel(child, Some(ClaudeTui)),
        Ok(true)
    );

    let candidate = || {
        let found = cutover::boot_ownership_for(child);
        found.is_some_and(|(_, _, candidate)| candidate.is_some())
    };
    assert!(!candidate());

    assert!(matches!(
        for_input_placement("claude", child).await,
        IntakeRoute::Hold(_)
    ));
    assert_eq!(
        mark(),
        Some(json!({"schema":1,"generation":2,"retired":false}))
    );
    assert!(candidate());
    assert!(hosted(&shared, child).await);
    let second = ready.hosted_by(child).unwrap();
    assert_ne!(second, first);
    assert_eq!(std::fs::read(child_dir.join("init")).unwrap(), init);
    assert_eq!(
        for_input_placement("claude", child).await,
        IntakeRoute::Gateway
    );
    pool.close().await;
}

#[tokio::test]
async fn dormant_thread_rejoins_turn_presence_on_first_input_after_restart_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::dormant_thread_rejoins_turn_presence_on_first_input_after_restart_pg"
    )) {
        return;
    }
    use crate::services::chat::{turn_retirement::confirm_at_boot, watch::supervisor};
    use crate::services::tui_o::{
        shadow::ShadowProvider, store::OStore, writer::input_notices::writer_posts,
    };
    let root = crate::config::TestRuntimeRootGuard::new();
    let (parent, child) = (73_369_681, 733_696_820_000_001_u64);
    stored(root.path(), parent, child);
    let config = super::thread_child_tests::config(parent);
    let boot = BootChannels::reboot_from_store_for_test(&config, root.path()).unwrap();
    let store = OStore::existing(root.path()).unwrap();
    let era = store.read_era().unwrap().unwrap();
    let child_store = store.open_channel(&era, child).unwrap().unwrap();
    cutover::test_override::bind_and_retire_child(&boot, child_store);
    install(parent);

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let provider = ProviderKind::Claude;
    let (_registry, shared) = runtime(&pool, provider.clone(), parent, "gateway").await;
    let _server = gateway_context(&shared, parent).await;
    crate::services::tui_o::ownership::gate("claude").acquired();
    crate::services::chat::recovery::boot::owner_execution::prepare(&provider, Some(&pool)).await;
    supervisor::register(
        &provider,
        &confirm_at_boot(&provider, config.tui_o.as_ref()),
    );
    assert!(hosted(&shared, parent).await);
    assert_eq!(supervisor::registered(&provider), [parent]);

    for_input_placement("claude", child).await;
    assert!(hosted(&shared, child).await);
    assert_eq!(supervisor::registered(&provider), [parent, child]);
    assert!(writer_posts(parent, ShadowProvider::Claude));
    assert!(
        writer_posts(child, ShadowProvider::Claude),
        "the woken thread's writer must own terminal input notices like the parent's"
    );
    pool.close().await;
}

#[tokio::test]
async fn thread_child_writer_owing_output_refuses_retirement_and_keeps_writer_and_store_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::thread_child_writer_owing_output_refuses_retirement_and_keeps_writer_and_store_pg"
    )) {
        return;
    }
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    use crate::services::tui_o::writer::actor::{Demand, Undelivered};
    let root = crate::config::runtime_root().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child) = (73_369_651, 733_696_520_000_001_u64);
    booted(&root, parent, child);
    let (_registry, shared) = runtime(&pool, ProviderKind::Claude, parent, "gateway").await;
    let state = discord_mock::DiscordMockState::new();
    state.allow_channel(parent);
    state.allow_channel(child);
    let (proxy, gateway, _server) = discord_mock::start(state).await;
    let context = discord_mock::serenity_context(proxy, gateway).await;
    assert!(
        shared
            .http
            .gateway
            .set(bot_http::connection(context))
            .is_ok()
    );
    crate::services::tui_o::ownership::gate("claude").acquired();
    crate::services::chat::recovery::boot::owner_execution::prepare(
        &ProviderKind::Claude,
        Some(&pool),
    )
    .await;
    assert!(hosted(&shared, child).await);
    let ready = host::process_readiness();
    let writer = ready.hosted_by(child).unwrap();
    let child_dir = root.join("o_store").join(child.to_string());
    let mark = || std::fs::read(child_dir.join("child_lifecycle")).ok();
    let children = host::ChildStores;

    let real = ready
        .undelivered(child)
        .expect("the child writer publishes what it owes");
    let (owes, published) = tokio::sync::watch::channel(None::<Undelivered>);
    let demand = Demand::default();
    let asks = demand.clone();
    let answering = tokio::spawn(async move {
        loop {
            if asks.wanted() {
                let owed = Undelivered {
                    owed: 1,
                    asked: asks.asked(),
                    ..Undelivered::default()
                };
                owes.send_replace(Some(owed));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    ready.track_owed_for_test(child, host::OwedView { published, demand });
    let pinned = children.pin(child).expect("an active hosted child pins");
    let refused = children.retire(pinned, Box::pin(async { Ok(false) })).await;
    answering.abort();
    let reason = refused.expect_err("an unposted item refuses the retirement");
    assert!(reason.contains("still owes output"), "{reason}");
    assert_eq!((ready.hosted_by(child), mark()), (Some(writer), None));
    let candidate = cutover::boot_ownership_for(child).and_then(|(_, _, candidate)| candidate);
    assert!(
        candidate.is_some(),
        "the refused store stays a writer candidate"
    );

    ready.track_owed_for_test(child, real);
    let pinned = children
        .pin(child)
        .expect("the refusal kept the child active");
    let retired = children.retire(pinned, Box::pin(async { Ok(false) })).await;
    assert!(retired.is_ok(), "{retired:?}");
    assert_eq!(ready.hosted_by(child), None);
    let read: Value = serde_json::from_slice(&mark().unwrap()).unwrap();
    assert_eq!(read, json!({"schema":1,"generation":1,"retired":true}));
    pool.close().await;
}

#[tokio::test]
async fn thread_without_a_session_row_is_not_rewatched_until_its_first_input_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::thread_without_a_session_row_is_not_rewatched_until_its_first_input_pg"
    )) {
        return;
    }
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    use crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_thread_sessions_pg;
    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child) = (73_369_671, 733_696_720_000_001_u64);
    booted(root.path(), parent, child);
    let (_registry, shared) = runtime(&pool, ProviderKind::Claude, parent, "gateway").await;
    let api = discord_mock::DiscordMockState::new();
    api.allow_channel(parent);
    api.allow_channel(child);
    let (proxy, gateway, _server) = discord_mock::start(api).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    assert!(shared.http.gateway.set(bot_http::connection(ctx)).is_ok());
    crate::services::tui_o::ownership::gate("claude").acquired();
    crate::services::chat::recovery::boot::owner_execution::prepare(
        &ProviderKind::Claude,
        Some(&pool),
    )
    .await;
    assert!(hosted(&shared, child).await);
    let ready = host::process_readiness();
    let collect = || gc_stale_thread_sessions_pg(&pool, &host::ChildStores);

    sqlx::query("INSERT INTO sessions (session_key, provider, status, channel_id) VALUES ('running','claude','turn_active',$1)")
        .bind(child.to_string()).execute(&pool).await.unwrap();
    collect().await;
    assert!(host::channel_accepts(child));
    sqlx::query("DELETE FROM sessions")
        .execute(&pool)
        .await
        .unwrap();
    collect().await;
    assert!(!ready.is_hosted(child));
    assert!(host::channel_accepts(parent));

    let _restart = cutover::test_override::force_boot(
        BootChannels::reboot_from_store_for_test(
            &super::thread_child_tests::config(parent),
            root.path(),
        )
        .unwrap(),
    )
    .with_screen();
    refresh(&shared).await;
    assert!(!ready.is_hosted(child));

    for_input_placement("claude", child).await;
    crate::services::chat::recovery::boot::owner_execution::prepare(
        &ProviderKind::Claude,
        Some(&pool),
    )
    .await;
    assert!(hosted(&shared, child).await);
    collect().await;
    assert!(host::channel_accepts(child));
    use crate::db::dispatched_sessions::hosted_execution::{
        self as hosted, test_support as fixture,
    };
    use crate::services::chat::{
        session_termination::retire_confirmed, turn_retirement::confirm_at_boot, watch::supervisor,
    };
    use crate::services::dispatched_sessions::hosted_cleanup::delete_session_by_key_pg;

    let config = super::thread_child_tests::config(parent);
    let provider = &shared.provider;
    supervisor::register(provider, &confirm_at_boot(provider, config.tui_o.as_ref()));
    let watching = || {
        (
            ready.is_hosted(child),
            supervisor::registered(provider).contains(&child),
        )
    };
    for fresh in [true, false] {
        let key = format!("test-host:AgentDesk-claude-end-{fresh}-t{child}");
        let bound = fixture::record(
            &fixture::owner(&child.to_string()),
            &key,
            hosted::HostedState::Bound,
        );
        stale_thread_row(&pool, &key, child).await;
        sqlx::query("UPDATE sessions SET hosted_execution=$2 WHERE session_key=$1")
            .bind(&key)
            .bind(fixture::wire(&bound))
            .execute(&pool)
            .await
            .unwrap();
        let lookup =
            || hosted::load_hosted_execution_pg(&pool, hosted::HostedLookupKey::SessionKey(&key));
        let hosted::HostedLookup::Found(row) = lookup().await else {
            panic!("missing bound row")
        };
        retire_confirmed(&pool, &row, &bound).await.unwrap();
        assert!(matches!(lookup().await, hosted::HostedLookup::Found(_)));
        assert_eq!(
            delete_session_by_key_pg(&pool, &key).await.unwrap().deleted,
            1
        );
        assert_eq!(lookup().await, hosted::HostedLookup::Missing);
        assert_eq!(watching(), (true, true));
        if fresh {
            for_input_placement("claude", child).await;
        }
        collect().await;
        assert_eq!(watching(), (fresh, fresh));
    }
    pool.close().await;
}

#[tokio::test]
async fn first_thread_start_keeps_its_rowless_store_watched_pg() {
    if cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::first_thread_start_keeps_its_rowless_store_watched_pg"
    )) {
        rowless_thread_start(false).await;
    }
}

#[tokio::test]
async fn thread_start_is_served_after_its_rowless_store_retired_pg() {
    if cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::thread_start_is_served_after_its_rowless_store_retired_pg"
    )) {
        rowless_thread_start(true).await;
    }
}

async fn rowless_thread_start(retired: bool) {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::status::ThreadTurnRuntime;
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    use crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_thread_sessions_pg;
    let root = crate::config::runtime_root().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child) = (73_369_681, 733_696_820_000_001_u64);
    booted(&root, parent, child);
    let (registry, shared) = runtime(&pool, ProviderKind::Claude, parent, "gateway").await;
    shared.restart.reconcile_done.store(true, Ordering::Release);
    let api = discord_mock::DiscordMockState::new();
    api.allow_guild_channel(parent, "routine");
    api.add_thread(child, parent);
    let (proxy, gateway, _server) = discord_mock::start(api).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    assert!(shared.http.gateway.set(bot_http::connection(ctx)).is_ok());
    crate::services::tui_o::ownership::gate("claude").acquired();
    let prepare = || {
        crate::services::chat::recovery::boot::owner_execution::prepare(
            &ProviderKind::Claude,
            Some(&pool),
        )
    };
    prepare().await;
    assert!(hosted(&shared, child).await);
    let collect = || gc_stale_thread_sessions_pg(&pool, &host::ChildStores);
    if retired {
        collect().await;
        assert!(!host::process_readiness().is_hosted(child));
    }

    let mut last = None;
    let served = async {
        loop {
            match ThreadTurnRuntime::startable(
                &registry,
                ChannelId::new(parent),
                &ProviderKind::Claude,
                ChannelId::new(child),
            )
            .await
            {
                Ok(thread) => return thread,
                Err(error) => last = Some(error),
            }
            prepare().await;
            refresh(&shared).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let thread = tokio::time::timeout(Duration::from_secs(12), served).await;
    let thread = thread.unwrap_or_else(|_| panic!("thread start stays refused: {last:?}"));

    collect().await;
    assert!(host::channel_accepts(child));
    assert_eq!(thread.check_ready().await, Ok(()));
    pool.close().await;
}

#[tokio::test]
async fn retired_routine_thread_is_not_rewatched_on_reboot_and_resumes_its_reply_once_pg() {
    if cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::retired_routine_thread_is_not_rewatched_on_reboot_and_resumes_its_reply_once_pg"
    )) {
        routine_gc_reply(true, false).await;
    }
}

#[tokio::test]
async fn retained_thread_without_a_thread_suffix_resumes_its_reply_once_pg() {
    if cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::retained_thread_without_a_thread_suffix_resumes_its_reply_once_pg"
    )) {
        routine_gc_reply(false, false).await;
    }
}

#[tokio::test]
async fn thread_moved_to_another_computer_is_unwatched_and_resumes_its_reply_once_pg() {
    if cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::thread_moved_to_another_computer_is_unwatched_and_resumes_its_reply_once_pg"
    )) {
        routine_gc_reply(true, true).await;
    }
}

async fn routine_gc_reply(thread_suffix: bool, moved: bool) {
    use crate::db::dispatched_sessions::load_provider_session_ids_pg;
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    use crate::services::chat::{turn_retirement::confirm_at_boot, watch::supervisor};
    use crate::services::cluster::intake_router_hook::owner_record::snapshot::tests::Fixture;
    use crate::services::cluster::intake_worker::{
        TickOutcome, run_intake_worker_tick, test_executor,
    };
    use crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_thread_sessions_pg;
    const SID: &str = "84840000-0000-4000-8000-000000000001";
    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let (parent, child) = (73_369_661, 733_696_620_000_001_u64);
    let fixture = Fixture::new(&parent.to_string()).await;
    let pool = fixture.pool.clone();
    booted(root.path(), parent, child);
    let (_registry, shared) = runtime(&pool, ProviderKind::Claude, parent, "gateway").await;
    let api = discord_mock::DiscordMockState::new();
    api.allow_guild_channel(parent, "routine");
    api.add_thread(child, parent);
    let (proxy, gateway, _server) = discord_mock::start(api.clone()).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    let port = GatewayPort::new(ctx.http.clone(), discord_mock::BOT_ID);
    assert!(shared.http.gateway.set(bot_http::connection(ctx)).is_ok());
    crate::services::tui_o::ownership::gate("claude").acquired();
    crate::services::chat::recovery::boot::owner_execution::prepare(
        &ProviderKind::Claude,
        Some(&pool),
    )
    .await;
    assert!(hosted(&shared, child).await);
    let provider = &shared.provider;
    let config = super::thread_child_tests::config(parent);
    supervisor::register(provider, &confirm_at_boot(provider, config.tui_o.as_ref()));
    supervisor::spawn(shared.clone(), provider.clone());
    let watched = || {
        (
            supervisor::observes(provider, child),
            supervisor::snapshot().get(child.to_string()).is_some(),
        )
    };
    assert_eq!(
        for_input_placement("claude", child).await,
        IntakeRoute::Gateway
    );
    let answer = port.post(child, "routine complete".into()).await;
    assert!(matches!(answer, PostOutcome::Created(_)));
    assert_eq!(watched(), (true, true));
    api.close_thread(child, false);
    let key = if thread_suffix {
        format!("test-host:AgentDesk-claude-routine-t{child}")
    } else {
        "test-host:AgentDesk-claude-i8484-archived".to_owned()
    };
    stale_thread_row(&pool, &key, child).await;
    sqlx::query("UPDATE sessions SET agent_id='custody-agent', claude_session_id=$2, raw_provider_session_id=$2 WHERE session_key=$1")
        .bind(&key).bind(SID).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO routines (id,agent_id,script_ref,name) VALUES ('routine','custody-agent','script','test')").execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO routine_runs (id,routine_id,status,action,result_json) VALUES ('run','routine','succeeded','agent',$1)")
        .bind(json!({"reason":"input_enqueued","provider":"claude","agent_id":"custody-agent","input_thread_id":child.to_string()}))
        .execute(&pool).await.unwrap();
    let ready = host::process_readiness();
    let children = host::ChildStores;
    let collect = || gc_stale_thread_sessions_pg(&pool, &children);
    for status in ["turn_active", "awaiting_bg", "awaiting_user"] {
        sqlx::query("UPDATE sessions SET status=$2 WHERE session_key=$1")
            .bind(&key)
            .bind(status)
            .execute(&pool)
            .await
            .unwrap();
        assert!(collect().await.is_empty());
        assert!(host::channel_accepts(child));
        assert!(supervisor::observes(provider, child));
    }
    sqlx::query("UPDATE sessions SET status='idle' WHERE session_key=$1")
        .bind(&key)
        .execute(&pool)
        .await
        .unwrap();
    let successor = sqlx::query_scalar::<_,i64>("INSERT INTO sessions (session_key, provider, thread_channel_id) VALUES ('other-provider','codex',$1) RETURNING id")
        .bind(child.to_string()).fetch_one(&pool).await.unwrap();
    assert!(collect().await.is_empty());
    assert!(host::channel_accepts(child));
    assert_eq!(watched(), (true, true));
    sqlx::query("DELETE FROM sessions WHERE id=$1")
        .bind(successor)
        .execute(&pool)
        .await
        .unwrap();
    if !thread_suffix {
        use crate::services::session_host::{HostKind, thread_host};
        thread_host::begin_switch(child, HostKind::Rex, None);
        assert!(collect().await.is_empty());
        assert_eq!(watched(), (true, true));
        thread_host::end_switch(child, false);

        sqlx::query(
            "INSERT INTO external_threads(thread_id, bind_state) VALUES ($1, 'registered')",
        )
        .bind(child.to_string())
        .execute(&pool)
        .await
        .unwrap();
        assert!(collect().await.is_empty());
        assert_eq!(watched(), (true, true));
        sqlx::query("DELETE FROM external_threads WHERE thread_id=$1")
            .bind(child.to_string())
            .execute(&pool)
            .await
            .unwrap();

        let pending = sqlx::query_scalar::<_, i64>(
            "INSERT INTO intake_outbox (target_instance_id, forwarded_by_instance_id, required_labels,
                channel_id, user_msg_id, request_owner_id, user_text, turn_kind, agent_id, provider, status, attempt_no)
             VALUES ('mac-a','mac-b','[]'::jsonb,$1,'90101','user','waiting','standard','custody-agent','claude','pending',1) RETURNING id")
            .bind(child.to_string()).fetch_one(&pool).await.unwrap();
        assert!(collect().await.is_empty());
        assert_eq!(watched(), (true, true));
        sqlx::query("DELETE FROM intake_outbox WHERE id=$1")
            .bind(pending)
            .execute(&pool)
            .await
            .unwrap();
    }
    if moved {
        use crate::db::dispatched_sessions::hosted_execution::{self as hosted, http_force};
        let lookup = hosted::HostedLookupKey::SessionKey(&key);
        let hosted::HostedLookup::Found(row) =
            hosted::load_hosted_execution_pg(&pool, lookup).await
        else {
            panic!("missing retired row")
        };
        let hosted::HostedRecord::Known(record) = &row.record else {
            panic!("unreadable retired record")
        };
        let mut tx = pool.begin().await.unwrap();
        let detached = http_force::detach_retired(&mut tx, row.session_id(), &key, record).await;
        assert!(detached.unwrap());
        tx.commit().await.unwrap();
    }
    assert!(collect().await.is_empty());
    assert!(!ready.is_hosted(child));
    assert_eq!(watched(), (false, false));
    let restart = cutover::test_override::force_boot(
        BootChannels::reboot_from_store_for_test(&config, root.path()).unwrap(),
    )
    .with_screen();
    assert!(!ready.is_hosted(child));
    refresh(&shared).await;
    assert!(matches!(
        cutover::intake_route::route("claude", child),
        IntakeRoute::Hold(_)
    ));
    assert!(!ready.is_hosted(child));
    let selectors = || load_provider_session_ids_pg(&pool, &key, Some("claude"));
    assert_eq!(
        selectors()
            .await
            .unwrap()
            .unwrap()
            .raw_provider_session_id
            .as_deref(),
        Some(SID)
    );
    assert_eq!(watched(), (false, false));
    api.add_thread(child, parent);
    let reply = execution::tests::thread_admission(&fixture, child, "mac-a").await;
    assert!(matches!(
        for_input_placement("claude", child).await,
        IntakeRoute::Hold(_)
    ));
    crate::services::chat::recovery::boot::owner_execution::prepare(
        &ProviderKind::Claude,
        Some(&pool),
    )
    .await;
    assert!(hosted(&shared, child).await);
    assert!(supervisor::observes(provider, child));
    assert_eq!(
        for_input_placement("claude", child).await,
        IntakeRoute::Gateway
    );
    let turns = test_executor::record();
    let not_cancelled = || false;
    let tick = || {
        run_intake_worker_tick(
            &pool,
            &shared,
            "mac-a",
            "claude",
            "routine-test",
            &not_cancelled,
            crate::krx_services_tests::intake_worker_executor_tests::PORT,
        )
    };
    assert_eq!(tick().await.unwrap(), TickOutcome::Processed);
    assert_eq!(tick().await.unwrap(), TickOutcome::QueueEmpty);
    assert_eq!(turns.channels(), vec![child]);
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT status='done' AND user_msg_id='90100' FROM intake_outbox WHERE id=$1"
        )
        .bind(reply)
        .fetch_one(&pool)
        .await
        .unwrap()
    );
    let resumed = selectors().await.unwrap().unwrap();
    assert_eq!(resumed.claude_session_id.as_deref(), Some(SID));
    assert_eq!(resumed.raw_provider_session_id.as_deref(), Some(SID));
    drop(restart);
    fixture.finish().await;
}

async fn mock_bound_child(
    shared: &Arc<SharedData>,
    parent: u64,
    child: u64,
) -> crate::services::chat::terminal::relay_e2e::discord_mock::DiscordMockState {
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    let api = discord_mock::DiscordMockState::new();
    api.allow_channel(parent);
    api.add_thread(child, parent);
    api.add_thread(child + 10, parent);
    let (proxy, gateway, _server) = discord_mock::start(api.clone()).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    assert!(shared.http.gateway.set(bot_http::connection(ctx)).is_ok());
    api
}

async fn serve_bound_child(
    shared: &Arc<SharedData>,
    parent: u64,
    child: u64,
) -> crate::services::chat::terminal::relay_e2e::discord_mock::DiscordMockState {
    let api = mock_bound_child(shared, parent, child).await;
    start_child_writer(shared, child).await;
    api
}

async fn start_child_writer(shared: &Arc<SharedData>, child: u64) {
    crate::services::tui_o::ownership::gate(shared.provider.as_str()).acquired();
    crate::services::chat::recovery::boot::owner_execution::prepare(
        &shared.provider,
        shared.pg_pool.as_ref(),
    )
    .await;
    assert!(hosted(shared, child).await);
}

fn child_execution(
    shared: &SharedData,
    child: u64,
    state: crate::db::dispatched_sessions::hosted_execution::HostedState,
) -> crate::db::dispatched_sessions::hosted_execution::HostedExecution {
    use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, record};
    let mut owner = owner(&child.to_string());
    owner.owner_node = "mac-a".into();
    owner.provider = shared.provider.as_str().into();
    owner.logical_key = format!("AgentDesk-{}-bind-t{child}", owner.provider);
    owner.discord_token_hash = shared.token_hash.clone();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let mut execution = record(&owner, &nonce, state);
    execution
        .expected
        .as_mut()
        .unwrap()
        .binding_provider
        .clone_from(&owner.provider);
    execution
}

async fn bound_child(
    pool: &sqlx::PgPool,
    shared: &SharedData,
    child: u64,
    session: &str,
    state: crate::db::dispatched_sessions::hosted_execution::HostedState,
) -> (String, String) {
    use crate::db::dispatched_sessions::hosted_execution::test_support::wire;
    let execution = child_execution(shared, child, state);
    let owner = &execution.owner;
    sqlx::query(
        "INSERT INTO sessions (
             session_key, instance_id, provider, identity_kind, discord_token_hash, channel_id,
             status, thread_channel_id, last_heartbeat, hosted_execution, claude_session_id
         ) VALUES ($1, 'mac-a', $6, 'discord_channel', $2, $3,
                   'idle', $3, NOW() - INTERVAL '2 hours', $4, $5)",
    )
    .bind(format!("test-host:{}", owner.logical_key))
    .bind(&shared.token_hash)
    .bind(child.to_string())
    .bind(wire(&execution))
    .bind(session)
    .bind(&owner.provider)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO external_threads(thread_id, bind_state) VALUES ($1, 'managed')")
        .bind(child.to_string())
        .execute(pool)
        .await
        .unwrap();
    (execution.owner.logical_key, execution.execution_nonce)
}

async fn settled_bind_state(pool: &sqlx::PgPool, shared: &Arc<SharedData>) -> Value {
    use crate::services::chat::external_sessions;
    external_sessions::settle_ended(shared, pool, &shared.provider, None).await;
    external_sessions::list(pool).await.unwrap()["bindings"][0]["bind_state"].clone()
}

#[tokio::test]
async fn unbind_finishes_after_gc_retired_the_ended_childs_writer_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::unbind_finishes_after_gc_retired_the_ended_childs_writer_pg"
    )) {
        return;
    }
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::services::chat::input::start::wake_drive_for_test;
    use crate::services::chat::{external_sessions::binding, mailbox_snapshot, queue_dispatch};
    use crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_thread_sessions_pg;
    use crate::test_support::wait::poll_within;
    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _hosts = crate::config::session_hosts::force_for_test(Some("mac-a"), &[]);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child) = (73_369_681, 733_696_820_000_001_u64);
    booted(root.path(), parent, child);
    let (_registry, shared) = runtime(&pool, ProviderKind::Claude, parent, "gateway").await;
    let api = serve_bound_child(&shared, parent, child).await;
    let session = uuid::Uuid::new_v4().to_string();
    native_boot(&shared);
    bound_child(&pool, &shared, child, &session, HostedState::Retired).await;
    gc_stale_thread_sessions_pg(&pool, &host::ChildStores).await;
    assert_eq!(host::process_readiness().hosted_by(child), None);
    execution::tests::admission(&pool, "claude", child, "mac-a").await;
    let permit = execution::read(&pool, "claude", child, "mac-a").await;
    let boot = cutover::boot_snapshot().unwrap();
    boot.install_execution(child, Some(Ok(permit.unwrap().unwrap())));
    let id = ChannelId::new(child);
    let mailbox = shared.mailbox(id);
    let saved = queue_dispatch::persistence_context(&shared, &shared.provider, id);
    mailbox.v2_ensure_channel(&saved, id).await.unwrap();
    let waiting = serde_json::from_value(json!({"author_id":7,"message_id":90_201,
        "channel_id":child,"source_message_ids":[90_201],"queued_generation":1,"text":"waiting"}));
    let waiting = waiting.unwrap();
    let queued = mailbox.v2_request(move |slot| Ok(slot.as_mut().unwrap().enqueue(&waiting)?));
    assert!(queued.await.unwrap());

    binding::request(&pool, &child.to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(settled_bind_state(&pool, &shared).await, "released");
    let kept: Option<String> =
        sqlx::query_scalar("SELECT claude_session_id FROM sessions WHERE channel_id = $1")
            .bind(child.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(kept, None, "the conversation can be bound to a new thread");
    let ended = "대화 연결이 끊겼어요. 채널에 다시 쓰거나 연결을 복구해 주세요.";
    wake_drive_for_test(&shared, id);
    let settled = async || {
        let left = mailbox_snapshot(&shared, id).await.holds_input();
        match (left, api.visible_in(child, ended)) {
            (false, 1) => Ok(()),
            seen => Err(format!("(still queued, notices): {seen:?}")),
        }
    };
    poll_within(settled, Duration::from_secs(10), "the waiting input ends")
        .await
        .unwrap();
    assert!(cutover::child_dormant(child));

    for_input_placement("claude", child).await;
    let config = super::thread_child_tests::config(parent);
    let reboot = BootChannels::reboot_from_store_for_test(&config, root.path()).unwrap();
    let _reboot = cutover::test_override::force_boot(reboot);
    assert!(!cutover::child_dormant(child), "a store left awake on disk");
    binding::retire_released(&pool).await.unwrap();
    refresh(&shared).await;
    assert!(cutover::child_dormant(child));
    assert!(!host::process_readiness().is_hosted(child));
    pool.close().await;
}

async fn rebind_and_exchange(
    shared: &Arc<SharedData>,
    child: u64,
    session: &str,
    transcript: &std::path::Path,
) -> Result<(), crate::services::chat::external_sessions::Refusal> {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, external, test_support};
    let pool = shared.pg_pool.as_ref().unwrap();
    let execution = child_execution(shared, child, HostedState::Bound);
    let owner = &execution.owner;
    let key = format!("test-host:{}", owner.logical_key);
    let mut tx = pool.begin().await.unwrap();
    external::register(&mut tx, owner, &key, "/fixture", session, async { Ok(()) })
        .await
        .unwrap()?;
    let hosted = test_support::externally_owned(&execution, transcript, session);
    sqlx::query("UPDATE sessions SET hosted_execution=$1 WHERE session_key=$2")
        .bind(test_support::wire(&hosted))
        .bind(key)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let execution = (execution.owner.logical_key, execution.execution_nonce);
    bound_thread_exchange(shared, child, &execution, session, transcript).await;
    Ok(())
}

#[tokio::test]
async fn codex_rebind_delivers_the_first_input_once_after_a_failed_seal_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::codex_rebind_delivers_the_first_input_once_after_a_failed_seal_pg"
    )) {
        return;
    }
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::services::chat::external_sessions::binding;
    let root = crate::config::runtime_root().unwrap();
    let _hosts = crate::config::session_hosts::force_for_test(Some("mac-a"), &[]);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child) = (73_369_721, 733_697_220_000_001_u64);
    stored(&root, parent, child);
    let config = serde_json::from_value(json!({"server":{},
        "cluster":{"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-a"},
        "agents":[{"id":"custody-agent","name":"fixture","channels":{"codex":{"id":parent.to_string(),"runtime":"tui"}}}],
        "tui_o":{"writer":{"channels":[parent]}}})).unwrap();
    crate::services::provider_hosting::install_provider_hosting_config(&config);
    crate::services::tui_o::channel_policy::install(&config).unwrap();
    let (_registry, shared) = runtime(&pool, ProviderKind::Codex, parent, "gateway").await;
    shared.settings.write().await.provider = ProviderKind::Codex;
    native_boot(&shared);
    let _server = serve_bound_child(&shared, parent, child).await;
    let session = uuid::Uuid::new_v4().to_string();
    let (_window, transcript) =
        super::bind_window::Window::codex(&root.canonicalize().unwrap(), &session);
    let execution = bound_child(&pool, &shared, child, &session, HostedState::Bound).await;
    bound_thread_exchange(&shared, child, &execution, &session, &transcript).await;
    binding::request(&pool, &child.to_string())
        .await
        .unwrap()
        .unwrap();
    let refusal = rebind_and_exchange(&shared, child + 10, &session, &transcript)
        .await
        .unwrap_err();
    assert_eq!(
        (refusal.status, refusal.code),
        (409, "session_already_bound")
    );
    assert!(!refusal.detail.is_empty());
    let away = transcript.with_extension("away");
    std::fs::rename(&transcript, &away).unwrap();
    assert_eq!(settled_bind_state(&pool, &shared).await, "managed");
    std::fs::rename(away, &transcript).unwrap();
    assert!(hosted(&shared, child).await);
    assert_eq!(settled_bind_state(&pool, &shared).await, "released");
    assert_released_on_boot(&shared, &config, child).await;
    rebind_and_exchange(&shared, child + 10, &session, &transcript)
        .await
        .unwrap();
    pool.close().await;
}

async fn unbind_via_api(pool: &sqlx::PgPool, registry: Arc<status::HealthRegistry>, child: u64) {
    use tower::ServiceExt;
    let api = crate::server::routes::api_router_with_pg(
        Default::default(),
        crate::eventbus::new_broadcast(),
        Default::default(),
        Some(registry),
        Some(pool.clone()),
    );
    let delete = axum::http::Request::delete(format!("/sessions/adopt-external/{child}"))
        .extension(crate::server::routes::auth::loopback_peer())
        .body(axum::body::Body::empty())
        .unwrap();
    let response = api.oneshot(delete).await.unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let reply: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(reply["release_requested"], true);
    assert_eq!(reply["thread_id"], child.to_string());
}

#[tokio::test]
async fn unbind_typed_in_the_window_posts_its_last_answer_before_release_pg() {
    if cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::unbind_typed_in_the_window_posts_its_last_answer_before_release_pg"
    )) {
        release_during_answer(Release::Unbind).await;
    }
}

#[tokio::test]
async fn deleted_thread_releases_after_the_last_answer_is_refused_pg() {
    if cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::deleted_thread_releases_after_the_last_answer_is_refused_pg"
    )) {
        release_during_answer(Release::DeleteWindowTurn).await;
    }
}

#[tokio::test]
async fn deleted_thread_releases_after_a_discord_turn_is_refused_pg() {
    if cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::deleted_thread_releases_after_a_discord_turn_is_refused_pg"
    )) {
        release_during_answer(Release::DeleteDiscordTurn).await;
    }
}

enum Release {
    Unbind,
    DeleteWindowTurn,
    DeleteDiscordTurn,
}

async fn release_during_answer(case: Release) {
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::services::chat::dl_turn_finalizer_unix_test_host::ingress_tests::request;
    use crate::services::chat::finish::test_support::native_turn::{
        active_owner, b2b_active, exit_notices, owned_receipts, receipts, stop_shared,
    };
    use crate::services::chat::input::{IntakeDeps, boot_probe};
    use crate::services::claude_tui::hook_server::{
        HookServerState, hook_receiver_router_with_state, relay_receipts,
    };
    use crate::services::session_host::adopted;
    use crate::services::tui_o::store::{InitSource, OStore, ledger::PieceOutcome};
    use crate::services::tui_prompt_dedupe::binding_context::{
        BINDING_HEADER, CapturedContext, HookBindingEnvelope, PreparedIncarnation,
        execution_context,
    };
    use crate::services::tui_prompt_dedupe::binding_events as events;
    use crate::test_support::wait::{WAIT_CAP, poll_within};
    use std::io::Write;
    use tower::ServiceExt;
    let root = crate::config::runtime_root().unwrap();
    let _binding = crate::services::chat::watch::activity::tests::BindingRoot::enter(&root);
    let _hosts = crate::config::session_hosts::force_for_test(Some("mac-a"), &[]);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child) = (73_369_691, 733_696_920_000_001_u64);
    let session = uuid::Uuid::new_v4().to_string();
    let transcript = root.join(format!("{session}.jsonl"));
    let append = |rows: &[Value]| {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&transcript)
            .unwrap();
        for row in rows {
            writeln!(file, "{row}").unwrap();
        }
    };
    append(&[json!({"type":"user","uuid":"earlier","sessionId":session,
        "message":{"role":"user","content":"before the bind"}})]);
    stored(&root, parent, child);
    let pin = adopted::pin_transcript(&session, &transcript).unwrap();
    let init = root.join(format!("o_store/{child}/init"));
    let mut registered: Value = serde_json::from_slice(&std::fs::read(&init).unwrap()).unwrap();
    registered["sources"] = json!([InitSource {
        source_id: adopted::source_id(&pin),
        delivery_start: pin.delivery_start,
        prefix_hash: pin.prefix_hash.clone(),
    }]);
    registered["initial_binding_seq"] = json!(0);
    std::fs::write(&init, serde_json::to_vec(&registered).unwrap()).unwrap();
    install(parent);
    let (registry, shared) = runtime(&pool, ProviderKind::Claude, parent, "gateway").await;
    let api = mock_bound_child(&shared, parent, child).await;
    native_boot(&shared);
    let execution = bound_child(&pool, &shared, child, &session, HostedState::Bound).await;
    let discord_turn = matches!(case, Release::DeleteDiscordTurn);
    if !discord_turn {
        bound_thread_exchange(&shared, child, &execution, &session, &transcript).await;
    }
    let (name, nonce) = execution.clone();
    let marker = crate::services::session_host::session_temp_path(&name, "spawn_nonce");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(&marker, &nonce).unwrap();
    let launched = PreparedIncarnation::prepare("claude", &name, Some(child), Some(&session), true);
    let mut launched = launched.unwrap().context;
    launched.execution_nonce = nonce.clone();
    let _launched = PreparedIncarnation::create(launched).unwrap();
    let tool = [
        json!({"type":"assistant","uuid":"call","sessionId":session,"apiBlockIndex":0,
            "message":{"id":"call","role":"assistant","stop_reason":"tool_use","content":[
                {"type":"tool_use","id":"tool-1","name":"Bash",
                 "input":{"command":"agentdesk unbind"}}]}}),
        json!({"type":"user","uuid":"result","sessionId":session,"message":{"role":"user",
            "content":[{"type":"tool_result","tool_use_id":"tool-1","content":"ok"}]}}),
    ];
    if !discord_turn {
        append(&[json!({"type":"user","uuid":"ask","sessionId":session,
            "message":{"role":"user","content":"/unbind-agentdesk"}})]);
        append(&tool);
    }
    let path = transcript.to_str().unwrap();
    let hook = events::HookSignal::from_payload_for_test(
        "SessionStart",
        &json!({"source":"resume","session_id":session,"transcript_path":path}),
    );
    let bound = events::record_source(&events::Proposal {
        channel_id: child,
        provider: "claude",
        tmux_session: &name,
        session_id: Some(&session),
        path,
        replaced: None,
        cause: events::CauseSource::Launch,
        hook: Some(&hook),
    })
    .unwrap();
    assert!(matches!(bound, events::Committed::Appended));

    let delete_in_window = matches!(case, Release::DeleteWindowTurn);
    let reply = "release is scheduled ".repeat(if delete_in_window { 250 } else { 1 });
    let end = [
        json!({"type":"assistant","uuid":"unbind-final","sessionId":session,"apiBlockIndex":0,
            "message":{"id":"unbind-final","role":"assistant","stop_reason":"end_turn",
                "content":[{"type":"text","text":reply.trim()}]}}),
        json!({"type":"system","subtype":"turn_duration","uuid":"end","sessionId":session}),
    ];
    let post = format!("POST /api/v10/channels/{child}/messages");
    let refused = || api.unhandled.lock().unwrap().contains(&post);
    if discord_turn {
        async fn wait_for(what: &str, ready: impl AsyncFn() -> bool) {
            let check = async || ready().await.then_some(()).ok_or_else(|| what.to_owned());
            poll_within(check, WAIT_CAP, what).await.unwrap();
        }
        start_child_writer(&shared, child).await;
        let text = "explain the change";
        let (fixture, id) = reserve_bound_input(&shared, child, &execution, &pin, text).await;
        let (turn, _actor) = b2b_active(&fixture, &shared).await;
        let owner = active_owner(&shared, child).await;
        append(&[json!({"type":"user","uuid":"ask","sessionId":session,
            "message":{"role":"user","content":text}})]);
        let received = async || owned_receipts(&owner, &id).await == ["ask"];
        wait_for("Discord input received", received).await;
        api.delete_thread(
            &shared,
            child,
            parent,
            crate::services::chat::terminal::relay_e2e::gateway_receive,
        )
        .await;
        append(&[
            json!({"type":"assistant","uuid":"mid","sessionId":session,"apiBlockIndex":0,
            "message":{"id":"mid","role":"assistant","stop_reason":null,
                "content":[{"type":"text","text":"checking the change"}]}}),
        ]);
        append(&tool);
        wait_for("intermediate reply refused", async || refused()).await;
        assert_eq!(settled_bind_state(&pool, &shared).await, "managed");
        append(&end);
        let released = async || settled_bind_state(&pool, &shared).await == "released";
        wait_for("release after Discord turn", released).await;
        let saved = receipts(&pool, turn).await;
        assert_eq!(saved[0].1.as_deref(), Some("completed"));
        pool.close().await;
        return;
    }
    if delete_in_window {
        drop(registry);
    } else {
        unbind_via_api(&pool, registry, child).await;
    }
    assert_eq!(settled_bind_state(&pool, &shared).await, "managed");

    let ctx = bot_http::context(&shared.http).unwrap().clone();
    stop_shared(shared).await;
    let (_registry, shared) = runtime(&pool, ProviderKind::Claude, parent, "gateway").await;
    assert!(shared.http.gateway.set(bot_http::connection(ctx)).is_ok());
    native_boot(&shared);
    start_child_writer(&shared, child).await;
    if delete_in_window {
        api.delete_thread(
            &shared,
            child,
            parent,
            crate::services::chat::terminal::relay_e2e::gateway_receive,
        )
        .await;
    }
    assert_eq!(settled_bind_state(&pool, &shared).await, "managed");

    append(&end);
    assert_eq!(settled_bind_state(&pool, &shared).await, "released");
    if delete_in_window {
        assert!(refused());
        let notices = exit_notices(&pool, child).await.join("\n");
        assert!(notices.contains("일부 내용을 올리지 못했어요"));
        assert!(!notices.contains("올리지 못한 조각"), "{notices}");
        pool.close().await;
        return;
    }
    let store = OStore::existing(&root).unwrap();
    let era = store.read_era().unwrap().unwrap();
    let own = store.open_channel(&era, child).unwrap().unwrap();
    let posted = (0..own.ledger().next_serial())
        .filter_map(|serial| own.ledger().piece(serial))
        .filter(|piece| {
            piece.unit_key.native_key.contains("unbind-final")
                && matches!(piece.outcome, Some(PieceOutcome::Posted(_)))
        })
        .count();
    assert_eq!(
        posted, 1,
        "the answer that asked for the release is posted once"
    );
    rebind_and_exchange(&shared, child + 10, &session, &transcript)
        .await
        .unwrap();
    let envelope = HookBindingEnvelope {
        context: CapturedContext::Captured(execution_context("claude", &nonce).unwrap().into()),
        observed: Default::default(),
    };
    let now = chrono::Utc::now();
    let typed = json!({"session_id":session,"transcript_path":path,"prompt":"still typing"});
    let target = format!("/hooks/claude/UserPromptSubmit?session_id={session}");
    let typed = axum::http::Request::post(target)
        .header("content-type", "application/json")
        .header(BINDING_HEADER, envelope.encode().unwrap())
        .header(
            relay_receipts::RELAY_REQUEST_ID_HEADER,
            uuid::Uuid::new_v4().to_string(),
        )
        .header(relay_receipts::RELAY_PUBLISHED_AT_HEADER, now.to_rfc3339())
        .header(
            relay_receipts::RELAY_DEADLINE_HEADER,
            (now + chrono::Duration::minutes(30)).to_rfc3339(),
        )
        .body(axum::body::Body::from(typed.to_string()))
        .unwrap();
    let receiver = hook_receiver_router_with_state(HookServerState::new());
    assert_eq!(
        receiver.oneshot(typed).await.unwrap().status(),
        axum::http::StatusCode::ACCEPTED,
        "the released window's hook leaves the conversation's queue"
    );
    let http = bot_http::bot(&shared.http).unwrap();
    let deps = IntakeDeps {
        io: crate::services::chat::outbound::channel::turn_io(&http),
        cache: None,
        ctx_for_chained_dispatch: None,
        shared: &shared,
        token: "test-token",
    };
    boot_probe::dispatch_boot_live_for_tests(&deps, request(child, 90_200), || {})
        .await
        .unwrap();
    assert!(
        cutover::child_dormant(child),
        "a message in the released thread does not reopen its relay"
    );
    pool.close().await;
}

#[tokio::test]
async fn claude_attached_thread_restarts_by_its_bind_record_pg() {
    if cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::claude_attached_thread_restarts_by_its_bind_record_pg"
    )) {
        restart_attached_threads().await;
    }
}

async fn restart_attached_threads() {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support as hosted};
    use crate::services::chat::external_sessions::binding::retire_released;
    use crate::services::chat::runtime_store::channel_prefs::{TerminalMove, begin_terminal_move};
    use crate::services::session_host::{adopted, terminal_switch::restore_choices};
    use crate::services::tui_o::store::InitSource;
    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _binding = crate::services::chat::watch::activity::tests::BindingRoot::enter(root.path());
    let log = tempfile::NamedTempFile::new().unwrap();
    let lines = tracing_subscriber::fmt().with_ansi(false);
    let lines = lines.with_writer(log.reopen().unwrap()).finish();
    tracing::subscriber::set_global_default(lines).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child) = (73_369_741, 733_697_420_000_001_u64);
    let states = ["registered", "released", "managed"];
    let threads = [child, child + 10, child + 20];
    let old = child + 30;
    stored_threads(root.path(), parent, &[child, child + 10, child + 20, old]);
    for (thread, state) in threads.into_iter().zip(states) {
        let session = uuid::Uuid::new_v4().to_string();
        let transcript = root.path().join(format!("{session}.jsonl"));
        let row = json!({"type":"user","uuid":"earlier","sessionId":session,
            "message":{"role":"user","content":"before the bind"}});
        std::fs::write(&transcript, format!("{row}\n")).unwrap();
        let pin = adopted::pin_transcript(&session, &transcript).unwrap();
        let path = root.path().join(format!("o_store/{thread}/init"));
        let mut init: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        init["sources"] = json!([InitSource {
            source_id: adopted::source_id(&pin),
            delivery_start: pin.delivery_start,
            prefix_hash: pin.prefix_hash,
        }]);
        init["initial_binding_seq"] = json!(0);
        std::fs::write(&path, serde_json::to_vec(&init).unwrap()).unwrap();
        sqlx::query("INSERT INTO external_threads(thread_id, bind_state) VALUES ($1, $2)")
            .bind(thread.to_string())
            .bind(state)
            .execute(&pool)
            .await
            .unwrap();
        if state == "registered" {
            let mut owner = hosted::owner(&old.to_string());
            owner.owner_node = "mac-a".into();
            owner.runtime_root = root.path().display().to_string();
            let mut record = hosted::record(&owner, "old", HostedState::Retired);
            record.location.as_mut().unwrap().execution_node = owner.owner_node.clone();
            let old_record = hosted::externally_owned(&record, &transcript, &session);
            sqlx::query("WITH prior AS (INSERT INTO intake_session_owners
                (provider,raw_channel_id,owner_instance_id,generation,status,adopted_from_session)
                VALUES ('claude',$1,'mac-a',1,'released',TRUE))
                INSERT INTO sessions (session_key,instance_id,provider,identity_kind,discord_token_hash,
                channel_id,thread_channel_id,status,hosted_execution)
                VALUES ('previous','mac-a','claude','discord_channel',$2,$1,$1,'disconnected',$3)")
                .bind(old.to_string()).bind(hosted::TOKEN).bind(hosted::wire(&old_record))
                .execute(&pool).await.unwrap();
            let moved: TerminalMove = serde_json::from_value(json!({"host":"rex","resume":{
                "original":{"process":{"pid":1,"start":"then"},"path":transcript,
                    "cwd":root.path(),"node":"mac-a"},
                "operation":"bind","native_session":session,"retired_nonce":"","required":true}}))
            .unwrap();
            begin_terminal_move(&pool, thread, &moved).await.unwrap();
        }
    }
    let config: crate::config::Config = serde_json::from_value(json!({"server":{},
        "cluster":{"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-a"},
        "agents":[{"id":"custody-agent","name":"fixture",
            "channels":{"claude":{"id":parent.to_string(),"runtime":"tui"}}}],
        "session_hosts":{"rex":{"endpoints":{"core":{"execution_node":"mac-a",
            "socket_path":root.path().join("core.sock")}}}},
        "tui_o":{"writer":{"channels":[parent]}}}))
    .unwrap();
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    crate::services::provider_hosting::install_provider_hosting_config(&config);
    crate::services::tui_o::channel_policy::install(&config).unwrap();
    restore_choices(&pool).await.unwrap();
    let read_old = || execution::read(&pool, "claude", old, "mac-a");
    assert!(retire_released(&closed_pool().await).await.is_err());
    assert!(read_old().await.is_err());
    let other = crate::config::session_hosts::force_for_test(Some("mac-b"), &[]);
    retire_released(&pool).await.unwrap();
    drop(other);
    assert!(read_old().await.is_err());
    let (_registry, shared) = runtime(&pool, ProviderKind::Claude, parent, "gateway").await;
    assert_released_on_boot(&shared, &config, old).await;
    assert!(read_old().await.unwrap().is_none());
    retire_released(&pool).await.unwrap();
    native_boot(&shared);
    let _server = serve_bound_child(&shared, parent, child).await;
    assert!(hosted(&shared, child + 20).await);
    assert!(cutover::child_dormant(old));
    assert!(cutover::boot_snapshot().unwrap().execution(old).is_none());
    refresh(&shared).await;
    let held = |thread: u64| {
        let held = |line: &&str| {
            line.contains("native membership receipt held") && line.contains(&thread.to_string())
        };
        let log = std::fs::read_to_string(log.path()).unwrap();
        log.lines().filter(held).count()
    };
    let warned = async || {
        let warned = held(child + 20) > 0;
        warned.then_some(()).ok_or_else(|| "no warning".into())
    };
    crate::test_support::wait::poll_within(
        warned,
        Duration::from_secs(10),
        "the launched thread warns",
    )
    .await
    .unwrap();
    let seen = threads.map(|id| (host::process_readiness().is_hosted(id), held(id)));
    assert_eq!(
        seen,
        [(true, 0), (false, 0), (true, 1)],
        "{states:?}: only an execution AgentDesk launched owes a binding"
    );
    pool.close().await;
}

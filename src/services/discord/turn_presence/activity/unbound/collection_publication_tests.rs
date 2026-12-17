use super::*;
use crate::services::discord::pg_wakeup::{self, FALLBACK, Subscription, Topic};
use crate::services::discord::turn_presence::supervisor::tests::LiveSupervisor;
use std::time::Duration;
use tokio::time::Instant;

async fn notified(wake: &mut Subscription) {
    tokio::time::timeout(Duration::from_secs(5), wake.changed())
        .await
        .expect("missing presence wake");
}

async fn listen(pool: &sqlx::PgPool) -> Subscription {
    let mut wake = pg_wakeup::subscribe(pool, Topic::PresenceUnbound);
    notified(&mut wake).await;
    wake
}

async fn check_remote_changes(
    rig: &Rig,
    worker: &LiveSupervisor,
    wake: &mut Subscription,
    other_key: &str,
    mut at: Instant,
) {
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    let target = adk_session::build_namespaced_session_key(
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        &rig.name(),
    );
    sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('wake', 'wake.js', 'wake')")
        .execute(pool)
        .await
        .unwrap();
    let hold = "session_identity_unresolved";
    let idle = "no_session";
    for (statement, reason) in [
        (sqlx::query("INSERT INTO session_key_aliases (session_key, session_id) SELECT $1, id FROM sessions WHERE session_key = $2")
            .bind(&target).bind(other_key), hold),
        (sqlx::query("DELETE FROM session_key_aliases WHERE session_key = $1").bind(&target), idle),
        (sqlx::query("INSERT INTO sessions (session_key, status) VALUES ($1, 'turn_active')").bind(&target), hold),
        (sqlx::query("DELETE FROM sessions WHERE session_key = $1").bind(&target), idle),
        (sqlx::query("INSERT INTO routine_runs (id, routine_id, status, run_spec) VALUES ('run', 'wake', 'running', $1)")
            .bind(serde_json::json!({"discord_thread_id": rig.channel.to_string()})), hold),
        (sqlx::query("UPDATE routine_runs SET status = 'succeeded' WHERE id = 'run'"), idle),
    ] {
        statement.execute(pool).await.unwrap();
        notified(wake).await;
        at += LiveSupervisor::SUPERVISOR_TICK;
        worker.tick_at(at).await;
        assert_eq!(worker.state()["reason"], reason);
    }
}

#[path = "retired_codex_runtime_marker_tests.rs"]
mod retired_codex_runtime_marker_tests;

#[tokio::test(flavor = "current_thread")]
async fn idle_channels_share_one_pg_acquire_per_refresh_despite_unrelated_activity_pg() {
    use crate::logging::pg_census::test_access::acquire_census;
    use crate::services::discord::session_runtime::remember_thread_parent_for_tests;
    use crate::services::tui_o::turn_mode::TestConfirmation;

    let first = 69_189_270;
    let rig = Rig::new_on(make, first, true, false).await;
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    let total = Arc::new(AtomicUsize::new(0));
    let counter = total.clone();
    let measured = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_time_level(log::LevelFilter::Debug)
        .before_acquire(move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(true) })
        })
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let mut wake = listen(&measured).await;
    let shared = make(Some(measured));
    let mut workers = Vec::new();
    let initial = tokio::time::Instant::now();
    let (dispatch, warm) = acquire_census();
    for id in first..first + 6 {
        let channel = ChannelId::new(id);
        if channel != rig.channel {
            remember_thread_parent_for_tests(channel, rig.channel);
        }
        crate::services::discord::host_defer_gate::tests::map_channel(
            &shared,
            channel,
            &format!("s1e-{id}"),
        )
        .await;
        let turn = TestConfirmation::new(id);
        let worker = LiveSupervisor::new(shared.clone(), ProviderKind::Claude, id);
        let _capture = tracing::dispatcher::set_default(&dispatch);
        worker.tick_at(initial).await;
        assert_eq!(worker.state()["activity"], "idle", "channel {id}");
        workers.push((worker, turn));
    }
    assert!(warm("turn_presence.supervisor") > 0);
    assert!(warm("turn_presence.publish.revalidate") > 0);
    assert_eq!(warm("unscoped"), 0);
    let other = first + 99;
    let name = ProviderKind::Claude.build_tmux_session_name(&format!("s1e-{other}"));
    let key =
        adk_session::build_namespaced_session_key(&shared.token_hash, &ProviderKind::Claude, &name);
    let mut counts = Vec::new();
    let unrelated = Duration::from_secs(48);
    for elapsed in [
        Duration::from_secs(15),
        Duration::from_secs(30),
        Duration::from_secs(45),
        unrelated,
        unrelated + FALLBACK,
    ] {
        if elapsed == unrelated {
            inflight::seed_session_row_hashed(pool, &key, other, &shared.token_hash, None).await;
            notified(&mut wake).await;
        }
        if elapsed == unrelated + FALLBACK {
            assert!(shared.tmux_watchers.restore_owner_channel_for_tmux_session(
                "unrelated-owner-8926",
                ChannelId::new(other)
            ));
        }
        let (dispatch, acquires) = acquire_census();
        let _capture = tracing::dispatcher::set_default(&dispatch);
        let before = total.load(Ordering::SeqCst);
        for (index, (worker, _)) in workers.iter().enumerate().rev() {
            let state = worker.state();
            worker
                .tick_at(initial + elapsed + Duration::from_millis(index as u64))
                .await;
            assert_eq!(worker.state()["activity"], "idle");
            assert_eq!(worker.state()["generation"], state["generation"]);
        }
        let delta = total.load(Ordering::SeqCst) - before;
        assert_eq!(
            acquires("turn_presence.supervisor.digest") > 0,
            elapsed >= unrelated
        );
        assert_eq!(acquires("turn_presence.unbound"), 0);
        eprintln!(
            "elapsed={elapsed:?} idle={} acquires={delta} digest={} unscoped={}",
            workers.len(),
            acquires("turn_presence.supervisor.digest"),
            acquires("unscoped")
        );
        counts.push(delta);
    }
    assert_eq!(counts, [0, 0, 0, 1, 1]);
    check_remote_changes(
        &rig,
        &workers[0].0,
        &mut wake,
        &key,
        initial + unrelated + FALLBACK,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a2_s2_superseded_collection_preserves_live_presence_pg() {
    let id = 69_185_301;
    let rig = Rig::new_on(make, id, false, false).await;
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    let no_database = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    let watch = rig.watch();
    let (ordinary, stamp) = read(
        &no_database,
        &ProviderKind::Claude,
        rig.channel,
        watch.clone(),
    )
    .await;
    assert_eq!(
        ordinary,
        observed(Activity::Unknown, "session_probe_failed")
    );
    assert!(stamp.snapshot.is_none());
    let ordinary_callbacks = AtomicUsize::new(0);
    assert!(
        stamp
            .publish(&watch, || {
                ordinary_callbacks.fetch_add(1, Ordering::SeqCst);
            })
            .await
            .is_some(),
        "an ordinary database error must retain its publishable Unknown"
    );
    assert_eq!(ordinary_callbacks.load(Ordering::SeqCst), 1);

    let mut wake = listen(rig.shared.pg_pool.as_ref().unwrap()).await;
    let supervisor = Arc::new(LiveSupervisor::new(
        rig.shared.clone(),
        ProviderKind::Claude,
        id,
    ));
    let initial = tokio::time::Instant::now();
    supervisor.tick_at(initial).await;
    let before = supervisor.state();
    assert_eq!(before["activity"], "idle");
    assert_eq!(before["reason"], "no_session");
    assert!(before["generation"].as_u64().unwrap() > 0);

    let pause = Arc::new(Pause {
        at: 1,
        count: AtomicUsize::new(0),
        entered: Default::default(),
        resume: Default::default(),
    });
    lock(&PAUSES).insert(id, pause.clone());
    let _pause = PauseGuard(id);
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        supervisor.tick_at(initial + LiveSupervisor::SUPERVISOR_TICK),
    )
    .await
    .expect("an unchanged idle tick must skip PG collection");
    assert_eq!(pause.count.load(Ordering::SeqCst), 0);
    sqlx::query(
        "INSERT INTO sessions (session_key, status, channel_id) VALUES ($1, 'disconnected', $2)",
    )
    .bind(format!("a2-s2-refresh-{id}"))
    .bind(id.to_string())
    .execute(rig.shared.pg_pool.as_ref().unwrap())
    .await
    .unwrap();
    notified(&mut wake).await;
    let ticking = supervisor.clone();
    let task = tokio::spawn(async move {
        ticking
            .tick_at(initial + LiveSupervisor::SUPERVISOR_TICK * 2)
            .await;
    });
    tokio::time::timeout(std::time::Duration::from_secs(20), pause.entered.notified())
        .await
        .expect("live supervisor did not reach its first collected files");
    let foreign = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    let bumped = foreign
        .tmux_watchers
        .restore_owner_channel_for_tmux_session(
            &format!("AgentDesk-codex-a2-unrelated-{id}"),
            ChannelId::new(id + 1),
        );
    pause.resume.notify_one();
    task.await.unwrap();
    assert!(
        bumped,
        "an unrelated registry must advance the global owner epoch"
    );
    let after = supervisor.state();
    assert_eq!(
        after, before,
        "a superseded collection must not publish or flicker real Presence"
    );
    supervisor.tick().await;
    let recovered = supervisor.state();
    assert_eq!(recovered["activity"], "idle");
    assert_eq!(
        recovered["generation"], before["generation"],
        "the following stable tick must not repair an Idle-to-Unknown flicker"
    );
    eprintln!(
        "A2_S2_REAL_PRESENCE superseded_updates=0 activity_transitions=0 ordinary_unknown_callbacks=1"
    );
}

/// An unbound channel held as Unknown re-collected its PG snapshot on every 3 s tick; an
/// unchanged hold now waits for the same refresh as an unchanged Idle.
#[tokio::test(flavor = "current_thread")]
async fn unchanged_unbound_hold_skips_pg_collection_until_refresh_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedOwner, HostedState, test_support::record,
    };
    let id = 69_189_261;
    let live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let rig = Rig::with_schema_on(make, id, true, false, live, Some(241)).await;
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    let name = ProviderKind::Claude.build_tmux_session_name(&format!("s8926-{id}"));
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: rig.shared.token_hash.clone(),
        channel_id: id.to_string(),
        logical_key: name.clone(),
        owner_node: "test-node".into(),
        runtime_root: rig.root.path().display().to_string(),
    };
    let key = crate::services::discord::adk_session::build_namespaced_session_key(
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        &name,
    );
    let execution = record(&owner, "hold-skip-execution", HostedState::Pending);
    let pool: &sqlx::PgPool = rig.shared.pg_pool.as_ref().unwrap();
    crate::services::discord::inflight::seed_session_row_hashed(
        pool,
        &key,
        id,
        &rig.shared.token_hash,
        Some(serde_json::to_value(execution).unwrap()),
    )
    .await;
    let listener = listen(pool).await;
    let supervisor = LiveSupervisor::new(rig.shared.clone(), ProviderKind::Claude, id);
    drop(listener);
    let initial = tokio::time::Instant::now();
    supervisor.tick_at(initial).await;
    let before = supervisor.state();
    assert_eq!(before["reason"], "session_identity_unresolved");

    let count = Arc::new(Pause {
        at: usize::MAX,
        count: AtomicUsize::new(0),
        entered: Default::default(),
        resume: Default::default(),
    });
    lock(&PAUSES).insert(id, count.clone());
    let _count = PauseGuard(id);
    supervisor
        .tick_at(initial + LiveSupervisor::SUPERVISOR_TICK)
        .await;
    assert_eq!(
        count.count.load(Ordering::SeqCst),
        0,
        "an unchanged hold must skip PG collection"
    );
    assert_eq!(supervisor.state()["generation"], before["generation"]);
    supervisor.tick_at(initial + FALLBACK).await;
    assert_eq!(
        count.count.load(Ordering::SeqCst),
        0,
        "an unchanged 60 s fallback reuses the shared digest and skips full PG re-collection"
    );
    assert_eq!(supervisor.state()["reason"], "session_identity_unresolved");
    assert_eq!(supervisor.state()["generation"], before["generation"]);

    sqlx::query("DELETE FROM sessions WHERE session_key = $1")
        .bind(&key)
        .execute(pool)
        .await
        .unwrap();
    supervisor
        .tick_at(initial + FALLBACK * 2 - LiveSupervisor::SUPERVISOR_TICK)
        .await;
    assert_eq!(supervisor.state()["reason"], "session_identity_unresolved");
    supervisor.tick_at(initial + FALLBACK * 2).await;
    assert!(
        count.count.load(Ordering::SeqCst) > 0,
        "a remote DB change triggers full PG re-collection at the 60 s fallback"
    );
    assert_eq!(supervisor.state()["activity"], "idle");
    assert_eq!(supervisor.state()["reason"], "no_session");
}

#[tokio::test(flavor = "current_thread")]
async fn idle_unbound_skips_recollection_and_transient_superseded_never_publishes_pg() {
    use crate::services::discord::queue_dispatch::kickoff::install_owner_race_pause;

    let id = 69_189_262;
    let rig = Rig::new_on(make, id, false, false).await;
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    let supervisor = LiveSupervisor::new(rig.shared.clone(), ProviderKind::Claude, id);
    let initial = tokio::time::Instant::now();
    supervisor.tick_at(initial).await;
    assert_eq!(supervisor.state()["reason"], "no_session");

    let count = Arc::new(Pause {
        at: usize::MAX,
        count: AtomicUsize::new(0),
        entered: Default::default(),
        resume: Default::default(),
    });
    lock(&PAUSES).insert(id, count.clone());
    let _count = PauseGuard(id);
    for tick in 1..=10 {
        supervisor
            .tick_at(initial + LiveSupervisor::SUPERVISOR_TICK * tick)
            .await;
    }
    let idle_recollects = count.count.load(Ordering::SeqCst);

    let watch = rig.watch();
    let (entered, resume) =
        install_owner_race_pause(rig.channel, "activity_before_final_publication");
    let (shared, watch_for_read, channel) = (rig.shared.clone(), watch.clone(), rig.channel);
    let task =
        tokio::spawn(
            async move { read(&shared, &ProviderKind::Claude, channel, watch_for_read).await },
        );
    tokio::time::timeout(std::time::Duration::from_secs(20), entered.notified())
        .await
        .expect("validate_collected did not reach publication pause");
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (drop_tx, drop_rx) = std::sync::mpsc::channel();
    let watch_thread = watch.clone();
    let holder = std::thread::spawn(move || {
        let _guard = lock(&watch_thread);
        held_tx.send(()).unwrap();
        let _ = drop_rx.recv_timeout(std::time::Duration::from_secs(20));
    });
    held_rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .unwrap();
    resume.notify_one();
    let (answer, stamp) = task.await.unwrap();
    let _ = drop_tx.send(());
    crate::test_support::wait::join_within(holder, crate::test_support::wait::WAIT_CAP);
    assert_eq!(answer, observed(Activity::Unknown, "superseded"));
    let published_superseded = stamp.publish(&watch, || ()).await.is_some();
    assert_eq!(
        (idle_recollects, published_superseded),
        (0, false),
        "idle ticks must skip full unbound PG re-collection and transient validate_collected rejection must never publish"
    );
}

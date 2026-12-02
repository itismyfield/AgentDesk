//! Tests for `gateway_lease`.
//!
//! Split out of `gateway_lease.rs` (#4356): the file crossed the 700-LoC
//! namespace cap once these gained coverage of self-id resolution.

use super::create_gateway_self_fence_restart_request;
use super::*;
use crate::services::provider::ProviderKind;
use serde_json::json;

fn observability_capture() -> (tracing::subscriber::DefaultGuard, std::fs::File) {
    let file = tempfile::tempfile().unwrap();
    let reader = file.try_clone().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || file.try_clone().unwrap())
        .finish();
    (tracing::subscriber::set_default(subscriber), reader)
}

fn observability_logs(mut reader: std::fs::File) -> String {
    use std::io::{Read, Seek, SeekFrom};
    reader.seek(SeekFrom::Start(0)).unwrap();
    let mut logs = String::new();
    reader.read_to_string(&mut logs).unwrap();
    eprintln!("{logs}");
    logs
}

fn observability_breaker() -> GatewayHandbackBreaker {
    GatewayHandbackBreaker::with_sources(
        "claude",
        "discord_7465737467617465",
        None,
        || 0,
        Default::default,
    )
}

#[test]
fn gateway_self_fence_publishes_process_restart_marker() {
    let root = tempfile::tempdir().expect("restart marker root");
    let nonce = "gateway-self-fence-test";
    assert!(
        create_gateway_self_fence_restart_request(root.path(), &ProviderKind::Codex, nonce)
            .expect("publish gateway self-fence request")
    );
    let marker = std::fs::read_to_string(root.path().join("restart_pending"))
        .expect("read canonical restart marker");
    assert!(marker.lines().any(|line| line == format!("nonce={nonce}")));
    assert!(
        marker
            .lines()
            .any(|line| line == "reason=gateway_lease_self_fence")
    );
    assert!(marker.lines().any(|line| line == "provider=codex"));
}

#[test]
fn failed_lease_does_not_authorize_worker_or_poller_startup() {
    assert!(!GatewayLeaseOutcome::Failed.starts_provider_runtime());
    assert!(GatewayLeaseOutcome::Standby.starts_provider_runtime());
    assert!(GatewayLeaseOutcome::Proceed(None).starts_provider_runtime());
}

fn cluster(enabled: bool, preferred: Option<&str>) -> crate::config::ClusterConfig {
    crate::config::ClusterConfig {
        enabled,
        gateway_preferred_instance_id: preferred.map(str::to_string),
        ..Default::default()
    }
}

/// #4356. The tests above all *hand* the self-id to the pure function, so they
/// could not see that the caller derived it from
/// `resolve_self_instance_id_without_config()` — which returns `hostname-pid`
/// until `cluster::bootstrap` populates `SELF_INSTANCE_ID`, and the gateway
/// acquires its lease before that happens. The preferred node never recognized
/// itself in production.
///
/// `SELF_INSTANCE_ID` is deliberately left unset here: that is exactly the state
/// at gateway-acquire time, and the configured id must still win.
#[tokio::test]
async fn self_id_is_read_from_config_not_from_the_bootstrap_race() {
    let mut cluster = cluster(true, Some("mac-book-release"));
    cluster.instance_id = Some("mac-book-release".to_string());

    let self_id = resolve_self_instance_id_for_preference(&cluster).await;

    assert_eq!(self_id, "mac-book-release");
    let pref = resolve_gateway_preference(&cluster, self_id).expect("preference");
    assert!(
        pref.self_is_preferred(),
        "the configured preferred node must recognize itself before cluster bootstrap runs"
    );
}

fn waiting_node(instance_id: &str, status: &str, waiting: &[&str]) -> serde_json::Value {
    json!({
        "instance_id": instance_id,
        "status": status,
        "capabilities": { "discord_gateway": { "waiting_providers": waiting } },
    })
}

fn snapshot_root() -> (
    tempfile::TempDir,
    crate::config_live_reload::TestLiveGuard,
    [crate::config::TestEnvVarGuard; 2],
) {
    let root = tempfile::tempdir().unwrap();
    let live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let paths = [
        crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        ),
        crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &root.path().join("config.yaml"),
        ),
    ];
    (root, live, paths)
}

async fn execution_owner_rows(pool: &sqlx::PgPool, channel: u64) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        "SELECT to_jsonb(o) FROM intake_session_owners o
          WHERE provider = 'claude' AND raw_channel_id = $1 ORDER BY generation",
    )
    .bind(channel.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Losing the gateway transport stops Discord intake, not native execution: the PG execution
/// owner, the permit it grants and the channel's provider session all survive the self-fence.
#[tokio::test]
async fn gateway_self_fence_keeps_the_execution_owner_and_native_session_pg() {
    use crate::services::tui_o::ownership::execution;
    let root = crate::config::TestRuntimeRootGuard::new();
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let channel = 5_100_800_001;
    execution::tests::admission(&pool, "claude", channel, "fenced-node").await;
    let owners = execution_owner_rows(&pool, channel).await;
    let read = || execution::read(&pool, "claude", channel, "fenced-node", || Ok(false));
    let permit = read()
        .await
        .unwrap()
        .expect("the admitted owner grants execution");

    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let channel_id = serenity::ChannelId::new(channel);
    let session = crate::services::discord::DiscordSession {
        session_id: Some("native-session".into()),
        memento_context_loaded: false,
        memento_reflected: false,
        current_path: None,
        history: Vec::new(),
        pending_uploads: Default::default(),
        cleared: false,
        channel_id: Some(channel),
        channel_name: Some("fenced".into()),
        category_name: None,
        last_active: tokio::time::Instant::now(),
        worktree: None,
        born_generation: shared.restart.current_generation,
    };
    shared
        .core
        .lock()
        .await
        .sessions
        .insert(channel_id, session);
    shared
        .bot_connected
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let http = Arc::new(serenity::Http::new("unused-token"));
    let (shard_manager, _) =
        serenity::gateway::ShardManager::new(serenity::gateway::ShardManagerOptions {
            data: Arc::new(serenity::prelude::RwLock::new(
                serenity::prelude::TypeMap::new(),
            )),
            event_handlers: vec![],
            raw_event_handlers: vec![],
            framework: Arc::new(std::sync::OnceLock::new()),
            shard_index: 0,
            shard_init: 0,
            shard_total: 1,
            ws_url: Arc::new(tokio::sync::Mutex::new("ws://127.0.0.1:1".into())),
            cache: Arc::new(serenity::Cache::new()),
            http,
            intents: serenity::GatewayIntents::empty(),
            presence: None,
        });

    self_fence_gateway(&shared, &ProviderKind::Claude, &shard_manager).await;

    assert!(
        !shared
            .bot_connected
            .load(std::sync::atomic::Ordering::SeqCst)
            && root.path().join("restart_pending").exists(),
        "premise: the self-fence ran"
    );
    assert_eq!(
        execution_owner_rows(&pool, channel).await,
        owners,
        "transport loss must not end or transfer the execution owner"
    );
    let after = read()
        .await
        .unwrap()
        .expect("the owner still grants execution");
    assert!(
        after.same_execution_for_test(&permit),
        "{after:?} != {permit:?}"
    );
    assert_eq!(
        shared.core.lock().await.sessions[&channel_id]
            .session_id
            .as_deref(),
        Some("native-session"),
        "transport loss must not clear the native provider session"
    );
    pool.close().await;
    fixture.drop().await;
}

async fn audit_health_statements(registry: &health::HealthRegistry, pool: &sqlx::PgPool) {
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use sqlx::Connection;
    let path = std::env::var("I7924_PG_LOG")
        .expect("I7924_PG_LOG required for the requested health statement audit");
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let begin = format!("I7924_HEALTH_BEGIN_{nonce}");
    let end = format!("I7924_HEALTH_END_{nonce}");
    // Keep sentinel traffic off the pool so its return cleanup stays outside the audit.
    let mut sentinel = sqlx::PgConnection::connect_with(&pool.connect_options())
        .await
        .unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("SELECT '{begin}'").as_str()))
        .execute(&mut sentinel)
        .await
        .unwrap();
    for _ in 0..5 {
        health::build_health_snapshot(registry).await;
    }
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("SELECT '{end}'").as_str()))
        .execute(&mut sentinel)
        .await
        .unwrap();
    let log = await_within(
        async {
            loop {
                let log = std::fs::read_to_string(&path).expect("read health statement log");
                if log.contains(&end) {
                    break log;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        },
        WAIT_CAP,
    )
    .await;
    let after_begin = log.find(&begin).expect("begin sentinel must reach the log");
    let after_begin = after_begin + log[after_begin..].find('\n').unwrap() + 1;
    let end_marker = log.find(&end).unwrap();
    let before_end = log[..end_marker].rfind('\n').map_or(0, |i| i + 1);
    assert_eq!(
        log[after_begin..before_end].trim(),
        "",
        "health requests issued PostgreSQL statements between confirmed sentinels"
    );
    eprintln!("HEALTH_STATEMENTS requests=5 new_statements=0 confirmed_sentinels=2 log={path}");
}

mod preferred_holder {
    use super::*;
    use crate::db::postgres::AdvisoryLockLease;
    use crate::services::discord::runtime_bootstrap::gateway_lease_recovery::gateway_lease_application_name_for;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    const TOKEN: &str = "discord_7465737467617465";
    const HOME_PID: u32 = 4242;

    async fn advertise_home(pool: &sqlx::PgPool, grace_secs: u64) -> Arc<SharedData> {
        let mut config = crate::config::Config::default();
        config.data.dir = crate::config::runtime_root().unwrap().join("data");
        config.cluster.enabled = true;
        config.cluster.instance_id = Some("backup".into());
        config.cluster.gateway_preferred_instance_id = Some("home".into());
        config.cluster.gateway_yield_grace_secs = grace_secs;
        crate::config_live_reload::install(config);
        sqlx::query(
            "INSERT INTO worker_nodes(instance_id, process_id, status, last_heartbeat_at, capabilities)
                     VALUES ('home', $1, 'online', NOW(), $2)",
        )
        .bind(HOME_PID as i32)
        .bind(json!({"discord_gateway": {"waiting_providers": ["claude"]}}))
        .execute(pool)
        .await
        .unwrap();
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()))
    }

    async fn hold(pool: &sqlx::PgPool, token: &str, node: &str, pid: u32) -> AdvisoryLockLease {
        AdvisoryLockLease::try_acquire_named_expiring(
            pool,
            discord_gateway_lock_id(token),
            "preferred holder test",
            gateway_lease_application_name_for(node, pid, "claude"),
            None,
        )
        .await
        .unwrap()
        .unwrap()
    }

    async fn start_backup(shared: &Arc<SharedData>) -> GatewayLeaseOutcome {
        run_bot_acquire_gateway_lease(
            shared,
            TOKEN,
            &ProviderKind::Claude,
            &Arc::new(AtomicUsize::new(0)),
            &Arc::new(AtomicBool::new(true)),
            &Arc::new(health::HealthRegistry::new()),
            0,
            &mut GatewayHandbackBreaker::for_owner("claude", TOKEN),
        )
        .await
    }

    #[tokio::test]
    async fn preferred_holder_at_boot_enters_standby_before_first_poll_pg() {
        let (_root, _live, _paths) = snapshot_root();
        let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let shared = advertise_home(&pool, 90).await;
        let held = hold(&pool, TOKEN, "home", HOME_PID).await;
        let (_capture, reader) = observability_capture();
        let outcome = tokio::time::timeout(Duration::from_secs(3), start_backup(&shared)).await;
        held.unlock().await.unwrap();
        pool.close().await;
        fixture.drop().await;
        assert!(
            matches!(outcome, Ok(GatewayLeaseOutcome::Standby)),
            "confirmed preferred holder must settle before the first 5s poll"
        );
        let view = shared.restart.gateway_lease_diagnostics.projection();
        assert_eq!(view.last_result, Some(LeaseResult::Held));
        assert!(!view.results.contains_key(&LeaseResult::Waiting));
        assert!(!observability_logs(reader).contains("still waiting after"));
    }

    #[tokio::test]
    async fn stalled_preferred_holder_lookup_allows_restart_pg() {
        use sqlx::Connection;

        let (root, _live, _paths) = snapshot_root();
        let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        // Only the holder query reads mode. Diagnostics can still read the lock snapshot.
        sqlx::raw_sql(
            "CREATE SCHEMA holder_timeout;
             CREATE FUNCTION holder_timeout.wait_for_holder(mode text) RETURNS text
                 LANGUAGE plpgsql STABLE AS $$
             BEGIN
                 PERFORM pg_advisory_xact_lock(914802700);
                 RETURN mode;
             END
             $$;
             CREATE VIEW holder_timeout.pg_locks AS
             SELECT l.locktype, l.granted, l.database, l.classid, l.objid, l.objsubid, l.pid,
                    holder_timeout.wait_for_holder(l.mode) AS mode
               FROM pg_catalog.pg_locks l",
        )
        .execute(&pool)
        .await
        .unwrap();
        let startup_pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .after_connect(|connection, _| {
                Box::pin(async move {
                    sqlx::query("SET search_path = holder_timeout, public, pg_catalog")
                        .execute(connection)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(
                (*pool.connect_options())
                    .clone()
                    .application_name("preferred-holder-timeout-test"),
            )
            .await
            .unwrap();
        let shared = advertise_home(&startup_pool, 90).await;
        let held = hold(&pool, TOKEN, "home", HOME_PID).await;
        let mut blocker = sqlx::PgConnection::connect_with(&pool.connect_options())
            .await
            .unwrap();
        let mut barrier = blocker.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(914802700)")
            .execute(&mut *barrier)
            .await
            .unwrap();
        let publish_restart = async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                                 WHERE application_name = 'preferred-holder-timeout-test'
                                   AND wait_event = 'advisory')",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            create_gateway_self_fence_restart_request(
                root.path(),
                &ProviderKind::Claude,
                "test-restart",
            )
        };
        let started = tokio::time::Instant::now();
        let (outcome, marker) = tokio::join!(
            tokio::time::timeout(Duration::from_secs(4), start_backup(&shared)),
            tokio::time::timeout(Duration::from_secs(2), publish_restart),
        );
        let elapsed = started.elapsed();
        barrier.rollback().await.unwrap();
        blocker.close().await.unwrap();
        held.unlock().await.unwrap();
        startup_pool.close().await;
        pool.close().await;
        fixture.drop().await;

        assert_eq!(
            marker,
            Ok(Ok(true)),
            "publish while the holder query is blocked"
        );
        assert!(
            matches!(outcome, Ok(GatewayLeaseOutcome::Standby)),
            "a blocked holder query must time out so startup can see the restart request"
        );
        assert!(elapsed >= Duration::from_secs(2));
        assert_eq!(
            shared.restart.gateway_lease_diagnostics.projection().tries,
            0
        );
    }
}

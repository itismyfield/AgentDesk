//! Tests for `gateway_lease`.
//!
//! Split out of `gateway_lease.rs` (#4356): the file crossed the 700-LoC
//! namespace cap once these gained coverage of self-id resolution.

use super::*;
use super::{SelfFenceReason, create_gateway_self_fence_restart_request};
use crate::services::cluster::readiness::ScopedExecutionProbe;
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

#[tokio::test(flavor = "current_thread")]
async fn expired_gateway_reacquire_keeps_the_keepalive_running_pg() {
    use crate::config::runtime_profile::GatewayHandbackBreakerConfig;
    use crate::db::postgres::AdvisoryLockLease;
    use crate::services::tui_o::ownership::GatewayOwnership;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TOKEN: &str = "discord_6b30386578707274";
    let (root, _live, _paths) = snapshot_root();
    let mut config = crate::config::Config::default();
    config.data.dir = root.path().join("data");
    config.cluster.gateway_lease_idle_expiry_secs = 1;
    crate::config_live_reload::install(config);
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    tenure_gate::begin(&shared, Some("preferred"));
    let provider = ProviderKind::Unsupported("gateway-reacquire-expiry-test".into());
    let lease = AdvisoryLockLease::try_acquire_named_expiring(
        &pool,
        discord_gateway_lock_id(TOKEN),
        "gateway expiry fixture",
        gateway_lease_application_name(&provider),
        None,
    )
    .await
    .unwrap()
    .unwrap();
    let pid = lease.session().pid;
    let after_delay = Arc::new(tokio::sync::Notify::new());
    let notify = after_delay.clone();
    let calls = AtomicUsize::new(0);
    let breaker = GatewayHandbackBreaker::with_sources(
        provider.as_str(),
        TOKEN,
        None,
        || 0,
        move || {
            if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                std::thread::sleep(Duration::from_secs(1));
                notify.notify_one();
            }
            GatewayHandbackBreakerConfig {
                enabled: false,
                ..Default::default()
            }
        },
    );
    let task = run_bot_spawn_gateway_lease_keepalive(
        lease,
        &shared,
        &provider,
        TOKEN.into(),
        test_shard_manager(),
        breaker,
    )
    .expect("fixture starts with a valid grant");
    tokio::task::yield_now().await;
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT pg_terminate_backend($1, 5000)")
            .bind(pid)
            .fetch_one(&pool)
            .await
            .unwrap()
    );

    tokio::time::pause();
    tokio::time::advance(DISCORD_GATEWAY_LEASE_KEEPALIVE_INTERVAL).await;
    tokio::time::resume();
    await_within(after_delay.notified(), WAIT_CAP).await;
    let observed = shared.restart.gateway_lease_diagnostics.projection();
    assert_eq!(observed.results.get(&LeaseResult::Acquired), Some(&1));
    assert!(
        !task.join.is_finished(),
        "an expired re-acquisition must not retire the live run"
    );
    assert_eq!(task.gate.current(), GatewayOwnership::Unknown);
    assert_eq!(task.gate.admit(|epoch| epoch), None);
    assert_eq!(tenure_gate::tenure_sequence(&shared), Some(0));

    let change = task.gate.gateway_change_for_test();
    tokio::time::pause();
    tokio::time::advance(DISCORD_GATEWAY_LEASE_KEEPALIVE_INTERVAL).await;
    tokio::time::resume();
    await_within(change, WAIT_CAP).await.unwrap();
    let resumed = task.gate.admit(|epoch| epoch).unwrap();
    assert!(resumed > task.run);
    assert_eq!(tenure_gate::tenure_sequence(&shared), Some(1));
    assert!(
        task.gate
            .apply_gateway(GatewayTransition::Close(task.run))
            .is_ok()
    );
    task.join.abort();
    let _ = await_within(task.join, WAIT_CAP).await;
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn gateway_observability_snapshot_timeout_preserves_held_and_budget_pg() {
    use sqlx::Connection;

    let (_root, _live, _paths) = snapshot_root();
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let token = "discord_7465737467617465";
    let key = discord_gateway_lock_id(token);
    let held = try_acquire_discord_gateway_lease(&pool, token, &ProviderKind::Claude)
        .await
        .unwrap()
        .unwrap();
    // Only pooled diagnostics see this view; real lease tries use dedicated connections.
    sqlx::raw_sql(
        "CREATE SCHEMA diagnostic_timeout;
         CREATE VIEW diagnostic_timeout.pg_locks AS
         SELECT l.* FROM pg_catalog.pg_locks l
         CROSS JOIN (SELECT pg_advisory_xact_lock(914802699)) barrier",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut blocker = sqlx::PgConnection::connect_with(&pool.connect_options())
        .await
        .unwrap();
    let (_capture, reader) = observability_capture();
    for block_query in [true, false] {
        sqlx::query("SELECT pg_advisory_lock(914802699)")
            .execute(&mut blocker)
            .await
            .unwrap();
        let diagnostic_pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .after_connect(|connection, _| {
                Box::pin(async move {
                    sqlx::query("SET search_path = diagnostic_timeout, pg_catalog")
                        .execute(connection)
                        .await?;
                    Ok(())
                })
            })
            .connect_with((*pool.connect_options()).clone())
            .await
            .unwrap();
        let mut connection = diagnostic_pool.acquire().await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *connection)
            .await
            .unwrap();
        let occupied = if block_query {
            drop(connection);
            None
        } else {
            Some(connection)
        };
        let diagnostics = Diagnostics::default();
        diagnostics.context(&diagnostic_pool, "standby", "claude", key);
        let mut breaker = observability_breaker();
        let started = std::time::Instant::now();
        let (result, blocked) = tokio::join!(
            tokio::time::timeout(
                Duration::from_secs(3),
                try_acquire_observing_handback(
                    &diagnostic_pool,
                    token,
                    &ProviderKind::Claude,
                    &mut breaker,
                    &diagnostics,
                ),
            ),
            tokio::time::timeout(Duration::from_secs(3), async {
                if block_query {
                    loop {
                        let waiting: bool = sqlx::query_scalar(
                            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                         WHERE pid = $1 AND wait_event = 'advisory'
                           AND query LIKE 'SELECT l.pid,%')",
                        )
                        .bind(pid)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                        if waiting {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
            }),
        );
        let elapsed = started.elapsed();
        let first = serde_json::to_value(diagnostics.projection()).unwrap();
        drop(occupied);
        sqlx::query("SELECT pg_advisory_unlock(914802699)")
            .execute(&mut blocker)
            .await
            .unwrap();
        let retry = if result.is_ok() {
            Some(
                tokio::time::timeout(
                    Duration::from_millis(300),
                    try_acquire_observing_handback(
                        &diagnostic_pool,
                        token,
                        &ProviderKind::Claude,
                        &mut breaker,
                        &diagnostics,
                    ),
                )
                .await,
            )
        } else {
            None
        };
        diagnostic_pool.close().await;
        blocked.expect("the real snapshot SELECT must reach the advisory lock wait");
        assert!(
            result
                .expect("diagnostic timeout must return the real held result within 3s")
                .unwrap()
                .is_none()
        );
        assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
        assert_eq!(first["last_result"], "held");
        assert_eq!(first["tries"], 1);
        assert_eq!(first["results"]["held"], 1);
        assert_eq!(first["snapshot_status"], "err");
        assert_eq!(first["snapshot_attempts"], 1);
        assert_eq!(first["snapshot_failures"], 1);
        assert!(first["holder"].is_null());
        assert!(retry.unwrap().unwrap().unwrap().is_none());
        let next = serde_json::to_value(diagnostics.projection()).unwrap();
        assert_eq!(next["tries"], 2);
        assert_eq!(next["last_result"], "held");
        assert_eq!(next["results"]["held"], 2);
        assert!(next["results"]["err"].is_null());
        assert!(next["results"]["refused_while_free"].is_null());
        assert_eq!(next["snapshot_attempts"], 1, "timeout consumes the budget");
        assert_eq!(next["snapshot_failures"], 1);
        eprintln!(
            "SNAPSHOT_TIMEOUT query_blocked={block_query} elapsed={elapsed:?} first={first} next={next}"
        );
    }
    assert_eq!(
        observability_logs(reader)
            .matches("⏳ GATEWAY-LEASE: waiting for adoption")
            .count(),
        2,
        "both timeout paths must reach the summary without duplicate minute lines"
    );
    blocker.close().await.unwrap();
    held.unlock().await.unwrap();
    pool.close().await;
    fixture.drop().await;
}

#[test]
fn gateway_self_fence_publishes_process_restart_marker() {
    // A fresh marker logs exactly one success line; a second attempt does not.
    let (_capture, reader) = observability_capture();
    let root = tempfile::tempdir().expect("restart marker root");
    let nonce = "gateway-self-fence-test";
    let (codex, reason) = (&ProviderKind::Codex, SelfFenceReason::LeaseHeld);
    let publish = |n| create_gateway_self_fence_restart_request(root.path(), codex, n, reason);
    assert!(publish(nonce).expect("publish gateway self-fence request"));
    assert!(!publish("gateway-self-fence-second").expect("existing marker is valid"));
    let logs = observability_logs(reader);
    let published = "restart_pending published reason=gateway_lease_held provider=codex \
                     nonce=gateway-self-fence-test";
    assert_eq!(logs.matches(published).count(), 1, "{logs}");
    assert_eq!(logs.matches("restart_pending published").count(), 1);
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

/// #4351 review (cdx, REJECT round 1). The preferred node's dcserver can be
/// up and heartbeating while its bot never starts — no token for this
/// provider, a startup failure, or an acquire that gave up. Yielding on
/// `status == "online"` alone handed the gateway to nobody: the holder
/// released, self-fenced, restarted, re-acquired, and yielded again — an
/// outage loop. Only a live `waiting_providers` advertisement may trigger a
/// yield.
#[test]
fn never_yields_to_a_preferred_node_that_is_merely_online() {
    let no_capability = vec![json!({"instance_id": "mac-book-release", "status": "online"})];
    assert!(!should_yield_to_preferred(
        &no_capability,
        "mac-book-release",
        "claude"
    ));

    let up_but_not_contending = vec![waiting_node("mac-book-release", "online", &[])];
    assert!(!should_yield_to_preferred(
        &up_but_not_contending,
        "mac-book-release",
        "claude"
    ));

    // Bot for the *other* provider is waiting; ours is not.
    let other_provider_only = vec![waiting_node("mac-book-release", "online", &["codex"])];
    assert!(!should_yield_to_preferred(
        &other_provider_only,
        "mac-book-release",
        "claude"
    ));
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

#[tokio::test]
async fn preferred_wait_recovers_from_acquire_error_after_held_but_never_calls_it_held_pg() {
    let (root, _live, _paths) = snapshot_root();
    let mut config = crate::config::Config::default();
    config.data.dir = root.path().join("data");
    crate::config_live_reload::install(config);
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Claude;
    let token = "discord_preferred_wait_retry_fixture";
    let mut held = try_acquire_discord_gateway_lease(&pool, token, &provider)
        .await
        .unwrap();
    assert!(held.is_some());
    let mut calls = 0;
    let mut breaker = GatewayHandbackBreaker::for_owner("claude", token);
    let result = acquire_as_preferred_gateway_with(
        &pool,
        token,
        &provider,
        &shared,
        &mut breaker,
        async |pool: &sqlx::PgPool,
               token: &str,
               provider: &ProviderKind,
               breaker: &mut GatewayHandbackBreaker,
               diagnostics: &Diagnostics| {
            calls += 1;
            if calls == 2 {
                return Err("transient acquisition failure".into());
            }
            if calls == 3 {
                held.take().unwrap().unlock().await.unwrap();
            }
            try_acquire_observing_handback(pool, token, provider, breaker, diagnostics).await
        },
    )
    .await;
    let Ok(GatewayLeaseAttempt::Acquired(grant)) = result else {
        panic!("preferred wait must acquire after a confirmed held lease and one PG error");
    };
    assert_eq!(calls, 3);
    assert!(grant.waiter.is_some());
    grant.lease.unlock().await.unwrap();
    drop(grant.waiter);
    let initial_error = acquire_as_preferred_gateway_with(
        &pool,
        token,
        &provider,
        &shared,
        &mut breaker,
        async |_, _, _, _, _| Err("unconfirmed ownership".into()),
    )
    .await;
    assert!(matches!(initial_error, Err(error) if error == "unconfirmed ownership"));

    let mut calls = 0;
    let stopped_error = acquire_as_preferred_gateway_with(
        &pool,
        token,
        &provider,
        &shared,
        &mut breaker,
        async |_, _, _, _, _| {
            calls += 1;
            if calls == 1 {
                return Ok(None);
            }
            shared.restart.shutting_down.store(true, Ordering::SeqCst);
            Err("unconfirmed during shutdown".into())
        },
    )
    .await;
    assert!(matches!(stopped_error, Err(error) if error == "unconfirmed during shutdown"));
    assert_eq!(calls, 2);
    pool.close().await;
    fixture.drop().await;
}

mod gateway_admission {
    use super::*;

    const TOKEN: &str = "discord_7465737467617465";

    fn cluster_config(root: &std::path::Path, preferred: Option<&str>) {
        let mut config = crate::config::Config::default();
        config.data.dir = root.join("data");
        config.cluster.enabled = true;
        config.cluster.instance_id = Some("mini".into());
        config.cluster.gateway_preferred_instance_id = preferred.map(str::to_owned);
        crate::config_live_reload::install(config);
    }

    async fn publish_capable_peer(pool: &sqlx::PgPool, token_hash: &str) {
        use crate::services::cluster::intake_worker_capabilities::{
            GatewayCandidate, capabilities_with_runtime_state,
        };
        let capabilities = {
            let _ready = ScopedExecutionProbe::install(&[("claude", true)]);
            let _candidate = GatewayCandidate::register("claude", token_hash);
            capabilities_with_runtime_state(&json!({}))
        };
        sqlx::query("INSERT INTO worker_nodes(instance_id,status,last_heartbeat_at,capabilities) VALUES ('book','online',NOW(),$1) ON CONFLICT (instance_id) DO UPDATE SET capabilities = EXCLUDED.capabilities, last_heartbeat_at = EXCLUDED.last_heartbeat_at")
            .bind(capabilities).execute(pool).await.unwrap();
    }

    async fn startup(pool: &sqlx::PgPool) -> (Arc<SharedData>, GatewayLeaseOutcome) {
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let outcome = run_bot_acquire_gateway_lease(
            &shared,
            TOKEN,
            &ProviderKind::Claude,
            &ReconcileBarrier::new(0, Arc::new(health::HealthRegistry::new()), 0),
            &mut observability_breaker(),
        )
        .await;
        (shared, outcome)
    }

    #[tokio::test]
    async fn unavailable_execution_skips_startup_acquisition_before_advertising_pg() {
        let (root, _live, _paths) = snapshot_root();
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        publish_capable_peer(&pool, TOKEN).await;
        let _readiness = ScopedExecutionProbe::install(&[("claude", false)]);
        for preferred in [None, Some("mini"), Some("book")] {
            cluster_config(root.path(), preferred);
            let (shared, outcome) = startup(&pool).await;
            assert!(matches!(outcome, GatewayLeaseOutcome::Standby));
            assert_eq!(
                shared.restart.gateway_lease_diagnostics.projection().tries,
                0
            );
            assert!(
                shared
                    .restart
                    .gateway_waiter_cancellation
                    .lock()
                    .unwrap()
                    .is_none()
            );
        }
        cluster_config(root.path(), None);
        publish_capable_peer(&pool, "discord_6f74686572626f74").await;
        let GatewayLeaseOutcome::Proceed(Some(acquired)) = startup(&pool).await.1 else {
            panic!("a capable peer for another token must not block startup");
        };
        acquired.lease.unlock().await.unwrap();

        let lease = try_acquire_standby_gateway(
            &pool,
            TOKEN,
            &ProviderKind::Claude,
            &mut observability_breaker(),
            &Diagnostics::default(),
        )
        .await
        .unwrap()
        .expect("a capable peer for another token must not block standby promotion");
        lease.unlock().await.unwrap();
        pool.close().await;
        fixture.drop().await;
    }

    // Each boot gets its own task lifetime. Shut down its background probe and
    // heartbeat before switching the simulated process's local capabilities.
    async fn boot_peer(pool: &sqlx::PgPool) {
        let mut config = crate::config::Config::default();
        config.cluster.enabled = true;
        config.cluster.instance_id = Some("book".into());
        config.cluster.role = crate::config::ClusterRole::Runner;
        let pool = pool.clone();
        crate::test_support::wait::await_within(
            tokio::task::spawn_blocking(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let node = runtime.block_on(crate::services::cluster::node_registry::bootstrap(
                    &config,
                    Some(pool),
                ));
                assert_eq!(node.instance_id(), "book");
                runtime.shutdown_background();
            }),
            crate::test_support::wait::WAIT_CAP,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn restarting_capable_peer_keeps_unready_standby_from_taking_gateway_pg() {
        use crate::test_support::wait::{WAIT_CAP, await_within};

        const CHILD: &str = "ADK_TEST_GATEWAY_RESTART_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let test = concat!(
                "services::discord::runtime_bootstrap::gateway_lease::tests::gateway_admission::",
                "restarting_capable_peer_keeps_unready_standby_from_taking_gateway_pg",
            );
            let child = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--nocapture"])
                .env(CHILD, "1")
                .kill_on_drop(true)
                .output();
            let output = await_within(child, WAIT_CAP).await.unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        use crate::services::cluster::intake_worker_capabilities::GatewayCandidate;

        let (root, _live, _paths) = snapshot_root();
        cluster_config(root.path(), Some("book"));
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        {
            let _ready = ScopedExecutionProbe::install(&[("claude", true)]);
            let _gateway = GatewayCandidate::register("claude", TOKEN);
            boot_peer(&pool).await;
        }
        {
            let _pending = ScopedExecutionProbe::pending();
            // The replacement process has registered its node, while native
            // preparation still delays the gateway and the first probe.
            boot_peer(&pool).await;
        }

        let _standby = ScopedExecutionProbe::install(&[("claude", false)]);
        let diagnostics = Diagnostics::default();
        let acquired = try_acquire_standby_gateway(
            &pool,
            TOKEN,
            &ProviderKind::Claude,
            &mut observability_breaker(),
            &diagnostics,
        )
        .await
        .unwrap();
        let took_lease = acquired.is_some();
        if let Some(lease) = acquired {
            lease.unlock().await.unwrap();
        }
        pool.close().await;
        fixture.drop().await;
        assert!(
            !took_lease,
            "unready standby acquired during the peer's restart"
        );
        assert_eq!(diagnostics.projection().tries, 0);
    }

    #[tokio::test]
    async fn standby_retry_acquires_only_after_execution_becomes_available_pg() {
        let (root, _live, _paths) = snapshot_root();
        cluster_config(root.path(), Some("book"));
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let diagnostics = Diagnostics::default();
        let mut breaker = observability_breaker();
        publish_capable_peer(&pool, TOKEN).await;
        {
            let _readiness = ScopedExecutionProbe::install(&[("claude", false)]);
            assert!(
                try_acquire_standby_gateway(
                    &pool,
                    TOKEN,
                    &ProviderKind::Claude,
                    &mut breaker,
                    &diagnostics,
                )
                .await
                .unwrap()
                .is_none()
            );
            assert_eq!(diagnostics.projection().tries, 0);
        }
        let _readiness = ScopedExecutionProbe::install(&[("claude", true)]);
        let lease = try_acquire_standby_gateway(
            &pool,
            TOKEN,
            &ProviderKind::Claude,
            &mut breaker,
            &diagnostics,
        )
        .await
        .unwrap()
        .expect("recovered credentials allow standby promotion");
        assert_eq!(diagnostics.projection().tries, 1);
        lease.unlock().await.unwrap();
        pool.close().await;
        fixture.drop().await;
    }
}

#[tokio::test]
async fn gateway_snapshot_preference_and_application_name_ignore_disk_edits() {
    let (root, _live, _paths) = snapshot_root();
    let mut live = crate::config::Config::default();
    live.data.dir = root.path().join("data");
    live.cluster.enabled = true;
    live.cluster.instance_id = Some("snapshot-node".into());
    live.cluster.gateway_preferred_instance_id = Some("snapshot-node".into());
    live.cluster.gateway_yield_grace_secs = 7;
    let mut disk = live.clone();
    disk.cluster.instance_id = Some("disk-node".into());
    disk.cluster.gateway_preferred_instance_id = Some("disk-preferred".into());
    disk.cluster.gateway_yield_grace_secs = 99;
    crate::config::save_to_path(&root.path().join("config.yaml"), &disk).unwrap();
    crate::config_live_reload::install(live);
    let preference = gateway_preference().await.unwrap();
    assert!(preference.self_is_preferred());
    assert_eq!(preference.preferred_instance_id, "snapshot-node");
    assert_eq!(preference.yield_grace, Duration::from_secs(7));
    let recovery =
        super::super::gateway_lease_recovery::gateway_lease_application_name(&ProviderKind::Claude);
    let expected = super::super::gateway_lease_recovery::gateway_lease_application_name_for(
        "snapshot-node",
        std::process::id(),
        "claude",
    );
    assert_eq!(
        recovery, expected,
        "gateway identity must use the installed snapshot"
    );
}

#[tokio::test]
async fn gateway_snapshot_preferred_waiter_uses_live_lease_ttl_pg() {
    let (root, _live, _paths) = snapshot_root();
    let mut live = crate::config::Config::default();
    live.data.dir = root.path().join("data");
    live.cluster.lease_ttl_secs = 600;
    let mut disk = live.clone();
    disk.cluster.lease_ttl_secs = 1;
    crate::config::save_to_path(&root.path().join("config.yaml"), &disk).unwrap();
    crate::config_live_reload::install(live);
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    sqlx::query("INSERT INTO worker_nodes(instance_id,status,last_heartbeat_at,capabilities) VALUES ('snapshot-preferred','online',NOW()-INTERVAL '10 seconds',$1)")
        .bind(json!({"discord_gateway":{"waiting_providers":["claude"]}}))
        .execute(&pool).await.unwrap();
    let waiting =
        preferred_gateway_is_waiting(&pool, "snapshot-preferred", &ProviderKind::Claude).await;
    pool.close().await;
    fixture.drop().await;
    assert!(waiting, "snapshot TTL keeps the known waiter online");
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
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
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
        selector_generation: 0,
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
    let shard_manager = test_shard_manager();

    let reason = SelfFenceReason::LeaseHeld;
    self_fence_gateway(&shared, &ProviderKind::Claude, &shard_manager, reason).await;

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

/// A peer that takes the lease after our lease socket dropped must fence this node even
/// while every local pool connection is busy.
#[tokio::test(flavor = "current_thread")]
async fn saturated_pool_still_self_fences_when_a_peer_takes_the_lease_pg() {
    use crate::db::postgres::AdvisoryLockLease;
    use crate::test_support::wait::poll_within;
    use std::time::Duration;

    const TOKEN: &str = "discord_7465737467617465";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let direct = fixture.connect_and_migrate().await;
    let options = direct.connect_options();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(60))
        .connect_with((*options).clone())
        .await
        .unwrap();
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    shared
        .bot_connected
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let upstream = (options.get_host().to_owned(), options.get_port());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_options = (*options)
        .clone()
        .host("127.0.0.1")
        .port(listener.local_addr().unwrap().port())
        .ssl_mode(sqlx::postgres::PgSslMode::Disable);
    let (disconnect, cut) = tokio::sync::oneshot::channel::<()>();
    let proxy = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut pg = tokio::net::TcpStream::connect((upstream.0.as_str(), upstream.1))
            .await
            .unwrap();
        tokio::select! {
            _ = cut => {},
            _ = tokio::io::copy_bidirectional(&mut client, &mut pg) => {},
        }
    });
    let proxy_pool = sqlx::postgres::PgPoolOptions::new().connect_lazy_with(proxy_options);
    let provider = ProviderKind::Claude;
    let lease = try_acquire_discord_gateway_lease(&proxy_pool, TOKEN, &provider)
        .await
        .unwrap()
        .expect("the local node starts as the holder");
    let task = run_bot_spawn_gateway_lease_keepalive(
        lease,
        &shared,
        &provider,
        TOKEN.to_owned(),
        test_shard_manager(),
        observability_breaker(),
    )
    .expect("live gateway");
    tokio::task::yield_now().await;

    let _busy = pool.acquire().await.unwrap();
    disconnect.send(()).unwrap();
    proxy.await.unwrap();
    let lock_id = discord_gateway_lock_id(TOKEN);
    let peer = poll_within(
        async || {
            AdvisoryLockLease::try_acquire(&direct, lock_id, "peer gateway")
                .await?
                .ok_or_else(|| "old backend still holds the lease".to_string())
        },
        Duration::from_secs(10),
        "peer acquires after the old backend ends",
    )
    .await
    .unwrap();

    tokio::time::pause();
    tokio::time::advance(DISCORD_GATEWAY_LEASE_KEEPALIVE_INTERVAL).await;
    tokio::time::resume();
    poll_within(
        async || {
            task.join
                .is_finished()
                .then_some(())
                .ok_or_else(|| "keepalive still serving the gateway".to_string())
        },
        Duration::from_secs(10),
        "the saturated node self-fences",
    )
    .await
    .unwrap();
    assert!(
        !shared
            .bot_connected
            .load(std::sync::atomic::Ordering::SeqCst)
    );
    drop(peer);
    drop(_busy);
    pool.close().await;
    direct.close().await;
    fixture.drop().await;
}

fn test_shard_manager() -> Arc<serenity::gateway::ShardManager> {
    let http = Arc::new(serenity::Http::new("unused-token"));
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
    })
    .0
}

mod preferred_holder {
    use super::*;
    use crate::db::postgres::AdvisoryLockLease;
    use crate::services::discord::runtime_bootstrap::gateway_lease_recovery::gateway_lease_application_name_for;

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
        let _readiness = ScopedExecutionProbe::install(&[("claude", true)]);
        run_bot_acquire_gateway_lease(
            shared,
            TOKEN,
            &ProviderKind::Claude,
            &ReconcileBarrier::new(0, Arc::new(health::HealthRegistry::new()), 0),
            &mut GatewayHandbackBreaker::for_owner("claude", TOKEN),
        )
        .await
    }

    #[test]
    fn gateway_application_name_preserves_legacy_names_and_bounds_opaque_keys() {
        let name = |provider: &str| gateway_lease_application_name_for("abc", u32::MAX, provider);
        let prefix = "agentdesk:gateway:ba7816bf8f01cfea:4294967295:";
        for provider in ["claude", "codex", "antigravity"] {
            assert_eq!(name(provider), format!("{prefix}{provider}"));
        }
        let at_limit = "a".repeat(63 - prefix.len());
        let literal = format!("{prefix}{at_limit}");
        assert_eq!(name(&at_limit), literal);
        assert_eq!(literal.len(), 63);

        let keys = [
            format!("{at_limit}a"),
            format!("{at_limit}b"),
            format!("{at_limit}가"),
            format!("{at_limit}나"),
            String::from("가"),
        ];
        let mut encoded = std::collections::HashSet::new();
        for key in &keys {
            let marker = name(key);
            assert!(marker.len() <= 63);
            assert!(marker.bytes().all(|byte| byte.is_ascii_graphic()));
            assert_eq!(marker, name(key));
            assert_ne!(marker, literal);
            assert!(encoded.insert(marker));
        }
    }

    #[tokio::test]
    async fn preferred_holder_matches_encoded_provider_and_current_process_pg() {
        let (_root, _live, _paths) = snapshot_root();
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let process_id = std::process::id();
        sqlx::query(
            "INSERT INTO worker_nodes(instance_id, process_id, status, last_heartbeat_at)
             VALUES ('home', $1, 'online', NOW()), ('other', $1, 'online', NOW())",
        )
        .bind(process_id as i32)
        .execute(&pool)
        .await
        .unwrap();

        let provider = ProviderKind::Unsupported(format!("{}가", "alias".repeat(16)));
        let alias = ProviderKind::Unsupported(format!("{}나", "alias".repeat(16)));
        let key = discord_gateway_lock_id(TOKEN);
        let held = AdvisoryLockLease::try_acquire_named_expiring(
            &pool,
            key,
            "opaque gateway provider fixture",
            gateway_lease_application_name_for("home", process_id, provider.as_str()),
            None,
        )
        .await
        .unwrap()
        .unwrap();
        for (lock_id, instance, candidate, expected) in [
            (key, "home", &provider, true),
            (key, "home", &alias, false),
            (key, "other", &provider, false),
            (key + 1, "home", &provider, false),
        ] {
            assert_eq!(
                preferred_gateway_holds_lease(&pool, lock_id, instance, candidate)
                    .await
                    .unwrap(),
                expected,
                "{instance} {} {lock_id}",
                candidate.as_str()
            );
        }

        sqlx::query(
            "UPDATE worker_nodes SET process_id = process_id + 1 WHERE instance_id = 'home'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            !preferred_gateway_holds_lease(&pool, key, "home", &provider)
                .await
                .unwrap()
        );
        held.unlock().await.unwrap();
        pool.close().await;
        fixture.drop().await;
    }

    #[tokio::test]
    async fn preferred_holder_at_boot_enters_standby_before_first_poll_pg() {
        let (_root, _live, _paths) = snapshot_root();
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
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
    async fn preferred_holder_taking_lease_during_grace_ends_wait_pg() {
        let (_root, _live, _paths) = snapshot_root();
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let shared = advertise_home(&pool, 90).await;
        let (_capture, reader) = observability_capture();
        let mut starting = Box::pin(start_backup(&shared));
        let waiting = async {
            while shared
                .restart
                .gateway_lease_diagnostics
                .projection()
                .last_result
                != Some(LeaseResult::RefusedWhileFree)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            _ = &mut starting => panic!("a genuine preferred waiter must receive its grace"),
            result = tokio::time::timeout(Duration::from_secs(3), waiting) => result.expect("backup observed the free lock"),
        }
        let held = hold(&pool, TOKEN, "home", HOME_PID).await;
        let outcome = tokio::time::timeout(Duration::from_secs(8), starting).await;
        held.unlock().await.unwrap();
        pool.close().await;
        fixture.drop().await;
        assert!(
            matches!(outcome, Ok(GatewayLeaseOutcome::Standby)),
            "first poll after the grant must end the grace"
        );
        assert!(!observability_logs(reader).contains("still waiting after"));
    }

    #[tokio::test]
    async fn preferred_holder_must_match_key_and_current_process_pg() {
        let (_root, _live, _paths) = snapshot_root();
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let shared = advertise_home(&pool, 1).await;
        let other_key = hold(&pool, "discord_000000000000ffff", "home", HOME_PID).await;
        let stale = hold(&pool, TOKEN, "home", HOME_PID - 1).await;
        let (_capture, reader) = observability_capture();
        let started = tokio::time::Instant::now();
        let outcome = start_backup(&shared).await;
        let elapsed = started.elapsed();
        stale.unlock().await.unwrap();
        other_key.unlock().await.unwrap();
        pool.close().await;
        fixture.drop().await;
        assert!(matches!(outcome, GatewayLeaseOutcome::Standby));
        assert!(
            elapsed >= Duration::from_secs(1),
            "the current preferred process is still waiting"
        );
        assert!(observability_logs(reader).contains("still waiting after 1s"));
    }

    #[tokio::test]
    async fn preferred_holder_error_keeps_yielding_pg() {
        let (_root, _live, _paths) = snapshot_root();
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let shared = advertise_home(&pool, 1).await;
        sqlx::query("UPDATE worker_nodes SET process_id = NULL WHERE instance_id = 'home'")
            .execute(&pool)
            .await
            .unwrap();
        let held = hold(&pool, TOKEN, "home", HOME_PID).await;
        let (_capture, reader) = observability_capture();
        let outcome = tokio::time::timeout(Duration::from_secs(8), start_backup(&shared)).await;
        held.unlock().await.unwrap();
        pool.close().await;
        fixture.drop().await;

        assert!(matches!(outcome, Ok(GatewayLeaseOutcome::Standby)));
        assert!(
            shared
                .restart
                .gateway_lease_diagnostics
                .projection()
                .results
                .contains_key(&LeaseResult::Waiting)
        );
        let logs = observability_logs(reader);
        assert!(logs.contains("grace expired with unknown holder"));
        assert!(logs.contains("no registered process ID for home"));
    }

    #[tokio::test]
    async fn stalled_preferred_holder_lookup_allows_restart_pg() {
        use sqlx::Connection;

        let (root, _live, _paths) = snapshot_root();
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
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
                SelfFenceReason::LeaseHeld,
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

#[tokio::test(start_paused = true)]
async fn gateway_reacquire_deadline_rejects_stuck_and_late_authority_with_alarm() {
    use adk_failure_policy::Disposition;

    let (_capture, reader) = observability_capture();
    let window = expiry::ReacquireWindow::begin();
    assert_eq!(window.proof(async { 41 }).await, Some(41));
    let (result, ()) = tokio::join!(
        window.proof(std::future::pending::<u64>()),
        tokio::time::advance(expiry::REACQUIRE_CAP),
    );
    assert_eq!(result, None);
    assert_eq!(window.proof(async { 42 }).await, None);
    assert_eq!(window.alarm("claude", 43), Disposition::Halt);
    assert!(observability_logs(reader).contains("gateway lease re-acquire cap reached"));
}

//! `/api/health` over real HTTP and a real database with stalled mailbox actors: the actor reads
//! and the database reads end by one deadline, and the existing gates still refuse the result.

use std::net::SocketAddr;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::tests::{Driver, mailbox, parked_runtime, parked_turn, read_failures, reasons};
use crate::db::pg_wire_proxy::PgWireProxy;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::health::HealthRegistry;
use crate::services::discord::host_teardown_gate::test_support::nameless_turn;

const RTT: Duration = Duration::from_millis(300);
const BUDGET: Duration = Duration::from_secs(2);

/// A migrated database and a pool that reaches it through a latency and stall proxy.
pub(in crate::services::discord::health) struct Db {
    db: TestPostgresDb,
    seed: sqlx::PgPool,
    pub(in crate::services::discord::health) proxy: PgWireProxy,
    pub(in crate::services::discord::health) pool: sqlx::PgPool,
}

impl Db {
    /// Opens `warm` connections before the proxy adds `delay`, so requests find them idle.
    pub(in crate::services::discord::health) async fn start(delay: Duration, warm: usize) -> Self {
        let db = TestPostgresDb::create().await;
        let seed = db.connect_and_migrate().await;
        let proxy = PgWireProxy::start(&db.database_url, Duration::ZERO).await;
        let pool = proxy.pool(8);
        let held = futures::future::join_all((0..warm).map(|_| pool.acquire())).await;
        drop(held);
        proxy.set_delay(delay);
        Self {
            db,
            seed,
            proxy,
            pool,
        }
    }

    pub(in crate::services::discord::health) async fn finish(self) {
        self.proxy.release();
        self.pool.close().await;
        self.seed.close().await;
        drop(self.proxy);
        self.db.drop().await;
    }
}

/// Serves the API router under `/api`, the path the self-watchdog probes.
pub(in crate::services::discord::health) async fn serve(
    pool: &sqlx::PgPool,
    registry: Arc<HealthRegistry>,
) -> SocketAddr {
    let tx = crate::eventbus::new_broadcast();
    let buf = crate::eventbus::spawn_batch_flusher(tx.clone());
    let api = crate::server::routes::api_router_with_pg(
        Default::default(),
        tx,
        buf,
        Some(registry),
        Some(pool.clone()),
    );
    let app = axum::Router::new().nest("/api", api);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    addr
}

/// One GET over loopback; the elapsed time runs to the body's last byte.
pub(in crate::services::discord::health) async fn http_get(
    addr: SocketAddr,
    path: &str,
) -> (u16, Value, Duration) {
    let started = Instant::now();
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(6), stream.read_to_end(&mut raw)).await;
    let elapsed = started.elapsed();
    read.expect("the health response must finish").unwrap();
    let raw = String::from_utf8_lossy(&raw);
    let status = raw[9..12].parse().unwrap();
    let body = raw.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    (
        status,
        serde_json::from_str(body).unwrap_or(Value::Null),
        elapsed,
    )
}

pub(in crate::services::discord::health) fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap()
}

/// A connected gateway provider, the shape deploy readiness accepts when nothing else is wrong.
pub(in crate::services::discord::health) async fn gateway(
    registry: &HealthRegistry,
) -> Arc<crate::services::discord::SharedData> {
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared
        .bot_connected
        .store(true, std::sync::atomic::Ordering::Relaxed);
    registry.register("claude".into(), shared.clone()).await;
    shared
}

#[test]
fn health_handler_actor_and_db_share_one_deadline() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let main = runtime();
    let registry = Arc::new(HealthRegistry::new());
    let claude = main.block_on(gateway(&registry));
    let base = 6_871_350_000;
    let (slow, thread, normal) = (
        poise::serenity_prelude::ChannelId::new(base + 1),
        poise::serenity_prelude::ChannelId::new(base + 2),
        poise::serenity_prelude::ChannelId::new(base + 3),
    );
    let slow_runtime = parked_runtime();
    parked_turn(&slow_runtime, &claude, slow);
    let (db, addr, _barrier) = main.block_on(async {
        nameless_turn(&claude, normal).await;
        nameless_turn(&claude, thread).await;
        claude.dispatch.thread_parents.insert(normal, thread);
        let barrier = claude.mailboxes.install_health_barrier_for_test(thread);
        let db = Db::start(RTT, 8).await;
        let addr = serve(&db.pool, registry.clone()).await;
        (db, addr, barrier)
    });
    let _slow = Driver::answer_from(slow_runtime, Duration::from_millis(800));
    main.block_on(async {
        let (status, body, elapsed) = http_get(addr, "/api/health/detail").await;
        assert!(elapsed < BUDGET, "{elapsed:?}: {status} {body}");
        assert_eq!(body["db"], true, "{body}");
        let entry = mailbox(&body, "claude", slow).expect("the 800ms actor answered in time");
        assert_eq!(entry["has_cancel_token"], true);
        let failures = read_failures(&body);
        assert!(
            failures.contains(&(
                "claude".to_string(),
                normal.get(),
                "thread_proof".to_string()
            )),
            "{failures:?}"
        );
        assert_eq!(failures.len(), 1, "{failures:?}");
        // The actor reads ran to the deadline, so the bulk session read had nothing left.
        for channel in [slow, thread, normal] {
            let row = mailbox(&body, "claude", channel).unwrap();
            let message = row["session_lookup_error"]["message"]
                .as_str()
                .unwrap_or_default();
            assert!(message.contains("before session lookup"), "{row}");
        }
        assert!(!reasons(&body).contains(&"db_slow".to_string()), "{body}");

        let (_, public, elapsed) = http_get(addr, "/api/health").await;
        assert!(elapsed < BUDGET, "{elapsed:?}: {public}");
        db.finish().await;
    });
}

/// Every executable on PATH except jq, so the readiness predicate takes its jq-less path.
fn path_without_jq(farm: &Path) -> std::ffi::OsString {
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap()) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let link = farm.join(entry.file_name());
            if entry.file_name() != "jq" && !link.exists() {
                let _ = std::os::unix::fs::symlink(entry.path(), link);
            }
        }
    }
    farm.as_os_str().to_owned()
}

/// Whether the deploy readiness predicate accepts `body`, with or without jq.
fn deploy_ready(body: &Value, jq: bool) -> bool {
    let farm = tempfile::tempdir().unwrap();
    let mut command = Command::new("bash");
    if !jq {
        command.env("PATH", path_without_jq(farm.path()));
    }
    let script = r#"
        [ "$(command -v jq >/dev/null 2>&1 && echo 1 || echo 0)" = "$WANT_JQ" ] || exit 90
        . "$DEFAULTS" || exit 91
        health_json_is_ready "$BODY" 1 1 1 1 >/dev/null 2>&1"#;
    let status = command
        .args(["-c", script])
        .env("WANT_JQ", if jq { "1" } else { "0" })
        .env(
            "DEFAULTS",
            Path::new(crate::runtime_layout::REPO_ROOT).join("scripts/_defaults.sh"),
        )
        .env("BODY", body.to_string())
        .status()
        .unwrap();
    match status.code() {
        Some(0) => true,
        Some(1) => false,
        other => panic!("readiness harness failed ({other:?}, jq={jq}) for {body}"),
    }
}

/// With and without jq, readiness refuses a stalled actor's public body, which names no channel,
/// and accepts the same node without that actor or with one answering 1.2s after its read arrived.
#[test]
fn health_timeout_consumers_keep_existing_gates() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let main = runtime();
    let (parked, slow_parked) = (parked_runtime(), parked_runtime());
    let stalled_registry = Arc::new(HealthRegistry::new());
    let ready_registry = Arc::new(HealthRegistry::new());
    let slow_registry = Arc::new(HealthRegistry::new());
    let stalled = poise::serenity_prelude::ChannelId::new(6_871_360_001);
    let slow = poise::serenity_prelude::ChannelId::new(6_871_360_002);
    let (shared, slow_shared) = main.block_on(async {
        gateway(&ready_registry).await;
        (
            gateway(&stalled_registry).await,
            gateway(&slow_registry).await,
        )
    });
    parked_turn(&parked, &shared, stalled);
    parked_turn(&slow_parked, &slow_shared, slow);
    let mut slow_parked = Some(slow_parked);
    // Dropped after `block_on`: the driver hands back a runtime, which cannot drop in async code.
    let mut driver = None;
    main.block_on(async {
        let db = Db::start(Duration::ZERO, 4).await;
        let mut bodies = Vec::new();
        for registry in [&ready_registry, &stalled_registry, &slow_registry] {
            let addr = serve(&db.pool, registry.clone()).await;
            let slow_actor = Arc::ptr_eq(registry, &slow_registry);
            let (_, mut body, elapsed) = if slow_actor {
                // Nothing else reads this channel, so the barrier's first Snapshot is the request's
                // own and the 1.2s runs from its arrival, not from before the connection.
                let mut barrier = slow_shared.mailboxes.install_health_barrier_for_test(slow);
                barrier.release();
                let answer_late = async {
                    barrier.first_received().await;
                    let parked = slow_parked.take().unwrap();
                    driver = Some(Driver::answer_from(parked, Duration::from_millis(1_200)));
                };
                tokio::join!(http_get(addr, "/api/health"), answer_late).0
            } else {
                http_get(addr, "/api/health").await
            };
            assert!(elapsed < BUDGET, "{elapsed:?}: {body}");
            assert!(
                !slow_actor || elapsed >= Duration::from_millis(1_150),
                "the actor was not slow: {elapsed:?}"
            );
            // No dashboard is built in tests; the axis is not what this test exercises.
            body["dashboard"] = true.into();
            bodies.push(body);
        }
        let [ready, refused, slow_body] = <[Value; 3]>::try_from(bodies).unwrap();
        for jq in [true, false] {
            assert!(
                deploy_ready(&ready, jq),
                "control must be ready (jq={jq}): {ready}"
            );
            assert!(
                deploy_ready(&slow_body, jq),
                "slow actor body must be ready (jq={jq}): {slow_body}"
            );
            assert!(
                !deploy_ready(&refused, jq),
                "stalled actor body was ready (jq={jq}): {refused}"
            );
        }
        assert!(
            reasons(&refused).contains(&"mailbox_snapshot_unavailable".to_string()),
            "{refused}"
        );
        assert_eq!(refused["degraded"], true, "{refused}");
        for key in ["mailboxes", "mailbox_observation_failures"] {
            assert!(
                refused.get(key).is_none(),
                "public body carries {key}: {refused}"
            );
        }
        assert!(
            !refused.to_string().contains(&stalled.get().to_string()),
            "{refused}"
        );

        db.finish().await;
    });
    drop(driver);
}

#[tokio::test]
async fn health_reads_every_channels_session_in_one_statement_pg() {
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::db::dispatched_sessions::hosted_execution::test_support::{
        insert_session, owner, record,
    };
    use crate::server::routes::stats::memento_feedback_stats_pg_tests::count_statements;
    const NODE: &str = "test-node";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let ids: Vec<u64> = (1..=12).map(|n| 7_651_000_000_000_000 + n).collect();
    let hosted: Vec<_> = ids.iter().map(|id| (*id, NODE)).collect();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &hosted);
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    for (n, id) in ids.iter().enumerate() {
        nameless_turn(&shared, poise::serenity_prelude::ChannelId::new(*id)).await;
        if n % 3 != 0 {
            let mut owner = owner(&id.to_string());
            owner.discord_token_hash = shared.token_hash.clone();
            insert_session(&pool, &record(&owner, "n-health", HostedState::Bound)).await;
        }
    }
    let registry = HealthRegistry::new();
    registry.register("claude".into(), shared).await;
    let (body, statements) = count_statements(async {
        serde_json::to_value(super::super::build_health_snapshot(&registry).await).unwrap()
    })
    .await;
    assert_eq!(
        body["mailboxes"].as_array().map(Vec::len),
        Some(ids.len()),
        "{body}"
    );
    assert_eq!(statements, 1);
    drop(registry);
    pool.close().await;
    db.drop().await;
}

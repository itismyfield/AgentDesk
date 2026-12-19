//! `/api/health` against a real database behind a latency and stall proxy: the acquire budget,
//! the shared deadline, and which blocks a timeout may drop.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use poise::serenity_prelude::ChannelId;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::db::pg_wire_proxy::PgWireProxy;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::health::HealthRegistry;
use crate::services::hang_forensics;

mod amplification_claim_tests;
mod amplification_profile_tests;
mod amplification_records_tests;
mod amplification_verdict_tests;
pub(super) mod resource_regression_tests;

const RTT: Duration = Duration::from_millis(300);
const BUDGET: Duration = Duration::from_secs(2);

/// A migrated database, a direct pool for seeding, and a proxied pool for the handler.
struct Db {
    db: TestPostgresDb,
    seed: sqlx::PgPool,
    proxy: PgWireProxy,
    pool: sqlx::PgPool,
}

impl Db {
    async fn start(delay: Duration, max_connections: u32) -> Self {
        let db = TestPostgresDb::create().await;
        let seed = db.connect_and_migrate().await;
        let proxy = PgWireProxy::start(&db.database_url, delay).await;
        let pool = proxy.pool(max_connections);
        Self {
            db,
            seed,
            proxy,
            pool,
        }
    }

    async fn finish(self) {
        self.proxy.release();
        self.pool.close().await;
        self.seed.close().await;
        drop(self.proxy);
        self.db.drop().await;
    }

    async fn seed_blocks(&self) {
        for (key, value) in [
            ("config_audit_report", r#"{"checked":3}"#),
            ("runtime-config", r#"{"dispatchRateLimitGateDangerPct":77}"#),
        ] {
            sqlx::query("INSERT INTO kv_meta (key, value) VALUES ($1, $2)")
                .bind(key)
                .bind(value)
                .execute(&self.seed)
                .await
                .unwrap();
        }
    }

    /// Opens `count` connections at once and returns them, so later acquires find them idle.
    async fn warm(&self, count: usize) {
        let mut held = Vec::new();
        for _ in 0..count {
            held.push(self.pool.acquire());
        }
        let held = futures::future::join_all(held).await;
        for connection in held {
            let mut connection = connection.unwrap();
            sqlx::query("SELECT 1")
                .execute(&mut *connection)
                .await
                .unwrap();
        }
        self.settle().await;
    }

    /// Waits until every pooled connection is idle again: sqlx pings a connection on release,
    /// so for one round trip after a response its connections cannot be reused.
    async fn settle(&self) {
        crate::test_support::wait::poll_within(
            async || {
                let (idle, total) = (self.pool.num_idle(), self.pool.size());
                (idle >= total as usize).then_some(()).ok_or_else(|| {
                    format!("every connection returns to the idle queue: {idle}/{total} idle")
                })
            },
            Duration::from_secs(5),
            "every connection returns to the idle queue",
        )
        .await
        .expect("every connection returns to the idle queue");
    }
}

fn app(
    pool: &sqlx::PgPool,
    registry: Option<Arc<HealthRegistry>>,
    config: crate::config::Config,
) -> axum::Router {
    let tx = crate::eventbus::new_broadcast();
    let buf = crate::eventbus::spawn_batch_flusher(tx.clone());
    crate::server::routes::api_router_with_pg(config, tx, buf, registry, Some(pool.clone()))
}

async fn serve(app: axum::Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    addr
}

/// One GET over a real loopback connection; the elapsed time runs to the body's last byte.
async fn http_get(addr: SocketAddr, path: &str) -> (u16, Value, Duration) {
    let started = Instant::now();
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(20), stream.read_to_end(&mut raw)).await;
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

/// A provider registry whose detail body lists one busy mailbox per channel.
async fn registry_with_mailboxes(channels: &[u64]) -> Arc<HealthRegistry> {
    let registry = Arc::new(HealthRegistry::new());
    let shared = crate::services::discord::make_shared_data_for_tests();
    registry
        .register("claude".to_string(), shared.clone())
        .await;
    for channel in channels {
        crate::services::discord::host_teardown_gate::test_support::nameless_turn(
            &shared,
            ChannelId::new(*channel),
        )
        .await;
    }
    registry
}

/// A gateway node in an enabled cluster, so an empty registry takes the standby worker lookup.
fn standby_config() -> crate::config::Config {
    let mut config = crate::config::Config::default();
    config.cluster.enabled = true;
    config.cluster.instance_id = Some("node-standby".to_string());
    config
}

fn reasons(body: &Value) -> Vec<String> {
    body["degraded_reasons"]
        .as_array()
        .map(|reasons| {
            reasons
                .iter()
                .filter_map(|reason| reason.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// A label, the arm's registry and config, the path, and the acquires it may make.
type BudgetCase = (
    &'static str,
    Option<Arc<HealthRegistry>>,
    crate::config::Config,
    &'static str,
    u64,
);

/// The global probe counters are shared, so their tests hold the counter lock on a plain thread.
fn counted_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap()
}

/// Acquires per request, counted by `ProbedPool` and, independently, by the statements the
/// proxy saw executed, so a query outside a probe bracket still counts.
#[test]
fn health_handler_acquire_budget_public_and_detail() {
    let _serial = hang_forensics::counter_test_lock();
    counted_runtime().block_on(health_handler_acquire_budget_public_and_detail_body());
}

async fn health_handler_acquire_budget_public_and_detail_body() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = Db::start(Duration::ZERO, 8).await;
    db.seed_blocks().await;
    let mailboxes = registry_with_mailboxes(&[6_871_200_001, 6_871_200_002, 6_871_200_003]).await;
    let empty = || Some(Arc::new(HealthRegistry::new()));
    let cases: [BudgetCase; 6] = [
        ("standalone public", None, Default::default(), "/health", 2),
        (
            "standalone detail",
            None,
            Default::default(),
            "/health/detail",
            2,
        ),
        (
            "registry public",
            Some(mailboxes.clone()),
            Default::default(),
            "/health",
            2,
        ),
        (
            "registry detail",
            Some(mailboxes),
            Default::default(),
            "/health/detail",
            3,
        ),
        ("standby public", empty(), standby_config(), "/health", 3),
        (
            "standby detail",
            empty(),
            standby_config(),
            "/health/detail",
            3,
        ),
    ];
    let mut seen = Vec::new();
    for (label, registry, config, path, expected) in cases {
        let addr = serve(app(&db.pool, registry, config)).await;
        db.proxy.reset_executions();
        let before = hang_forensics::snapshot();
        let (status, body, _) = http_get(addr, path).await;
        let after = hang_forensics::snapshot();
        let probes = after.db_probes_started - before.db_probes_started;
        let executed = db.proxy.executions();
        assert!(status == 200 || status == 503, "{label}: {status} {body}");
        assert_eq!(after.db_in_flight, before.db_in_flight, "{label}");
        seen.push((label, probes, executed.len() as u64, expected));
        assert!(
            !reasons(&body).iter().any(|reason| reason == "db_slow"),
            "{label}: a local database must answer inside the deadline: {body}"
        );
        let _ = executed;
    }
    for (label, probes, executed, expected) in &seen {
        assert!(
            *probes <= 3 && *executed <= 3,
            "{label}: over the N=3 budget: {seen:?}"
        );
        assert_eq!(
            (probes, executed),
            (expected, expected),
            "{label}: {seen:?}"
        );
    }
    db.finish().await;
}

#[tokio::test]
async fn health_e2e_cell_alarms_stay_out_of_operational_ok() {
    use adk_discord::services::discord::session_runtime::remember_thread_parent_for_tests;
    use serde_json::json;

    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::tui_o::alarm::AlarmRouter;
    use crate::services::tui_o::cutover::test_override;
    use crate::services::tui_o::writer::{AlarmSink, WriterAlarm};

    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::health_e2e_cell_alarms_stay_out_of_operational_ok"
    )) {
        return;
    }
    const CELL: u64 = 6_872_500_001;
    const CELL_THREAD: u64 = 6_872_500_002;
    const OPERATIONAL: u64 = 6_872_500_003;
    const NAME_ONLY: u64 = 6_872_500_004;
    const UNKNOWN_THREAD: u64 = 6_872_500_005;

    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let db = Db::start(Duration::ZERO, 8).await;
    db.warm(4).await;
    let mut config = crate::config::Config::default();
    #[cfg(unix)]
    {
        config.runtime.relay_verdict_source = crate::config::RelayVerdictSource::Composite;
    }
    config.agents = serde_json::from_value(json!([
        {"id": "cell", "name": "Cell", "channels": {
            "claude": {"id": CELL.to_string(), "e2e_cell": true}
        }},
        {"id": "operational", "name": "Operational", "channels": {
            "claude": {"id": OPERATIONAL.to_string(), "e2e_cell": false}
        }},
        {"id": "adk-unmarked-e2e", "name": "Unmarked", "channels": {
            "claude": {"id": NAME_ONLY.to_string(), "name": "adk-unmarked-e2e"}
        }}
    ]))
    .unwrap();
    crate::config_live_reload::install(config.clone());
    remember_thread_parent_for_tests(ChannelId::new(CELL_THREAD), ChannelId::new(CELL));
    let _channels = test_override::force_channels(&[]);
    let registry = Arc::new(HealthRegistry::new());
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared
        .restart
        .reconcile_done
        .store(true, std::sync::atomic::Ordering::Relaxed);
    registry
        .register_worker("claude".to_owned(), shared.clone())
        .await;
    let api = axum::Router::new().nest("/api", app(&db.pool, Some(registry), config));
    let addr = serve(api).await;
    let alarms = AlarmRouter::for_process(None, None);
    let cases = [
        ("marked cell channel", CELL, true),
        ("thread of marked cell", CELL_THREAD, true),
        ("operational channel", OPERATIONAL, false),
        ("unmarked -e2e channel", NAME_ONLY, false),
        ("thread without known parent", UNKNOWN_THREAD, false),
    ];

    let events = [
        WriterAlarm::Halted {
            detail: "fixture".into(),
        },
        WriterAlarm::WaitingTooLong {
            incident: "fixture".into(),
            ready: 1,
            prepared: None,
        },
    ];
    for (label, channel, ok) in cases {
        for event in &events {
            alarms.raise_at_for_test(channel, event, Instant::now());
        }
        let (status, public, _) = http_get(addr, "/api/health").await;
        let (detail_status, detail, _) = http_get(addr, "/api/health/detail").await;
        alarms.halt_cleared(channel);
        alarms.waiting_cleared(channel);

        assert_eq!(
            (status, detail_status),
            (200, 200),
            "{label}: {public} {detail}"
        );
        assert_eq!(public["ok"], ok, "{label}: {public}");
        assert_eq!(
            detail["status"],
            if ok { "healthy" } else { "degraded" },
            "{label}: {detail}"
        );
        if ok {
            assert!(reasons(&public).is_empty(), "{label}: {public}");
            assert!(reasons(&detail).is_empty(), "{label}: {detail}");
            assert_eq!(
                public["e2e_cells"],
                json!({
                    "alarm_count": 2,
                    "alarm_kinds": {"halted": 1, "waiting_too_long": 1},
                    "gateway_only_channel_count": 0,
                }),
                "{label}: {public}"
            );
            assert_eq!(
                detail["e2e_cells"]["alarms"],
                json!([
                    {"kind": "halted", "channel_id": channel},
                    {"kind": "waiting_too_long", "channel_id": channel}
                ]),
                "{label}: {detail}"
            );
        } else {
            let degraded = [
                format!("tui_o:halted:{channel}"),
                format!("tui_o:waiting_too_long:{channel}"),
            ];
            assert_eq!(reasons(&public), degraded, "{label}: {public}");
            assert_eq!(reasons(&detail), degraded, "{label}: {detail}");
            assert!(public.get("e2e_cells").is_none(), "{label}: {public}");
        }
    }

    let writers = [
        (CELL, RuntimeHandoffKind::ClaudeTui),
        (OPERATIONAL, RuntimeHandoffKind::ClaudeTui),
    ];
    for (count, expected) in [(1, Value::Null), (2, json!(["claude:worker:complete:1"]))] {
        let _writers = test_override::force_channels(&writers[..count]);
        let (_, public, _) = http_get(addr, "/api/health").await;
        assert_eq!(public["ok"], count == 1, "{public}");
        assert_eq!(public["tui_output_gateway_channels"], expected, "{public}");
        assert_eq!(
            public["e2e_cells"]["gateway_only_channel_count"], 1,
            "{public}"
        );
        let (_, detail, _) = http_get(addr, "/api/health/detail").await;
        assert_eq!(
            detail["e2e_cells"]["gateway_only_channels"],
            json!([CELL]),
            "{detail}"
        );
    }
    #[cfg(unix)]
    {
        use crate::services::discord::host_teardown_gate::test_support::nameless_turn;

        shared.mailboxes.handle(ChannelId::new(CELL_THREAD));
        let operational = ChannelId::new(OPERATIONAL);
        shared.mailboxes.handle(operational);
        let vote = format!("relay_verdict_unknown_claude_{operational}");
        for busy in [false, true] {
            if busy {
                nameless_turn(&shared, operational).await;
            }
            let (_, public, _) = http_get(addr, "/api/health").await;
            let (_, detail, _) = http_get(addr, "/api/health/detail").await;
            assert_eq!(public["ok"], !busy, "{public}");
            assert_eq!(
                detail["status"],
                if busy { "degraded" } else { "healthy" },
                "{detail}"
            );
            for body in [&public, &detail] {
                assert_eq!(reasons(body).contains(&vote), busy, "{body}");
                assert_eq!(
                    body["idle_unobserved_relays"],
                    if busy { json!([]) } else { json!([&vote]) },
                    "{body}"
                );
            }
            assert_eq!(public["e2e_cells"]["alarm_count"], 1, "{public}");
            assert_eq!(detail["e2e_cells"]["alarms"][0]["channel_id"], CELL_THREAD);
            assert_eq!(
                detail["e2e_cells"]["alarms"][0]["kind"],
                "relay_verdict_unknown"
            );
        }
    }
    db.finish().await;
}

#[cfg(unix)]
#[tokio::test]
async fn active_agy_relay_unknown_is_diagnostic_only_pg() {
    use serde_json::json;

    use crate::services::discord::host_teardown_gate::test_support::{
        mailbox_turn_active, nameless_turn,
    };
    use crate::services::provider::ProviderKind;
    use crate::services::tui_o::cutover::test_override;

    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::active_agy_relay_unknown_is_diagnostic_only_pg"
    )) {
        return;
    }
    const ACTIVE: u64 = 7_921_100_001;
    const IDLE: u64 = 7_921_100_002;
    const CELL: u64 = 7_921_100_003;
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let db = Db::start(Duration::ZERO, 8).await;
    db.warm(4).await;
    let mut config = crate::config::Config::default();
    config.runtime.relay_verdict_source = crate::config::RelayVerdictSource::Composite;
    config.agents = serde_json::from_value(json!([{
        "id": "cell", "name": "Cell", "provider": "antigravity", "channels": {
            "antigravity": {"id": CELL.to_string(), "e2e_cell": true}
        }
    }]))
    .unwrap();
    crate::config_live_reload::install(config.clone());
    let _channels = test_override::force_channels(&[]);

    let registry = Arc::new(HealthRegistry::new());
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
    shared.settings.write().await.provider = ProviderKind::Antigravity;
    registry
        .register_worker("antigravity".to_owned(), shared.clone())
        .await;
    shared.mailboxes.handle(ChannelId::new(IDLE));
    shared.mailboxes.handle(ChannelId::new(CELL));
    let active = ChannelId::new(ACTIVE);
    nameless_turn(&shared, active).await;

    let addr = serve(axum::Router::new().nest("/api", app(&db.pool, Some(registry), config))).await;
    let (status, detail, _) = http_get(addr, "/api/health/detail").await;
    let (public_status, public, _) = http_get(addr, "/api/health").await;
    let active_turn_kept = mailbox_turn_active(&shared, active).await;
    db.finish().await;

    assert_eq!((status, public_status), (200, 200), "{detail} {public}");
    for body in [&detail, &public] {
        assert_eq!(body["degraded_reasons"], json!([]), "{body}");
        assert_eq!(body["status"], "healthy", "{body}");
        assert_eq!(
            body["idle_unobserved_relays"],
            json!([format!("relay_verdict_unknown_antigravity_{IDLE}")]),
            "{body}"
        );
    }
    assert_eq!(public["ok"], true, "{public}");
    assert_eq!(public["e2e_cells"]["alarm_count"], 1, "{public}");
    assert_eq!(
        detail["e2e_cells"]["alarms"],
        json!([{"kind": "relay_verdict_unknown", "channel_id": CELL}]),
        "{detail}"
    );
    let mailbox = mailbox_rows(&detail)
        .iter()
        .find(|row| row["channel_id"] == ACTIVE)
        .expect("active agy mailbox in detail");
    assert!(active_turn_kept);
    assert_eq!(mailbox["provider"], "antigravity", "{mailbox}");
    assert_eq!(mailbox["agent_turn_status"], "active", "{mailbox}");
    let reachability = &mailbox["reachability"];
    assert_eq!(reachability["verdict"], "unknown", "{mailbox}");
    assert_eq!(reachability["reason"], "never_observed", "{mailbox}");
    assert_eq!(reachability["governs_health_polarity"], false, "{mailbox}");
}

pub(super) fn state(
    pool: &sqlx::PgPool,
    registry: Option<Arc<HealthRegistry>>,
    config: crate::config::Config,
) -> super::AppState {
    let broadcast_tx = crate::eventbus::new_broadcast();
    super::AppState {
        pg_pool: Some(pool.clone()),
        config: Arc::new(config),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: registry,
        cluster_instance_id: None,
    }
}

/// The registry arm with its snapshot held back by `delay`, timed from the request start.
async fn registry_body_after(
    state: &super::AppState,
    detailed: bool,
    delay: Duration,
    injected: Option<Value>,
) -> (u16, Value, Duration) {
    let started = Instant::now();
    let registry = state.health_registry.clone().expect("registry arm");
    let snapshot = async {
        use super::response::RegistrySnapshot;
        use crate::services::discord::health::{
            build_health_snapshot, build_public_health_snapshot,
        };

        tokio::time::sleep(delay).await;
        match injected {
            Some(json) => RegistrySnapshot::Injected(json),
            None if detailed => {
                RegistrySnapshot::Live(Box::new(build_health_snapshot(&registry).await))
            }
            None => RegistrySnapshot::Live(Box::new(build_public_health_snapshot(&registry).await)),
        }
    };
    let deadline = super::db_collection::deadline();
    let response =
        super::response::registry_response(state, &registry, detailed, deadline, snapshot).await;
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap(),
        started.elapsed(),
    )
}

#[tokio::test]
async fn empty_registry_requires_a_configured_runner_and_fresh_worker_heartbeat_pg() {
    use crate::config::ClusterRole::{Auto, Hub, Runner};
    use crate::services::cluster::node_registry::register_boot_for_tests;
    use crate::services::tui_o::{alarm::AlarmRouter, cutover::test_override, writer::WriterAlarm};

    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::empty_registry_requires_a_configured_runner_and_fresh_worker_heartbeat_pg"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let db = Db::start(Duration::ZERO, 4).await;
    let registry = Arc::new(HealthRegistry::new());
    let mut config = standby_config();
    config.cluster.role = Runner;
    register_boot_for_tests(&db.seed, &config, Runner)
        .await
        .unwrap();
    let alarms = AlarmRouter::for_process(None, None);
    for (role, heartbeat, stalled, expected) in [
        (Auto, true, false, "unhealthy"),
        (Hub, true, false, "unhealthy"),
        (Runner, false, false, "unhealthy"),
        (Runner, true, false, "healthy"),
        (Runner, true, true, "degraded"),
    ] {
        let mut config = config.clone();
        config.cluster.role = role;
        if !heartbeat {
            config.cluster.instance_id = Some("no-heartbeat".into());
        }
        if stalled {
            alarms.raise_at_for_test(
                8_959_001,
                &WriterAlarm::Halted {
                    detail: "fixture".into(),
                },
                Instant::now(),
            );
        }
        crate::config_live_reload::install(config.clone());
        let state = state(&db.pool, Some(registry.clone()), config);
        let standby_expected = role == Runner && heartbeat;
        for detailed in [false, true] {
            let (code, body, _) = registry_body_after(&state, detailed, Duration::ZERO, None).await;
            assert_eq!(body["status"], expected, "{body}");
            assert_eq!(code, if standby_expected { 200 } else { 503 });
            assert_eq!(body["fully_recovered"], standby_expected, "{body}");
            let marked = body["standby_expected"].as_bool().unwrap_or(false);
            assert_eq!(marked, standby_expected, "{body}");
            let faults = reasons(&body);
            let has = |name: &str| faults.iter().any(|r| r == name);
            assert_eq!(has("no_providers_registered"), !standby_expected, "{body}");
            assert_eq!(
                has("gateway_standby"),
                heartbeat && role != Runner,
                "{body}"
            );
            assert_eq!(has("tui_o:halted:8959001"), stalled, "{body}");
        }
    }
    db.finish().await;
}

fn mailbox_rows(body: &Value) -> &Vec<Value> {
    body["mailboxes"].as_array().expect("detail mailboxes")
}

/// Three mailbox channels per test, so no two tests share a channel actor.
fn mailboxes(test: u64) -> [u64; 3] {
    let base = 6_871_200_000 + test * 10;
    [base + 1, base + 2, base + 3]
}

/// Over the 300 ms link with a warm pool, every block arrives and nothing reads as slow: the
/// 2 s bound comes from concurrency, not from the deadline cutting reads short.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn health_handler_parallel_db_preserves_complete_results() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = Db::start(Duration::ZERO, 10).await;
    db.seed_blocks().await;
    db.warm(8).await;
    db.proxy.set_delay(RTT);
    let channels = mailboxes(1);
    let registry = registry_with_mailboxes(&channels).await;
    let addr = serve(app(&db.pool, Some(registry), Default::default())).await;
    for path in ["/health/detail", "/health"] {
        // Each request starts on the warm pool, not on new connections opened over the slow link.
        db.settle().await;
        let (_, body, elapsed) = http_get(addr, path).await;
        assert!(elapsed < BUDGET, "{path} {elapsed:?}: {body}");
        assert_eq!(
            (&body["db"], &body["server_up"]),
            (&Value::Bool(true), &Value::Bool(true))
        );
        assert!(
            !reasons(&body).iter().any(|reason| reason == "db_slow"),
            "{path}: {body}"
        );
        if path == "/health/detail" {
            assert_eq!(body["config_audit"]["checked"], 3, "{body}");
            assert_eq!(body["rate_limit_dispatch_gate"]["danger_pct"], 77, "{body}");
            assert!(body.get("active_session_audit").is_none(), "{body}");
            assert_eq!(mailbox_rows(&body).len(), channels.len(), "{body}");
            for row in mailbox_rows(&body) {
                assert!(row.get("tmux_present").is_none(), "{row}");
                assert!(row.get("process_present").is_none(), "{row}");
                assert!(row["session_lookup_error"].is_null(), "{row}");
                assert_eq!(row["session_record_present"], false, "{row}");
            }
        }
    }
    db.finish().await;
}

/// A pool wait, a stalled statement and a late read after a slow snapshot each still answer
/// inside 2 s with `db_slow`, keeping every read that did finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn health_handler_db_deadline_covers_late_queries() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let registry = registry_with_mailboxes(&mailboxes(2)).await;

    // The only connection is checked out, so every acquire waits.
    let db = Db::start(Duration::ZERO, 1).await;
    let held = db.pool.acquire().await.unwrap();
    let addr = serve(app(&db.pool, Some(registry.clone()), Default::default())).await;
    let (status, body, elapsed) = http_get(addr, "/health/detail").await;
    assert!(elapsed < BUDGET, "pool wait {elapsed:?}: {body}");
    assert_eq!((status, &body["db"]), (503, &Value::Bool(false)), "{body}");
    assert!(reasons(&body).contains(&"db_slow".to_string()), "{body}");
    assert!(body["release_source"].is_object() && body["delivery_record_rollout"].is_object());
    for row in mailbox_rows(&body) {
        assert_eq!(
            row["session_lookup_error"]["safety_gate"], "measurement_unavailable",
            "{row}"
        );
    }
    drop(held);
    db.finish().await;

    // One stalled statement costs only its own block.
    let db = Db::start(Duration::ZERO, 8).await;
    db.seed_blocks().await;
    db.proxy.stall("FROM kv_meta");
    let addr = serve(app(&db.pool, Some(registry.clone()), Default::default())).await;
    let (_, body, elapsed) = http_get(addr, "/health/detail").await;
    assert!(elapsed < BUDGET, "stalled kv {elapsed:?}: {body}");
    assert_eq!(body["db"], true, "{body}");
    assert!(reasons(&body).contains(&"db_slow".to_string()), "{body}");
    assert!(body.get("config_audit").is_none(), "{body}");
    assert!(body.get("active_session_audit").is_none(), "{body}");
    for row in mailbox_rows(&body) {
        assert!(row["session_lookup_error"].is_null(), "{row}");
    }
    db.finish().await;

    // A snapshot that takes 1 s leaves the late reads only the remaining 0.5 s.
    let db = Db::start(Duration::ZERO, 8).await;
    db.seed_blocks().await;
    db.proxy.stall("DISTINCT ON (thread_channel_id)");
    let detail = state(&db.pool, Some(registry.clone()), Default::default());
    let (_, body, elapsed) = registry_body_after(&detail, true, Duration::from_secs(1), None).await;
    assert!(elapsed < BUDGET, "late session read {elapsed:?}: {body}");
    assert!(reasons(&body).contains(&"db_slow".to_string()), "{body}");
    assert_eq!(body["config_audit"]["checked"], 3, "{body}");
    for row in mailbox_rows(&body) {
        let message = row["session_lookup_error"]["message"]
            .as_str()
            .unwrap_or_default();
        assert!(message.contains("during session lookup"), "{row}");
    }
    db.proxy.release();
    db.proxy.stall("FROM worker_nodes");
    let standby = state(
        &db.pool,
        Some(Arc::new(HealthRegistry::new())),
        standby_config(),
    );
    let (_, body, elapsed) =
        registry_body_after(&standby, false, Duration::from_secs(1), None).await;
    assert!(elapsed < BUDGET, "late standby read {elapsed:?}: {body}");
    assert!(reasons(&body).contains(&"db_slow".to_string()), "{body}");
    assert_eq!(body["db"], true);
    db.finish().await;
}

/// A SELECT 1 that never answers is an unready database, not a slow diagnostic: 503 with
/// `db_slow` and without `db_unavailable`, on both arms. The watchdog still reads it as an answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn health_handler_select1_timeout_is_unhealthy() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = Db::start(Duration::ZERO, 8).await;
    db.proxy.stall("SELECT 1");
    let check = |status: u16, body: &Value, elapsed: Duration| {
        assert!(elapsed < BUDGET, "{elapsed:?}: {body}");
        assert_eq!(status, 503, "{body}");
        assert_eq!(
            (&body["db"], &body["server_up"]),
            (&Value::Bool(false), &Value::Bool(false))
        );
        let reasons = reasons(body);
        assert!(reasons.contains(&"db_slow".to_string()), "{body}");
        assert!(!reasons.contains(&"db_unavailable".to_string()), "{body}");
    };
    let addr = serve(app(&db.pool, None, Default::default())).await;
    let (status, body, elapsed) = http_get(addr, "/health").await;
    check(status, &body, elapsed);

    let healthy =
        serde_json::json!({"status": "healthy", "degraded_reasons": [], "fully_recovered": true});
    let registry = state(
        &db.pool,
        Some(Arc::new(HealthRegistry::new())),
        Default::default(),
    );
    let (status, body, elapsed) =
        registry_body_after(&registry, false, Duration::ZERO, Some(healthy)).await;
    check(status, &body, elapsed);

    let api = axum::Router::new().nest("/api", app(&db.pool, None, Default::default()));
    let addr = serve(api).await.to_string();
    let outcome = tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        hang_forensics::probe_health_once(&addr, "127.0.0.1", deadline).outcome
    })
    .await
    .unwrap();
    let crumbs = hang_forensics::snapshot();
    let verdict = hang_forensics::classify_health(&outcome, crumbs.runtime_liveness(), &crumbs);
    assert_eq!(
        verdict,
        hang_forensics::HealthVerdict::Responsive,
        "{outcome:?}"
    );
    db.finish().await;
}

/// A snapshot that runs past the deadline is not a slow database: no `db_slow`, every mailbox
/// row unmeasured rather than absent, and the dispatch-gate read from the initial reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn health_handler_snapshot_delay_marks_bulk_unmeasured() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = Db::start(Duration::ZERO, 8).await;
    db.seed_blocks().await;
    let channels = mailboxes(3);
    let registry = registry_with_mailboxes(&channels).await;
    let state = state(&db.pool, Some(registry), Default::default());
    for detailed in [true, false] {
        let (_, body, elapsed) =
            registry_body_after(&state, detailed, Duration::from_millis(1_600), None).await;
        assert!(elapsed < BUDGET, "{elapsed:?}: {body}");
        assert!(
            !reasons(&body).iter().any(|reason| reason == "db_slow"),
            "{body}"
        );
        assert_eq!(body["db"], true, "{body}");
        if detailed {
            assert_eq!(body["rate_limit_dispatch_gate"]["danger_pct"], 77, "{body}");
            assert_eq!(mailbox_rows(&body).len(), channels.len(), "{body}");
            for row in mailbox_rows(&body) {
                let error = &row["session_lookup_error"];
                assert_eq!(error["safety_gate"], "measurement_unavailable", "{row}");
                let message = error["message"].as_str().unwrap_or_default();
                assert!(message.contains("before session lookup"), "{row}");
            }
        }
    }
    db.finish().await;
}

/// Repeated requests add no connection or thread; a cut or cancelled one leaves no probe in flight,
/// and the next reads correctly. It reruns alone in a new process, so it counts only its threads.
#[test]
fn health_handler_timeout_drops_all_db_guards() {
    if resource_regression_tests::rerun_alone(concat!(
        module_path!(),
        "::health_handler_timeout_drops_all_db_guards"
    )) {
        return;
    }
    let _serial = hang_forensics::counter_test_lock();
    counted_runtime().block_on(health_handler_timeout_drops_all_db_guards_body());
}

async fn health_handler_timeout_drops_all_db_guards_body() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = Db::start(Duration::ZERO, 8).await;
    db.seed_blocks().await;
    let registry = registry_with_mailboxes(&mailboxes(4)).await;
    let addr = serve(app(&db.pool, Some(registry.clone()), Default::default())).await;
    resource_regression_tests::repeated_requests_keep_resources(&db, addr).await;
    db.proxy.stall("FROM kv_meta");

    let before = hang_forensics::snapshot();
    let (_, body, _) = http_get(addr, "/health/detail").await;
    assert!(reasons(&body).contains(&"db_slow".to_string()), "{body}");
    let answered = hang_forensics::snapshot();
    assert_eq!(
        answered.db_in_flight, before.db_in_flight,
        "a cut read must release its slot"
    );
    assert!(
        crate::test_support::wait::poll_within(
            async || {
                let now = hang_forensics::snapshot();
                (now.db_probes_started != answered.db_probes_started
                    || now.db_in_flight != before.db_in_flight)
                    .then_some(())
                    .ok_or_else(|| "no probe runs on after the cut read".into())
            },
            Duration::from_millis(500),
            "probe activity after the cut read"
        )
        .await
        .is_err(),
        "nothing runs on after"
    );
    let later = hang_forensics::snapshot();
    assert_eq!(
        later.db_probes_started, answered.db_probes_started,
        "nothing runs on after"
    );
    assert_eq!(later.db_in_flight, before.db_in_flight);

    // Dropping the handler future mid-read, as a closed client connection does.
    let mut request = axum::http::Request::builder()
        .uri("/health/detail")
        .body(axum::body::Body::empty())
        .unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:8791".parse::<SocketAddr>().unwrap(),
    ));
    let handler =
        tower::ServiceExt::oneshot(app(&db.pool, Some(registry), Default::default()), request);
    let cut = tokio::time::timeout(Duration::from_millis(300), handler).await;
    assert!(
        cut.is_err(),
        "the stalled read must still be pending at 300 ms"
    );
    assert_eq!(
        hang_forensics::snapshot().db_in_flight,
        before.db_in_flight,
        "cancelled"
    );

    db.proxy.release();
    let (status, body, _) = http_get(addr, "/health/detail").await;
    assert_eq!(body["db"], true, "{status} {body}");
    assert!(
        !reasons(&body).iter().any(|reason| reason == "db_slow"),
        "{body}"
    );
    assert_eq!(body["config_audit"]["checked"], 3, "{body}");
    resource_regression_tests::connections_return_after_cuts(&db).await;
    db.finish().await;
}

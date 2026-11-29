//! The reader through real Contexts on a real database: one connection per Context, fresh
//! values, the caller's deadline and the acquire bound, and Contexts that never share a reader.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::db::pg_wire_proxy::PgWireProxy;
use crate::engine::ops::register_globals_with_supervisor_and_pg;
use crate::utils::bridge_deadline::ScopedBridgeDeadline;

/// config scalar, config blob fallback, kv live, kv expiring later, kv missing.
const READ_ALL: &str = r#"JSON.stringify([
    agentdesk.config.get("amp_scalar"),
    agentdesk.config.get("maxEntryRetries"),
    agentdesk.kv.get("live"),
    agentdesk.kv.get("soon"),
    agentdesk.kv.get("missing")
])"#;
const RAW_LIVE: &str = r#"agentdesk.kv.__getRaw("live")"#;
const GET_LIVE: &str = r#"JSON.stringify(agentdesk.kv.get("live"))"#;
const GET_SOON: &str = r#"JSON.stringify(agentdesk.kv.get("soon"))"#;
const DEADLINE_EXCEEDED: &str =
    r#"{"error":"bridge deadline exceeded during async bridge operation"}"#;
const WAIT: Duration = Duration::from_secs(10);

/// One Context with every op registered as the policy engine registers them.
pub(super) struct Js {
    context: rquickjs::Context,
    _runtime: rquickjs::Runtime,
}

impl Js {
    pub(super) fn new(pool: &sqlx::PgPool) -> Self {
        let runtime = rquickjs::Runtime::new().unwrap();
        let context = rquickjs::Context::full(&runtime).unwrap();
        context
            .with(|ctx| {
                register_globals_with_supervisor_and_pg(
                    &ctx,
                    Some(pool.clone()),
                    crate::supervisor::BridgeHandle::new(),
                )
            })
            .unwrap();
        Self {
            context,
            _runtime: runtime,
        }
    }

    pub(super) fn eval(&self, code: &str) -> String {
        self.context
            .with(|ctx| ctx.eval::<String, _>(code))
            .unwrap()
    }
}

/// Writes through the existing kv write bridge, from a Context of its own.
pub(super) fn write(pool: &sqlx::PgPool, writes: &[String]) {
    let js = Js::new(pool);
    for write in writes {
        let answer = js.eval(&format!("JSON.stringify({write})"));
        assert!(answer.contains(r#""ok":true"#), "{write}: {answer}");
    }
}

/// `amp_scalar` and `live` take the given values; `maxEntryRetries` exists only in the blob.
pub(super) fn seed(pool: &sqlx::PgPool, scalar: &str, live: &str) {
    write(
        pool,
        &[
            r#"JSON.parse(agentdesk.kv.delete("maxEntryRetries"))"#.to_string(),
            format!("agentdesk.kv.set('amp_scalar', {scalar:?}, 0)"),
            r#"agentdesk.kv.set("runtime-config", '{"maxEntryRetries":7}', 0)"#.to_string(),
            format!("agentdesk.kv.set('live', {live:?}, 0)"),
            r#"agentdesk.kv.set("soon", "later", 3600)"#.to_string(),
        ],
    );
}

/// Executions of either policy read SELECT the proxy forwarded since its last reset.
fn policy_selects(proxy: &PgWireProxy) -> usize {
    proxy
        .executions()
        .iter()
        .filter(|sql| sql.contains("FROM kv_meta") && sql.contains("WHERE key = $1"))
        .count()
}

/// Waits for a condition the database or proxy reaches on its own, failing after `WAIT`.
pub(super) async fn until(what: &str, mut done: impl FnMut() -> bool) {
    adk_test_support::test_support::wait::poll_within(
        async || {
            done()
                .then_some(())
                .ok_or_else(|| format!("timed out waiting for {what}"))
        },
        WAIT,
        what,
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn policy_read_bridge_reuses_context_resources() {
    let db = TestPostgresDb::create().await;
    let direct = db.connect_and_migrate().await;
    seed(&direct, "s1", "v1");
    let proxy = PgWireProxy::start(&db.database_url, Duration::ZERO).await;
    let pool = proxy.pool(2);
    let js = Js::new(&pool);
    assert_eq!(
        proxy.accepted(),
        0,
        "registering a Context opens no connection"
    );

    for _ in 0..10 {
        assert_eq!(js.eval(READ_ALL), r#"["s1",7,"v1","later",null]"#);
    }
    assert_eq!(proxy.accepted(), 1, "every read shares one connection");
    assert_eq!(policy_selects(&proxy), 50, "every read runs its SELECTs");

    write(
        &direct,
        &[r#"agentdesk.kv.set("amp_scalar", "s2", 0)"#.to_string()],
    );
    assert_eq!(
        js.eval(
            r#"JSON.stringify([
                agentdesk.config.get("amp_scalar"),
                agentdesk.kv.set("live", "v2", 0),
                agentdesk.kv.get("live"),
                JSON.parse(agentdesk.kv.delete("live")),
                agentdesk.kv.get("live")
            ])"#
        ),
        r#"["s2",{"ok":true},"v2",{"ok":true},null]"#,
        "a read right after a write sees the write"
    );

    // Expiry is the database clock's: once another Context sees the key gone, so does this one.
    write(
        &direct,
        &[r#"agentdesk.kv.set("soon", "later", 1)"#.to_string()],
    );
    assert_eq!(js.eval(GET_SOON), r#""later""#);
    let observer = Js::new(&direct);
    until("the key to expire", || observer.eval(GET_SOON) == "null").await;
    assert_eq!(js.eval(GET_SOON), "null");
    drop(observer);

    pool.close().await;
    until("only the reader's own connection to stay open", || {
        proxy.open() == 1
    })
    .await;
    drop(js);
    until("the dropped Context's connection to close", || {
        proxy.open() == 0
    })
    .await;
    direct.close().await;
    drop(proxy);
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn policy_read_bridge_deadline_and_context_isolation() {
    let db = TestPostgresDb::create().await;
    let direct = db.connect_and_migrate().await;
    seed(&direct, "s1", "v1");
    let proxy = PgWireProxy::start(&db.database_url, Duration::from_millis(400)).await;
    let pool = proxy.pool(2);

    // The handshake takes 400 ms and the SELECT is held: one 1.2 s budget covers both.
    proxy.stall("FROM kv_meta");
    let js = Js::new(&pool);
    let started = Instant::now();
    let answer = {
        let _deadline = ScopedBridgeDeadline::new(Duration::from_millis(1_200));
        js.eval(RAW_LIVE)
    };
    let elapsed = started.elapsed();
    assert_eq!(answer, DEADLINE_EXCEEDED);
    assert!(
        (Duration::from_millis(1_150)..Duration::from_millis(1_500)).contains(&elapsed),
        "the caller's deadline ends the read: {elapsed:?}"
    );
    until("the timed-out connection to close", || proxy.open() == 0).await;
    proxy.release();
    proxy.set_delay(Duration::ZERO);
    proxy.reset_executions();
    assert_eq!(js.eval(GET_LIVE), r#""v1""#);
    assert_eq!(proxy.accepted(), 2, "the next read opens a new connection");
    assert_eq!(
        policy_selects(&proxy),
        1,
        "the timed-out SELECT is not rerun"
    );

    // PostgreSQL refuses a NUL in text: the SELECT fails once and costs the connection.
    proxy.reset_executions();
    let failed = js.eval(r#"agentdesk.kv.__getRaw("bad\u0000key")"#);
    assert!(
        failed.starts_with(r#"{"error":"load postgres kv_meta bad\u0000key: "#),
        "{failed}"
    );
    assert_eq!(policy_selects(&proxy), 1, "a failed SELECT is not rerun");
    assert_eq!(js.eval(GET_LIVE), r#""v1""#);
    assert_eq!(proxy.accepted(), 3);

    // A Context whose SELECT is held does not hold up a Context on another pool.
    let side = PgWireProxy::start(&db.database_url, Duration::ZERO).await;
    let side_pool = side.pool(2);
    proxy.stall("FROM kv_meta");
    let accepted = proxy.accepted();
    let (held_tx, held_rx) = mpsc::channel();
    let held_pool = pool.clone();
    let held = std::thread::spawn(move || {
        let js = Js::new(&held_pool);
        held_tx.send(js.eval(RAW_LIVE)).unwrap();
    });
    until("the held Context to connect", || {
        proxy.accepted() > accepted
    })
    .await;
    let (free_tx, free_rx) = mpsc::channel();
    let free_pool = side_pool.clone();
    let free = std::thread::spawn(move || {
        let js = Js::new(&free_pool);
        free_tx.send(js.eval(RAW_LIVE)).unwrap();
    });
    assert_eq!(
        free_rx
            .recv_timeout(WAIT)
            .expect("the other Context answers"),
        r#"{"found":true,"value":"v1"}"#
    );
    assert!(held_rx.try_recv().is_err(), "the held read is still held");
    proxy.release();
    assert_eq!(
        held_rx.recv_timeout(WAIT).expect("the held read finishes"),
        r#"{"found":true,"value":"v1"}"#
    );
    held.join().unwrap();
    free.join().unwrap();

    drop(js);
    pool.close().await;
    side_pool.close().await;
    direct.close().await;
    drop((proxy, side));
    db.drop().await;
}

/// Main and tick engines on two pools in front of one database, seeded through Rust intents rather
/// than a Context, so no reader exists before theirs: each engine reads only through its own pool.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn policy_read_bridge_engines_read_through_their_own_source() {
    let db = TestPostgresDb::create().await;
    let direct = db.connect_and_migrate().await;
    let kv = |key: &str, value: &str, ttl_seconds| crate::engine::intent::Intent::SetKV {
        key: key.to_string(),
        value: value.to_string(),
        ttl_seconds,
    };
    let seeded = crate::engine::intent::execute_intents_with_backends(
        Some(&direct),
        None,
        vec![
            crate::engine::intent::Intent::DeleteKV {
                key: "maxEntryRetries".to_string(),
            },
            kv("amp_scalar", "s1", 0),
            kv("runtime-config", r#"{"maxEntryRetries":7}"#, 0),
            kv("live", "v1", 0),
            kv("soon", "later", 3_600),
        ],
    );
    assert_eq!(seeded.errors, 0, "the seed writes succeed");
    let (main_proxy, tick_proxy) = (
        PgWireProxy::start(&db.database_url, Duration::ZERO).await,
        PgWireProxy::start(&db.database_url, Duration::ZERO).await,
    );
    let (main_pool, tick_pool) = (main_proxy.pool(2), tick_proxy.pool(2));
    let mut config = crate::config::Config::default();
    config.policies.dir = std::path::PathBuf::from("/nonexistent");
    config.policies.hot_reload = false;
    let main = crate::engine::PolicyEngine::new_with_pg(
        &config,
        Some(main_pool.clone()),
        crate::services::discord::health::slot_row_host_refusal,
    )
    .unwrap();
    let tick = crate::engine::PolicyEngine::new_for_tick(
        &config,
        Some(tick_pool.clone()),
        crate::services::discord::health::slot_row_host_refusal,
    )
    .unwrap();
    let mut answers = Vec::new();
    for engine in [&main, &main, &main, &tick, &tick, &tick] {
        answers.push(engine.eval_js::<String>(READ_ALL).unwrap());
    }
    assert_eq!(
        (policy_selects(&main_proxy), policy_selects(&tick_proxy)),
        (15, 15),
        "each engine's five SELECTs per read go to its own pool"
    );
    assert!(
        answers
            .iter()
            .all(|answer| answer == r#"["s1",7,"v1","later",null]"#),
        "{answers:?}"
    );

    drop((main, tick));
    main_pool.close().await;
    tick_pool.close().await;
    direct.close().await;
    drop((main_proxy, tick_proxy));
    db.drop().await;
}

/// Runs reads on a thread with no runtime, as the policy actor does, each with its budget.
fn reads_on_a_thread(
    pool: sqlx::PgPool,
    budgets: Vec<Option<Duration>>,
) -> mpsc::Receiver<(String, Duration)> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let js = Js::new(&pool);
        for budget in budgets {
            let started = Instant::now();
            let _deadline = budget.map(ScopedBridgeDeadline::new);
            let answer = js.eval(RAW_LIVE);
            if tx.send((answer, started.elapsed())).is_err() {
                return;
            }
        }
    });
    rx
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn policy_read_bridge_bounds_connecting_by_the_acquire_timeout_or_an_earlier_deadline() {
    let db = TestPostgresDb::create().await;
    // Every handshake waits 30 s at the proxy; the source pool gives up acquiring after 800 ms.
    let proxy = PgWireProxy::start(&db.database_url, Duration::from_secs(30)).await;
    let options = proxy.pool(1).connect_options().as_ref().clone();
    let source = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(800))
        .connect_lazy_with(options);

    let answers = reads_on_a_thread(source.clone(), vec![None, Some(Duration::from_millis(300))]);
    let (unbounded, elapsed) = answers
        .recv_timeout(WAIT)
        .expect("a read without a deadline ends at the acquire timeout");
    assert_eq!(
        unbounded,
        r#"{"error":"connect postgres bridge pool: pool timed out while waiting for an open connection"}"#
    );
    assert!(
        (Duration::from_millis(780)..Duration::from_millis(1_500)).contains(&elapsed),
        "{elapsed:?}"
    );
    let (bounded, elapsed) = answers
        .recv_timeout(WAIT)
        .expect("a read with a shorter deadline ends at it");
    assert_eq!(bounded, DEADLINE_EXCEEDED);
    assert!(
        (Duration::from_millis(280)..Duration::from_millis(780)).contains(&elapsed),
        "{elapsed:?}"
    );

    source.close().await;
    drop(proxy);
    db.drop().await;
}

mod config_ops_tests {
    use crate::engine::ops::config_ops::{
        RUNTIME_CONFIG_BLOB_KEY, resolve_config_get_raw, should_load_runtime_config,
    };

    struct TestDatabase {
        admin_url: String,
        database_name: String,
        database_url: String,
    }

    impl TestDatabase {
        async fn create() -> Self {
            let admin_url = crate::dispatch::test_support::postgres_admin_database_url();
            let database_name = format!("agentdesk_config_ops_{}", uuid::Uuid::new_v4().simple());
            let database_url = format!(
                "{}/{}",
                crate::dispatch::test_support::postgres_base_database_url(),
                database_name
            );
            crate::db::postgres::create_test_database(
                &admin_url,
                &database_name,
                "config ops pg tests",
            )
            .await
            .expect("create config ops postgres test db");
            Self {
                admin_url,
                database_name,
                database_url,
            }
        }

        async fn drop(self) {
            crate::db::postgres::drop_test_database(
                &self.admin_url,
                &self.database_name,
                "config ops pg tests",
            )
            .await
            .expect("drop config ops postgres test db");
        }
    }

    #[test]
    fn config_get_raw_queries_runtime_blob_only_for_allowlisted_scalar_misses() {
        assert!(!should_load_runtime_config("maxRetries", Some("9")));
        assert!(should_load_runtime_config("maxRetries", None));
        assert!(!should_load_runtime_config(RUNTIME_CONFIG_BLOB_KEY, None));
        assert!(!should_load_runtime_config("privateBlobField", None));
    }

    #[test]
    fn config_get_raw_never_exposes_the_reserved_runtime_blob_key() {
        let runtime_blob = r#"{"maxRetries":7}"#;

        assert_eq!(
            resolve_config_get_raw(
                RUNTIME_CONFIG_BLOB_KEY,
                Some(runtime_blob),
                Some(runtime_blob)
            ),
            "null"
        );
    }

    #[test]
    fn config_get_raw_keeps_scalar_string_semantics_and_precedence() {
        let runtime_blob = r#"{"review_enabled":true,"maxRetries":7}"#;

        assert_eq!(
            resolve_config_get_raw("review_enabled", Some("false"), Some(runtime_blob)),
            r#""false""#,
            "existing CONFIG_KEYS scalars must still reach JS as strings"
        );
        assert_eq!(
            resolve_config_get_raw("maxRetries", Some("9"), Some(runtime_blob)),
            r#""9""#,
            "a legacy runtime scalar must win over the blob"
        );
    }

    #[test]
    fn config_get_raw_preserves_runtime_blob_json_types() {
        let runtime_blob = r#"{
            "staleDispatchedRecoverNullDispatch": false,
            "maxRetries": 7,
            "staleDispatchedTerminalStatuses": "failed,expired"
        }"#;
        let array_blob = r#"{
            "staleDispatchedTerminalStatuses": ["failed", "expired"]
        }"#;

        assert_eq!(
            resolve_config_get_raw(
                "staleDispatchedRecoverNullDispatch",
                None,
                Some(runtime_blob)
            ),
            "false"
        );
        assert_eq!(
            resolve_config_get_raw("maxRetries", None, Some(runtime_blob)),
            "7"
        );
        assert_eq!(
            resolve_config_get_raw("staleDispatchedTerminalStatuses", None, Some(runtime_blob)),
            r#""failed,expired""#
        );
        assert_eq!(
            resolve_config_get_raw("staleDispatchedTerminalStatuses", None, Some(array_blob)),
            r#"["failed","expired"]"#
        );
    }

    #[test]
    fn config_get_raw_runtime_blob_fallback_is_allowlisted_and_fail_closed() {
        assert_eq!(
            resolve_config_get_raw(
                "privateBlobField",
                None,
                Some(r#"{"privateBlobField":"secret"}"#)
            ),
            "null"
        );
        assert_eq!(
            resolve_config_get_raw("maxRetries", None, Some("not-json")),
            "null"
        );
        assert_eq!(
            resolve_config_get_raw("maxRetries", None, Some("[]")),
            "null"
        );
        assert_eq!(
            resolve_config_get_raw("maxRetries", None, Some("{}")),
            "null"
        );
        assert_eq!(resolve_config_get_raw("maxRetries", None, None), "null");
    }

    async fn eval_json(engine: &crate::engine::PolicyEngine, script: &str) -> serde_json::Value {
        let raw: String = engine.eval_js(script).expect("evaluate config get");
        serde_json::from_str(&raw).expect("parse config get result")
    }

    /// Key-table keys reach policies as the resolver's typed value, floored and never `null`,
    /// even without a readable kv layer; other keys keep the raw contract.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn policy_config_get_returns_the_resolved_value_for_key_table_keys() {
        let database = TestDatabase::create().await;
        let pool =
            crate::db::postgres::connect_test_pool(&database.database_url, "config ops pg tests")
                .await
                .expect("connect config ops postgres test db");
        sqlx::query("CREATE TABLE kv_meta (key TEXT PRIMARY KEY, value TEXT)")
            .execute(&pool)
            .await
            .expect("create config ops kv_meta table");
        for (key, value) in [
            (
                RUNTIME_CONFIG_BLOB_KEY,
                r#"{"maxEntryRetries":0,"rateLimitStaleSec":"300"}"#,
            ),
            ("maxEntryRetries", "9"),
            ("requested_timeout_min", "0"),
            ("in_progress_stale_min", "abc"),
            ("review_enabled", "false"),
        ] {
            sqlx::query("INSERT INTO kv_meta (key, value) VALUES ($1, $2)")
                .bind(key)
                .bind(value)
                .execute(&pool)
                .await
                .expect("seed config ops kv_meta");
        }
        let mut config = crate::config::Config::default();
        config.policies.dir = std::path::PathBuf::from("/nonexistent");
        config.policies.hot_reload = false;
        let engine = crate::engine::PolicyEngine::new_with_pg(
            &config,
            Some(pool.clone()),
            crate::services::discord::health::slot_row_host_refusal,
        )
        .expect("build config ops PolicyEngine");
        let read = r#"JSON.stringify({
            retries: agentdesk.config.get("maxEntryRetries"),
            staleSec: agentdesk.config.get("rateLimitStaleSec"),
            requested: agentdesk.config.get("requested_timeout_min"),
            inProgress: agentdesk.config.get("in_progress_stale_min"),
            compact: agentdesk.config.get("context_compact_percent"),
            scalar: agentdesk.config.get("review_enabled"),
            miss: agentdesk.config.get("rateLimitWarningPct")
        })"#;
        assert_eq!(
            eval_json(&engine, read).await,
            serde_json::json!({
                "retries": 1, "staleSec": 600, "requested": 1, "inProgress": 120,
                "compact": 60, "scalar": "false", "miss": null
            }),
            "zero floors to 1, the legacy scalar is ignored, bad values fall through"
        );

        for blob in [
            r#"{"maxEntryRetries":"7"}"#,
            r#"{"maxEntryRetries":7.5}"#,
            "{}",
            "not-json",
            "[]",
        ] {
            sqlx::query("UPDATE kv_meta SET value = $1 WHERE key = $2")
                .bind(blob)
                .bind(RUNTIME_CONFIG_BLOB_KEY)
                .execute(&pool)
                .await
                .expect("rewrite runtime-config");
            assert_eq!(
                eval_json(
                    &engine,
                    r#"JSON.stringify(agentdesk.config.get("maxEntryRetries"))"#
                )
                .await,
                serde_json::json!(3),
                "{blob}"
            );
        }

        pool.close().await;
        database.drop().await;
        assert_eq!(
            eval_json(&engine, read).await,
            serde_json::json!({
                "retries": 3, "staleSec": 600, "requested": 45, "inProgress": 120,
                "compact": 60, "scalar": null, "miss": null
            }),
            "an unreadable kv layer falls back to YAML or the default only for key-table keys"
        );
        drop(engine);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn policy_engine_config_get_query_error_fails_closed_with_live_postgres() {
        let database = TestDatabase::create().await;
        let pool =
            crate::db::postgres::connect_test_pool(&database.database_url, "config ops pg tests")
                .await
                .expect("connect config ops postgres test db");

        let test_result: Result<(String, i32, bool), String> = async {
            sqlx::query("CREATE TABLE kv_meta (key TEXT PRIMARY KEY, value TEXT)")
                .execute(&pool)
                .await
                .map_err(|error| format!("create config ops kv_meta table: {error}"))?;
            sqlx::query("INSERT INTO kv_meta (key, value) VALUES ($1, $2)")
                .bind("review_enabled")
                .bind("false")
                .execute(&pool)
                .await
                .map_err(|error| format!("seed config ops scalar: {error}"))?;

            let mut config = crate::config::Config::default();
            config.policies.dir = std::path::PathBuf::from("/nonexistent");
            config.policies.hot_reload = false;
            let engine = crate::engine::PolicyEngine::new_with_pg(
                &config,
                Some(pool.clone()),
                crate::services::discord::health::slot_row_host_refusal,
            )
            .map_err(|error| format!("build config ops PolicyEngine: {error}"))?;
            let before: String = engine
                .eval_js(r#"agentdesk.config.get("review_enabled")"#)
                .map_err(|error| {
                    format!("evaluate pre-error scalar through PolicyEngine: {error}")
                })?;

            sqlx::query("DROP TABLE kv_meta")
                .execute(&pool)
                .await
                .map_err(|error| format!("drop config ops kv_meta table: {error}"))?;
            let connection_probe = sqlx::query_scalar::<_, i32>("SELECT 1")
                .fetch_one(&pool)
                .await
                .map_err(|error| format!("probe live postgres after kv_meta drop: {error}"))?;
            let query_error_is_null = engine
                .eval_js::<bool>(r#"agentdesk.config.get("review_enabled") === null"#)
                .map_err(|error| {
                    format!("evaluate query-error config get through PolicyEngine: {error}")
                })?;

            Ok((before, connection_probe, query_error_is_null))
        }
        .await;

        pool.close().await;
        database.drop().await;

        let (before, connection_probe, query_error_is_null) =
            test_result.expect("complete query-error config get contract");
        assert_eq!(
            before, "false",
            "valid scalar semantics must remain unchanged"
        );
        assert_eq!(
            connection_probe, 1,
            "the PostgreSQL connection must remain live"
        );
        assert!(
            query_error_is_null,
            "a kv_meta query error must become JS null instead of invalid JSON"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn policy_engine_config_get_preserves_types_precedence_and_fail_closed_contract() {
        let database = TestDatabase::create().await;
        let pool =
            crate::db::postgres::connect_test_pool(&database.database_url, "config ops pg tests")
                .await
                .expect("connect config ops postgres test db");
        sqlx::query("CREATE TABLE kv_meta (key TEXT PRIMARY KEY, value TEXT)")
            .execute(&pool)
            .await
            .expect("create config ops kv_meta table");
        sqlx::query("INSERT INTO kv_meta (key, value) VALUES ($1, $2), ($3, $4), ($5, $6)")
            .bind(RUNTIME_CONFIG_BLOB_KEY)
            .bind(
                r#"{
                    "maxEntryRetries": 7,
                    "maxRetries": 6,
                    "staleDispatchedTerminalStatuses": "failed,expired",
                    "staleDispatchedRecoverNullDispatch": false,
                    "staleDispatchedGraceMin": null,
                    "privateBlobField": "secret"
                }"#,
            )
            .bind("maxEntryRetries")
            .bind("9")
            .bind("review_enabled")
            .bind("false")
            .execute(&pool)
            .await
            .expect("seed config ops kv_meta values");

        let mut config = crate::config::Config::default();
        config.policies.dir = std::path::PathBuf::from("/nonexistent");
        config.policies.hot_reload = false;
        let engine = crate::engine::PolicyEngine::new_with_pg(
            &config,
            Some(pool.clone()),
            crate::services::discord::health::slot_row_host_refusal,
        )
        .expect("build config ops PolicyEngine");

        let initial_json: String = engine
            .eval_js(
                r#"JSON.stringify({
                    scalar: agentdesk.config.get("review_enabled"),
                    precedence: agentdesk.config.get("maxEntryRetries"),
                    boolValue: agentdesk.config.get("staleDispatchedRecoverNullDispatch"),
                    intValue: agentdesk.config.get("maxRetries"),
                    stringValue: agentdesk.config.get("staleDispatchedTerminalStatuses"),
                    nullValue: agentdesk.config.get("staleDispatchedGraceMin"),
                    miss: agentdesk.config.get("rateLimitWarningPct"),
                    unknown: agentdesk.config.get("privateBlobField"),
                    reserved: agentdesk.config.get("runtime-config")
                })"#,
            )
            .expect("evaluate config get initial values through PolicyEngine");
        let initial: serde_json::Value =
            serde_json::from_str(&initial_json).expect("parse PolicyEngine config result");
        assert_eq!(
            initial,
            serde_json::json!({
                "scalar": "false",
                "precedence": 7,
                "boolValue": false,
                "intValue": 6,
                "stringValue": "failed,expired",
                "nullValue": null,
                "miss": null,
                "unknown": null,
                "reserved": null
            })
        );

        sqlx::query("DELETE FROM kv_meta WHERE key = $1")
            .bind("maxEntryRetries")
            .execute(&pool)
            .await
            .expect("delete legacy runtime scalar");
        sqlx::query("UPDATE kv_meta SET value = $1 WHERE key = $2")
            .bind(
                r#"{
                    "maxEntryRetries": 7,
                    "staleDispatchedTerminalStatuses": ["failed", "expired"]
                }"#,
            )
            .bind(RUNTIME_CONFIG_BLOB_KEY)
            .execute(&pool)
            .await
            .expect("write array runtime-config");
        let array_json: String = engine
            .eval_js(
                r#"JSON.stringify({
                    blobAfterScalarRemoval: agentdesk.config.get("maxEntryRetries"),
                    arrayValue: agentdesk.config.get("staleDispatchedTerminalStatuses")
                })"#,
            )
            .expect("evaluate config get array values through PolicyEngine");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&array_json).expect("parse array result"),
            serde_json::json!({
                "blobAfterScalarRemoval": 7,
                "arrayValue": ["failed", "expired"]
            })
        );

        sqlx::query("UPDATE kv_meta SET value = $1 WHERE key = $2")
            .bind("not-json")
            .bind(RUNTIME_CONFIG_BLOB_KEY)
            .execute(&pool)
            .await
            .expect("write malformed runtime-config");
        assert_eq!(
            engine
                .eval_js::<String>(
                    r#"JSON.stringify({
                        known: agentdesk.config.get("maxRetries"),
                        scalar: agentdesk.config.get("review_enabled"),
                        reserved: agentdesk.config.get("runtime-config")
                    })"#
                )
                .expect("evaluate malformed blob through PolicyEngine"),
            r#"{"known":null,"scalar":"false","reserved":null}"#
        );
        sqlx::query("UPDATE kv_meta SET value = $1 WHERE key = $2")
            .bind("[]")
            .bind(RUNTIME_CONFIG_BLOB_KEY)
            .execute(&pool)
            .await
            .expect("write non-object runtime-config");
        assert!(
            engine
                .eval_js::<bool>(r#"agentdesk.config.get("maxRetries") === null"#)
                .expect("evaluate non-object blob through PolicyEngine")
        );

        sqlx::query("UPDATE kv_meta SET value = $1 WHERE key = $2")
            .bind(r#"{"maxRetries":55}"#)
            .bind(RUNTIME_CONFIG_BLOB_KEY)
            .execute(&pool)
            .await
            .expect("restore valid runtime-config before query error check");
        assert!(
            engine
                .eval_js::<bool>(r#"agentdesk.config.get("maxRetries") === 55"#)
                .expect("evaluate pre-error runtime-config through PolicyEngine"),
            "the pre-error query must prove the configured value is readable"
        );
        pool.close().await;
        database.drop().await;
        assert!(
            engine
                .eval_js::<bool>(r#"agentdesk.config.get("maxRetries") === null"#)
                .expect("evaluate closed-pool query through PolicyEngine"),
            "database errors must preserve the fail-closed JS contract"
        );
        drop(engine);
    }
}

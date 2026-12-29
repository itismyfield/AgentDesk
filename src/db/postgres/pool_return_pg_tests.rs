use super::*;
use crate::db::pg_wire_proxy::PgWireProxy;
use crate::db::relay_dead_letter::{self as dlq, RelayDeadLetterRecord};
use crate::db::test_postgres_db::TestPostgresDb;
use sqlx::{Connection, PgConnection};

fn runtime_options() -> PgPoolOptions {
    pool_options(PoolConnectSettings {
        max_connections: 1,
        acquire_timeout: Duration::from_secs(2),
        idle_timeout: Duration::from_secs(300),
        max_lifetime: Duration::from_secs(1800),
        test_before_acquire: true,
    })
}

async fn observer(db: &TestPostgresDb) -> PgConnection {
    let mut observer = PgConnection::connect(&db.database_url).await.unwrap();
    sqlx::raw_sql("CREATE TABLE pool_return_markers (nonce TEXT PRIMARY KEY)")
        .execute(&mut observer)
        .await
        .unwrap();
    observer
}

async fn idle(pool: &PgPool) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while pool.num_idle() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("one-slot pool returned its connection");
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "current_thread")]
async fn idle_connection_releases_large_buffers_and_remains_usable_pg() {
    #[cfg(target_env = "gnu")]
    fn allocated() -> usize {
        // SAFETY: mallinfo2 takes no arguments and returns a snapshot by value.
        let info = unsafe { libc::mallinfo2() };
        info.uordblks + info.hblkhd
    }

    let db = TestPostgresDb::create().await;
    let pool = runtime_options().connect(&db.database_url).await.unwrap();
    idle(&pool).await;
    #[cfg(target_env = "gnu")]
    let before = allocated();
    let pid = {
        let text = "x".repeat(32 * 1024 * 1024);
        let (pid, reply): (i32, String) = sqlx::query_as("SELECT pg_backend_pid(), $1::text")
            .bind(&text)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(reply == text);
        pid
    };
    idle(&pool).await;
    #[cfg(target_env = "gnu")]
    let retained = allocated().saturating_sub(before);
    let next: (i32, i32) = sqlx::query_as("SELECT pg_backend_pid(), 42")
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;
    db.drop().await;
    assert_eq!(next, (pid, 42));
    #[cfg(target_env = "gnu")]
    assert!(retained <= 8 * 1024 * 1024, "retained {retained} bytes");
}

async fn insert_marker(pool: &PgPool) {
    sqlx::query("INSERT INTO pool_return_markers VALUES ('after-return')")
        .execute(pool)
        .await
        .unwrap();
}

async fn marker_count(observer: &mut PgConnection) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM pool_return_markers")
        .fetch_one(observer)
        .await
        .unwrap()
}

async fn rollback_count(observer: &mut PgConnection) -> i64 {
    sqlx::query_scalar(
        "SELECT xact_rollback FROM pg_stat_database WHERE datname = current_database()",
    )
    .fetch_one(observer)
    .await
    .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn dead_letter_timeout_during_begin_does_not_poison_next_borrower_pg() {
    let db = TestPostgresDb::create().await;
    let migrated = db.connect_and_migrate().await;
    migrated.close().await;
    let proxy = PgWireProxy::start(&db.database_url, Duration::ZERO).await;
    let pool = runtime_options()
        .connect_with(proxy.connect_options())
        .await
        .unwrap();
    idle(&pool).await;
    proxy.stall("BEGIN");
    let operation = tokio::spawn({
        let pool = pool.clone();
        async move {
            dlq::record_too_old(
                Some(&pool),
                RelayDeadLetterRecord {
                    kind: dlq::KIND_CATCH_UP_TOO_OLD.into(),
                    channel_id: "7844".into(),
                    author_id: None,
                    message_id: Some("1".into()),
                    content: "cancelled input".into(),
                    reason: "too old".into(),
                },
            )
            .await
        }
    });
    proxy
        .wait_held(tokio::time::Instant::now() + Duration::from_secs(2))
        .await;
    assert_eq!(operation.await.unwrap(), None, "real DLQ timeout fired");
    proxy.release();
    sqlx::query("SELECT COUNT(*) FROM intake_outbox")
        .execute(&pool)
        .await
        .unwrap();
    let owner = crate::services::tui_o::ownership::execution::read_observation(
        &pool,
        "codex",
        7844,
        "pool-return-test",
    )
    .await;
    let next = sqlx::query("SELECT 1").execute(&pool).await;
    eprintln!(
        "owner_error={:?}; next_consumer={next:?}",
        owner.as_ref().err().map(|e| &e.reason)
    );
    assert!(owner.is_ok(), "owner read must start a fresh transaction");
    assert!(next.is_ok(), "next borrower must not receive 25P02");
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn write_after_cancelled_begin_is_visible_to_other_sessions_pg() {
    let db = TestPostgresDb::create().await;
    let mut observer = observer(&db).await;
    let proxy = PgWireProxy::start(&db.database_url, Duration::ZERO).await;
    let pool = runtime_options()
        .connect_with(proxy.connect_options())
        .await
        .unwrap();
    idle(&pool).await;
    proxy.stall("BEGIN");
    let operation = tokio::spawn({
        let pool = pool.clone();
        async move { pool.begin().await }
    });
    proxy
        .wait_held(tokio::time::Instant::now() + Duration::from_secs(2))
        .await;
    operation.abort();
    assert!(operation.await.unwrap_err().is_cancelled());
    proxy.release();
    insert_marker(&pool).await;
    let count = marker_count(&mut observer).await;
    eprintln!("observer_count={count}");
    assert_eq!(
        count, 1,
        "successful INSERT must be committed for another session"
    );
    pool.close().await;
    observer.close().await.unwrap();
    db.drop().await;
}

#[derive(Clone, Default)]
struct CapturingWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for CapturingWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturingWriter {
    type Writer = Self;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn returned_connection_disposition_pg() {
    let db = TestPostgresDb::create().await;
    let mut observer = observer(&db).await;
    let writer = CapturingWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(writer.clone())
        .with_env_filter(format!(
            "{},sqlx::postgres::notice=warn",
            crate::logging::DEFAULT_TRACING_DIRECTIVE
        ))
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    for state in ["I", "T", "E", "stall"] {
        let rollbacks_before = rollback_count(&mut observer).await;
        let proxy = PgWireProxy::start(&db.database_url, Duration::ZERO).await;
        let pool = super::pool_return::with_return_cleanup(
            PgPoolOptions::new()
                .max_connections(1)
                .test_before_acquire(true)
                .acquire_timeout(Duration::from_secs(1)),
            Duration::from_millis(300),
        )
        .connect_lazy_with(proxy.connect_options());
        let mut connection = pool.acquire().await.unwrap();
        let before: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *connection)
            .await
            .unwrap();
        match state {
            "T" | "E" => {
                sqlx::raw_sql("BEGIN")
                    .execute(&mut *connection)
                    .await
                    .unwrap();
                if state == "E" {
                    let error = sqlx::query("SELECT 1/0")
                        .execute(&mut *connection)
                        .await
                        .unwrap_err();
                    assert_eq!(
                        error.as_database_error().and_then(|e| e.code()).as_deref(),
                        Some("22012")
                    );
                    connection.ping().await.unwrap();
                }
            }
            "stall" => proxy.stall("pool return state"),
            _ => {}
        }
        writer.0.lock().unwrap().clear();
        drop(connection);
        if state == "stall" {
            proxy
                .wait_held(tokio::time::Instant::now() + Duration::from_secs(1))
                .await;
        }
        let replacement = pool.acquire().await;
        eprintln!(
            "state={state}; acquire_error={:?}",
            replacement.as_ref().err()
        );
        if replacement.is_err() {
            proxy.release();
        }
        let mut connection =
            replacement.expect("return cleanup must finish or discard without releasing the stall");
        let after: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *connection)
            .await
            .unwrap();
        let logs = String::from_utf8(writer.0.lock().unwrap().clone()).unwrap();
        eprintln!("state={state}; before_pid={before}; after_pid={after}; logs={logs}");
        if matches!(state, "I" | "T") {
            assert_eq!(before, after, "{state}: healthy connection is reused");
        } else {
            assert_ne!(before, after, "{state}: unsafe connection is discarded");
        }
        match state {
            "I" => {
                assert!(!logs.contains("WARN"), "idle return must be quiet: {logs}");
                sqlx::raw_sql("SELECT pg_stat_force_next_flush()")
                    .execute(&mut *connection)
                    .await
                    .unwrap();
                connection.ping().await.unwrap();
                let rollbacks = rollback_count(&mut observer).await - rollbacks_before;
                eprintln!("idle_return_xact_rollback_delta={rollbacks}");
                assert_eq!(rollbacks, 0, "idle return must not roll back a transaction");
            }
            "T" => {
                assert_eq!(
                    logs.matches("open transaction; rolled back").count(),
                    1,
                    "{logs}"
                );
                sqlx::query("INSERT INTO pool_return_markers VALUES ('after-return')")
                    .execute(&mut *connection)
                    .await
                    .unwrap();
                assert_eq!(
                    marker_count(&mut observer).await,
                    1,
                    "T: write is autocommitted"
                );
            }
            "E" => {
                sqlx::query("SELECT 1")
                    .execute(&mut *connection)
                    .await
                    .unwrap();
                assert_eq!(
                    logs.matches("discarding returned connection").count(),
                    1,
                    "{logs}"
                );
                assert!(logs.contains("25P02"), "discard includes SQLSTATE: {logs}");
            }
            "stall" => assert_eq!(
                logs.matches("discarding returned connection").count(),
                1,
                "{logs}"
            ),
            _ => unreachable!(),
        }
        drop(connection);
        proxy.release();
        pool.close().await;
    }
    observer.close().await.unwrap();
    db.drop().await;
}

async fn lock_migrations_table(db: &TestPostgresDb) -> PgConnection {
    let mut holder = PgConnection::connect(&db.database_url).await.unwrap();
    sqlx::raw_sql("BEGIN; LOCK TABLE _sqlx_migrations IN ACCESS EXCLUSIVE MODE")
        .execute(&mut holder)
        .await
        .unwrap();
    holder
}

#[tokio::test(flavor = "current_thread")]
async fn migrate_fails_with_lock_timeout_behind_exclusive_table_lock_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let holder = lock_migrations_table(&db).await;
    let error = crate::test_support::wait::await_within(
        migrate(&pool),
        crate::test_support::wait::WAIT_CAP,
    )
    .await
    .expect_err("migrate must give up behind a held table lock");
    assert!(error.starts_with("run postgres migrations: "), "{error}");
    assert!(error.contains("lock timeout"), "{error}");
    let lock_timeout: String = sqlx::query_scalar("SHOW lock_timeout")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        lock_timeout, "0",
        "migration session settings leaked into the pool"
    );
    holder.close().await.unwrap();
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn migration_status_fails_with_lock_timeout_behind_exclusive_table_lock_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let holder = lock_migrations_table(&db).await;
    let error =
        crate::test_support::wait::await_within(migration_status(&pool), Duration::from_secs(15))
            .await
            .expect_err("migration status must give up behind a held table lock");
    assert!(error.starts_with("query _sqlx_migrations: "), "{error}");
    assert!(error.contains("lock timeout"), "{error}");
    holder.close().await.unwrap();
    pool.close().await;
    db.drop().await;
}

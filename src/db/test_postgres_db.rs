use crate::db::postgres::{self, PostgresTestLifecycleGuard};
use sqlx::PgPool;

pub async fn relation_scans<const N: usize>(pool: &PgPool, tables: [&str; N]) -> [i64; N] {
    let mut conn = pool.acquire().await.unwrap();
    sqlx::query("SELECT pg_stat_force_next_flush()")
        .execute(&mut *conn)
        .await
        .unwrap();
    let mut result = [0; N];
    for (count, table) in result.iter_mut().zip(tables) {
        *count = sqlx::query_scalar("SELECT COALESCE(seq_scan, 0) + COALESCE(idx_scan, 0) FROM pg_stat_user_tables WHERE schemaname = 'public' AND relname = $1")
            .bind(table)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
    }
    result
}

pub struct TestPostgresDb {
    _lock: Option<PostgresTestLifecycleGuard>,
    admin_url: String,
    database_name: String,
    pub database_url: String,
    cleanup_armed: bool,
}

impl TestPostgresDb {
    pub async fn create() -> Self {
        let mut db = Self::on_shared_base();
        postgres::create_migrated_test_database(
            &db.admin_url,
            &db.database_name,
            "db::auto_queue tests",
        )
        .await
        .expect("create postgres auto_queue test db");
        db.cleanup_armed = true;
        db
    }

    pub async fn create_empty() -> Self {
        let mut db = Self::on_shared_base();
        postgres::create_test_database(&db.admin_url, &db.database_name, "db::auto_queue tests")
            .await
            .expect("create postgres auto_queue test db");
        db.cleanup_armed = true;
        db
    }

    fn on_shared_base() -> Self {
        let lock = crate::db::postgres::lock_test_lifecycle();
        let base = crate::db::postgres::postgres_test_database_url_base()
            .expect("POSTGRES_TEST_DATABASE_URL_BASE required for shared PG tests"); // agentdesk-audit: allow-unwrap — test-only fixture constructor requires an explicitly configured shared base
        let admin_db = std::env::var("POSTGRES_TEST_ADMIN_DB")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "postgres".to_string());
        Self::uncreated(&base, format!("{base}/{admin_db}"), Some(lock))
    }

    fn uncreated(base: &str, admin_url: String, lock: Option<PostgresTestLifecycleGuard>) -> Self {
        let database_name = format!("agentdesk_db_auto_queue_{}", uuid::Uuid::new_v4().simple());
        let database_url = format!("{base}/{database_name}");
        Self {
            _lock: lock,
            admin_url,
            database_name,
            database_url,
            cleanup_armed: false,
        }
    }

    pub async fn with_clone_for_child<T>(&self, run: impl FnOnce(&str) -> T) -> T {
        let (base, _) = self.database_url.rsplit_once('/').unwrap();
        let mut db = Self::uncreated(base, self.admin_url.clone(), None);
        postgres::clone_test_database(
            &db.admin_url,
            &db.database_name,
            &self.database_name,
            "boot session hosts",
        )
        .await
        .expect("clone migrated boot session hosts database");
        db.cleanup_armed = true;
        let output = run(&db.database_name);
        db.drop().await;
        output
    }

    pub async fn connect_and_migrate(&self) -> PgPool {
        let pool = crate::db::postgres::connect_test_pool_with_max_connections(
            &self.database_url,
            "db::auto_queue tests",
            4,
        )
        .await
        .expect("connect postgres auto_queue test db");
        crate::db::postgres::migrate(&pool)
            .await
            .expect("migrate postgres auto_queue test db");
        pool
    }

    pub async fn connect_and_migrate_with_max_connections(&self, max_connections: u32) -> PgPool {
        crate::db::postgres::connect_test_pool_with_max_connections_and_migrate(
            &self.database_url,
            "db::auto_queue tests",
            max_connections,
        )
        .await
        .expect("connect + migrate postgres auto_queue test db")
    }

    pub async fn assert_disconnected(&self) {
        let admin = postgres::connect_test_pool(&self.admin_url, "fixture session census")
            .await
            .expect("connect to fixture admin database");
        let result = crate::test_support::wait::poll_within(
            async || {
                let sessions: Vec<String> = sqlx::query_scalar(
                    "SELECT format('application_name=%L state=%L query=%L',
                            application_name, state, left(query, 80))
                     FROM pg_stat_activity WHERE datname = $1",
                )
                .bind(&self.database_name)
                .fetch_all(&admin)
                .await
                .expect("list remaining fixture sessions");
                if sessions.is_empty() {
                    Ok(())
                } else {
                    Err(format!("{} remaining: {sessions:?}", sessions.len()))
                }
            },
            std::time::Duration::from_secs(5),
            "open sessions before fixture DROP",
        )
        .await;
        admin.close().await;
        result.unwrap_or_else(|error| panic!("{error}"));
    }

    pub async fn drop(mut self) {
        let drop_result = crate::db::postgres::drop_test_database(
            &self.admin_url,
            &self.database_name,
            "db::auto_queue tests",
        )
        .await;
        if drop_result.is_ok() {
            self.cleanup_armed = false;
        }
        drop_result.expect("drop postgres auto_queue test db");
    }
}

impl Drop for TestPostgresDb {
    fn drop(&mut self) {
        if !self.cleanup_armed {
            return;
        }
        cleanup_test_postgres_db_from_drop(self.admin_url.clone(), self.database_name.clone());
    }
}

fn cleanup_test_postgres_db_from_drop(admin_url: String, database_name: String) {
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let thread_database_name = database_name.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("db::auto_queue tests cleanup {database_name}"))
        .spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())
                .and_then(|runtime| {
                    runtime.block_on(crate::db::postgres::drop_test_database(
                        &admin_url,
                        &thread_database_name,
                        "db::auto_queue tests",
                    ))
                });
            let _ = done_tx.send(result);
        });
    let outcome = spawned.map_err(|error| error.to_string()).and_then(|_| {
        done_rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .map_err(|error| format!("cleanup did not report: {error}"))?
    });
    if let Err(error) = outcome {
        eprintln!("db::auto_queue tests cleanup failed for {database_name}: {error}");
    }
}

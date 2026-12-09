use crate::db::postgres::{self, PostgresTestLifecycleGuard};
use sqlx::PgPool;

pub struct TestPostgresDb {
    _lock: Option<PostgresTestLifecycleGuard>,
    admin_url: String,
    database_name: String,
    pub database_url: String,
    cleanup_armed: bool,
}

impl TestPostgresDb {
    pub async fn create() -> Self {
        let lock = crate::db::postgres::lock_test_lifecycle();
        let base = crate::db::postgres::postgres_test_database_url_base()
            .expect("POSTGRES_TEST_DATABASE_URL_BASE required for db::auto_queue tests"); // agentdesk-audit: allow-unwrap — test-only fixture constructor requires an explicitly configured shared base
        let admin_db = std::env::var("POSTGRES_TEST_ADMIN_DB")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "postgres".to_string());
        let mut db = Self::uncreated(&base, format!("{base}/{admin_db}"), Some(lock));
        postgres::create_test_database(&db.admin_url, &db.database_name, "db::auto_queue tests")
            .await
            .expect("create postgres auto_queue test db");
        db.cleanup_armed = true;
        db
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

    /// Runs a child on an isolated copy after the template pool has closed.
    pub async fn with_clone_for_child<T>(&self, run: impl FnOnce(&str) -> T) -> T {
        let (base, _) = self.database_url.rsplit_once('/').unwrap();
        // The template holds the lifecycle lock until the child and its clone are gone.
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
        // Slot allocation holds a dedicated advisory-lock connection while it
        // probes and updates through the pool. The global PG test default is a
        // single connection to limit CI pressure, but these serialized tests
        // need a small local pool to avoid self-deadlocking on that lock holder.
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

    // #2048 F3: allocate_slot_for_group_agent_pg acquires a dedicated advisory-lock
    // connection *and* runs its inner allocation against the same pool. Tests that
    // exercise that path (especially while a separate connection holds an
    // auto_queue_slots row lock) need at least two concurrent connections, so the
    // default lean test pool deadlocks. This helper keeps the lean default for
    // other tests and only widens capacity for the dispatch-terminal-sync suite.
    pub async fn connect_and_migrate_with_max_connections(&self, max_connections: u32) -> PgPool {
        crate::db::postgres::connect_test_pool_with_max_connections_and_migrate(
            &self.database_url,
            "db::auto_queue tests",
            max_connections,
        )
        .await
        .expect("connect + migrate postgres auto_queue test db")
    }

    pub async fn emulate_pre_0100_deploy_gate_rows(pool: &PgPool) {
        sqlx::query(
            "ALTER TABLE auto_queue_entries
             DROP CONSTRAINT auto_queue_entries_deploy_gate_unavailable_check",
        )
        .execute(pool)
        .await
        .expect("remove 0100 constraint for pre-migration legacy fixture");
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
    let cleanup_database_name = database_name.clone();
    let thread_name = format!("db::auto_queue tests cleanup {cleanup_database_name}");
    let spawn_result = std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    eprintln!(
                        "db::auto_queue tests cleanup runtime failed for {database_name}: {error}"
                    );
                    return;
                }
            };
            if let Err(error) = runtime.block_on(crate::db::postgres::drop_test_database(
                &admin_url,
                &database_name,
                "db::auto_queue tests",
            )) {
                eprintln!("db::auto_queue tests cleanup failed for {database_name}: {error}");
            }
        });

    match spawn_result {
        Ok(handle) => {
            if handle.join().is_err() {
                eprintln!(
                    "db::auto_queue tests cleanup thread panicked for {cleanup_database_name}"
                );
            }
        }
        Err(error) => {
            eprintln!(
                "db::auto_queue tests cleanup thread spawn failed for {cleanup_database_name}: {error}"
            );
        }
    }
}

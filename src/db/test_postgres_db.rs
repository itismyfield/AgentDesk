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
            .expect("POSTGRES_TEST_DATABASE_URL_BASE required for shared PG tests"); // agentdesk-audit: allow-unwrap — test-only fixture constructor requires an explicitly configured shared base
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

#[cfg(test)]
pub(crate) async fn commit_blocking_writer(
    pool: &PgPool,
    writer: &mut sqlx::PgConnection,
    apply: impl AsyncFnOnce(&mut sqlx::PgConnection) -> Result<(), String>,
) {
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};

    let mut migration = pool.acquire().await.expect("migration connection").detach();
    let writer_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *writer)
        .await
        .expect("writer PID");
    let migration_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut migration)
        .await
        .expect("migration PID");
    let context = format!("auto_queue_entries lock migration={migration_pid} writer={writer_pid}");
    let waiting = poll_within(
        async || {
            let (locks, blockers): (Vec<String>, Vec<i32>) = sqlx::query_as(
                "SELECT ARRAY(SELECT mode FROM pg_locks
                WHERE pid=$1 AND locktype='relation' AND NOT granted
                  AND database=(SELECT oid FROM pg_database WHERE datname=current_database())
                  AND relation='auto_queue_entries'::regclass),
                pg_blocking_pids($1)",
            )
            .bind(migration_pid)
            .fetch_one(pool)
            .await
            .map_err(|error| error.to_string())?;
            if !locks.is_empty() && blockers.contains(&writer_pid) {
                Ok(())
            } else {
                Err(format!("waiting locks={locks:?} blockers={blockers:?}"))
            }
        },
        WAIT_CAP,
        &context,
    );
    let migration_result = apply(&mut migration);
    tokio::pin!(migration_result);
    tokio::select! {
        result = &mut migration_result => panic!("{context} completed before writer commit: {result:?}"),
        observed = waiting => observed.expect("migration must wait for writer"),
    }
    await_within(sqlx::query("COMMIT").execute(writer), WAIT_CAP)
        .await
        .expect("commit safe legacy writer");
    await_within(migration_result, WAIT_CAP)
        .await
        .expect("apply constraint after writer commit");
}

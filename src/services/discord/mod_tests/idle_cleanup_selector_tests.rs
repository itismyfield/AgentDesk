use super::mark_session_disconnected_for_idle_cleanup;

struct TestPostgresDb {
    _lifecycle: crate::db::postgres::PostgresTestLifecycleGuard,
    admin_url: String,
    database_name: String,
    database_url: String,
}

impl TestPostgresDb {
    async fn create() -> Self {
        let lifecycle = crate::db::postgres::lock_test_lifecycle();
        let base = crate::db::postgres::postgres_test_database_url_base()
            .expect("POSTGRES_TEST_DATABASE_URL_BASE required for idle selector tests"); // agentdesk-audit: allow-unwrap — test-only fixture constructor requires an explicitly configured shared base
        let admin_db = std::env::var("POSTGRES_TEST_ADMIN_DB")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "postgres".to_string());
        let admin_url = format!("{base}/{admin_db}");
        let database_name = format!("agentdesk_idle_selector_{}", uuid::Uuid::new_v4().simple());
        let database_url = format!("{base}/{database_name}");
        crate::db::postgres::create_test_database(
            &admin_url,
            &database_name,
            "idle selector tests",
        )
        .await
        .expect("create idle selector postgres test db");

        Self {
            _lifecycle: lifecycle,
            admin_url,
            database_name,
            database_url,
        }
    }

    async fn connect_and_migrate(&self) -> sqlx::PgPool {
        crate::db::postgres::connect_test_pool_and_migrate(
            &self.database_url,
            "idle selector tests",
        )
        .await
        .expect("apply idle selector postgres migrations")
    }

    async fn drop(self) {
        crate::db::postgres::drop_test_database(
            &self.admin_url,
            &self.database_name,
            "idle selector tests",
        )
        .await
        .expect("drop idle selector postgres test db");
    }
}

#[tokio::test]
async fn idle_cleanup_preserves_provider_selector_columns_pg() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let session_key = "host:idle-selector-preserve";

    sqlx::query(
        "INSERT INTO sessions
             (session_key, status, active_dispatch_id, claude_session_id,
              raw_provider_session_id, created_at)
             VALUES ($1, 'idle', 'dispatch-1841', 'claude-selector-1841',
                     'raw-selector-1841', NOW())",
    )
    .bind(session_key)
    .execute(&pool)
    .await
    .unwrap();

    assert!(mark_session_disconnected_for_idle_cleanup(Some(&pool), session_key).await);

    let row = sqlx::query_as::<_, (String, Option<String>, Option<String>, Option<String>)>(
        "SELECT status, active_dispatch_id, claude_session_id, raw_provider_session_id
             FROM sessions
             WHERE session_key = $1",
    )
    .bind(session_key)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, "disconnected");
    assert_eq!(row.1, None);
    assert_eq!(row.2.as_deref(), Some("claude-selector-1841"));
    assert_eq!(row.3.as_deref(), Some("raw-selector-1841"));

    sqlx::query(
        "UPDATE sessions SET status = 'idle', hosted_execution = jsonb_build_object('schema', 999) WHERE session_key = $1",
    )
    .bind(session_key)
    .execute(&pool)
    .await
    .unwrap();
    assert!(!mark_session_disconnected_for_idle_cleanup(Some(&pool), session_key).await);
    let preserved: (String, String) = sqlx::query_as(
        "SELECT status, raw_provider_session_id FROM sessions WHERE session_key = $1",
    )
    .bind(session_key)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        preserved,
        ("idle".to_owned(), "raw-selector-1841".to_owned())
    );

    pool.close().await;
    pg_db.drop().await;
}

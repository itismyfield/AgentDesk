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
        crate::db::postgres::create_migrated_test_database(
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
             (session_key, status, claude_session_id,
              raw_provider_session_id, created_at)
             VALUES ($1, 'idle', 'claude-selector-1841',
                     'raw-selector-1841', NOW())",
    )
    .bind(session_key)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        r#"INSERT INTO sessions(session_key, status, hosted_execution, last_heartbeat, active_turn_nonce, channel_id) VALUES
           ('old', 'idle', '{"state":"retired"}', NOW() - INTERVAL '25 hours', 'finished', NULL),
           ('recent', 'idle', '{"state":"retired"}', NOW(), NULL, NULL),
           ('bound', 'idle', '{"state":"bound"}', NULL, NULL, NULL),
           ('unknown', 'idle', '{"schema":999}', NULL, NULL, NULL),
           ('busy', 'turn_active', NULL, NULL, 'running', NULL),
           ('queued', 'idle', NULL, NULL, NULL, '42'),
           ('active', 'turn_active', NULL, NULL, NULL, NULL)"#,
    ).execute(&pool).await.unwrap();
    crate::db::replay_disposition::tests::legacy_on(&pool, "42", "claude", "19", "pending")
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../../../../migrations/postgres/20261227010000_disconnect_ended_idle_sessions.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();

    let row = sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
        "SELECT status, claude_session_id, raw_provider_session_id
             FROM sessions
             WHERE session_key = $1",
    )
    .bind(session_key)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, "disconnected");
    assert_eq!(row.1.as_deref(), Some("claude-selector-1841"));
    assert_eq!(row.2.as_deref(), Some("raw-selector-1841"));

    let query = "SELECT session_key FROM sessions WHERE status=$1 ORDER BY session_key";
    let keys = async |status: &str| {
        let rows = sqlx::query_scalar::<_, String>(query).bind(status);
        rows.fetch_all(&pool).await.unwrap()
    };
    let idle = ["bound", "queued", "recent", "unknown"];
    assert_eq!(keys("idle").await, idle);
    assert_eq!(keys("turn_active").await, ["active", "busy"]);
    assert_eq!(keys("disconnected").await, [session_key, "old"]);

    pool.close().await;
    pg_db.drop().await;
}

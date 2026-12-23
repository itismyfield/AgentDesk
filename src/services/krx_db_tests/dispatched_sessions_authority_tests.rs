use crate::db::dispatched_sessions::selector_cleanup_tests::{
    TestPostgresDb, seed_session_with_selectors, session_state,
};
use crate::db::dispatched_sessions::termination::disconnect_session_pg;

#[tokio::test]
async fn disconnect_session_and_prepare_retry_pg_preserves_provider_selectors() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let session_key = "host:selector-force-kill";

    seed_session_with_selectors(&pool, session_key, "idle", Some("dispatch-1841")).await;

    disconnect_session_pg(&pool, session_key).await.unwrap(); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] mod selector_cleanup_tests
    let (status, active, claude, raw) = session_state(&pool, session_key).await;
    assert_eq!(status, "disconnected");
    assert_eq!(active, None);
    assert_eq!(claude.as_deref(), Some("claude-selector-1841"));
    assert_eq!(raw.as_deref(), Some("raw-selector-1841"));

    pool.close().await;
    pg_db.drop().await;
}

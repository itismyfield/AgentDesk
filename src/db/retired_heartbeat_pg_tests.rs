use crate::db::dispatched_session_canonical_identity::upsert_hook_session_with_identity_pg;
use crate::db::dispatched_sessions::HookSessionUpsert;
use crate::db::test_postgres_db::TestPostgresDb;
use sqlx::{PgPool, Row};

async fn setup() -> (TestPostgresDb, PgPool) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(6).await;
    (db, pool)
}

async fn seed_parent(pool: &PgPool, key: &str, status: &str) {
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, active_turn_nonce)
         VALUES ($1, 'claude', $2, 'ordering-turn')",
    )
    .bind(key)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

fn heartbeat_params(key: &str) -> HookSessionUpsert<'_> {
    HookSessionUpsert {
        session_key: key,
        instance_id: None,
        agent_id: None,
        provider: "claude",
        status: "turn_active",
        session_info: None,
        model: None,
        tokens: None,
        cwd: None,
        thread_channel_id: None,
        channel_id: None,
        claude_session_id: None,
        raw_provider_session_id: None,
        turn_start_nonce: None,
        dispatched_origin: false,
    }
}

async fn parent_status(pool: &PgPool, key: &str) -> String {
    let row = sqlx::query("SELECT status FROM sessions WHERE session_key = $1")
        .bind(key)
        .fetch_one(pool)
        .await
        .unwrap();
    row.get("status")
}

#[tokio::test(flavor = "current_thread")]
async fn a_late_heartbeat_never_reopens_a_retired_inactive_row_pg() {
    let (db, pool) = setup().await;
    for (state, status, after) in [
        (Some("retired"), "disconnected", "disconnected"),
        (Some("retired"), "idle", "idle"),
        (Some("retired"), "awaiting_bg", "awaiting_bg"),
        (Some("retired"), "awaiting_user", "awaiting_user"),
        (Some("retired"), "turn_active", "turn_active"),
        (Some("pending"), "idle", "turn_active"),
        (None, "idle", "turn_active"),
    ] {
        let key = format!("claude/tool-{}-{status}", state.unwrap_or("legacy"));
        seed_parent(&pool, &key, status).await;
        let raw = state.map(|state| serde_json::json!({ "state": state }));
        let set = sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE session_key = $1");
        set.bind(&key).bind(raw).execute(&pool).await.unwrap();
        upsert_hook_session_with_identity_pg(&pool, heartbeat_params(&key), None)
            .await
            .unwrap();
        assert_eq!(parent_status(&pool, &key).await, after, "{key}");
    }
    db.drop().await;
}

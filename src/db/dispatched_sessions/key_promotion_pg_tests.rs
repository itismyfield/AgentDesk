use super::*;
use crate::db::test_postgres_db::TestPostgresDb;

const CHANNEL: &str = "81190201";
const TOKEN: &str = "discord_0123456789abcdef";

fn identity() -> CanonicalSessionIdentity<'static> {
    CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: TOKEN,
        channel_id: CHANNEL,
    }
}
fn params<'a>(key: &'a str, nonce: &'a str) -> HookSessionUpsert<'a> {
    HookSessionUpsert {
        session_key: key,
        instance_id: Some("test-node"),
        agent_id: None,
        provider: "claude",
        status: "idle",
        session_info: None,
        model: None,
        tokens: None,
        cwd: None,
        thread_channel_id: None,
        channel_id: Some(CHANNEL),
        claude_session_id: None,
        raw_provider_session_id: None,
        turn_start_nonce: Some(nonce),
        dispatched_origin: false,
    }
}
fn key(name: &str) -> String {
    format!("claude/{TOKEN}/host:{name}")
}

#[tokio::test]
async fn session_webhook_alias_release_requires_the_slot_owner_pg() {
    let (db, pool, old, new) = aliased_session().await;
    let mut owner = params(&new, "new");
    owner.status = "turn_active";
    upsert_hook_session_with_identity_pg(&pool, owner, Some(identity()))
        .await
        .unwrap();
    let before = state(&pool).await;

    let release = |nonce| HookSessionUpsert {
        status: "disconnected",
        ..params(&old, nonce)
    };
    let err = upsert_hook_session_with_identity_pg(&pool, release("old"), Some(identity()))
        .await
        .unwrap_err();
    assert_eq!(
        err.conflict_kind(),
        Some(SessionIdentityConflictKind::OwnershipMismatch)
    );
    assert_eq!(state(&pool).await, before);

    upsert_hook_session_with_identity_pg(&pool, release("new"), Some(identity()))
        .await
        .unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM sessions WHERE session_key = $1")
        .bind(&new)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "disconnected");
    pool.close().await;
    db.drop().await;
}

async fn aliased_session() -> (TestPostgresDb, PgPool, String, String) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (old, new) = (key("AgentDesk-claude-adk-cc"), key("adk-cc"));
    let mut fresh = params(&new, "new");
    fresh.status = "turn_active";
    upsert_hook_session_with_identity_pg(&pool, fresh, Some(identity()))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO session_key_aliases(session_key, session_id)
         SELECT $1, id FROM sessions WHERE session_key = $2",
    )
    .bind(&old)
    .bind(&new)
    .execute(&pool)
    .await
    .unwrap();
    (db, pool, old, new)
}

async fn state(pool: &PgPool) -> serde_json::Value {
    sqlx::query_scalar("SELECT jsonb_build_object('rows', (SELECT jsonb_agg(to_jsonb(s) ORDER BY id) FROM sessions s), 'aliases', (SELECT jsonb_agg(to_jsonb(a) ORDER BY session_key) FROM session_key_aliases a))")
        .fetch_one(pool).await.unwrap()
}

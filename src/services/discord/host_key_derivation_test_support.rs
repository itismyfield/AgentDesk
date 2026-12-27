use serde_json::Value;
use sqlx::PgPool;

use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
};
use crate::db::dispatched_sessions::HookSessionUpsert;

pub async fn seed_row(
    pool: &PgPool,
    provider: &str,
    hash: Option<&str>,
    key: &str,
    channel_id: u64,
    raw: Option<Value>,
) {
    let channel = channel_id.to_string();
    let Some(hash) = hash else {
        sqlx::query("INSERT INTO sessions (session_key, provider, instance_id, channel_id, status, hosted_execution)
                     VALUES ($1, $2, 'test-node', $3, 'idle', $4)")
            .bind(key).bind(provider).bind(channel).bind(raw).execute(pool).await.unwrap();
        return;
    };
    let params = HookSessionUpsert {
        session_key: key,
        instance_id: Some("test-node"),
        agent_id: None,
        provider,
        status: "idle",
        session_info: None,
        model: None,
        tokens: None,
        cwd: None,
        thread_channel_id: None,
        channel_id: Some(&channel),
        claude_session_id: None,
        raw_provider_session_id: None,
        turn_start_nonce: None,
        dispatched_origin: false,
    };
    let identity = Some(CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: hash,
        channel_id: &channel,
    });
    upsert_hook_session_with_identity_pg(pool, params, identity)
        .await
        .unwrap();
    sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE session_key = $1")
        .bind(key)
        .bind(raw)
        .execute(pool)
        .await
        .unwrap();
}

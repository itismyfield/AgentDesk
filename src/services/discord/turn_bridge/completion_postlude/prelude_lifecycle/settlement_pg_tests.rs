use super::tests::fixture;
use super::*;
use crate::services::discord::turn_bridge::recovery_text;

#[tokio::test]
async fn production_started_at_receipt_settles_borrowed_wip_pg() {
    let (root, mut state) = fixture("exact provider prompt");
    let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "production_receipt",
        "production timestamp prelude settlement",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let provider = ProviderKind::Claude;
    recovery_text::store_turn_end_wip_warning(Some(&pool), &provider, state.channel_id, "borrowed")
        .unwrap();
    let mut context = RetryPromptContext::decode(state.followup_reply_context.as_deref()).unwrap();
    context.selected.wip = Some("borrowed".into());
    state.followup_reply_context = context.encode();
    let record = serde_json::json!({"type":"user", "timestamp":chrono::Utc::now().to_rfc3339(), "message":{"content":"exact provider prompt"}});
    std::fs::write(state.output_path.as_ref().unwrap(), format!("{record}\n")).unwrap();
    assert_eq!(
        input_receipt(&state),
        Ok(true),
        "PRODUCTION_STARTED_AT_RECEIPT"
    );
    assert!(
        settle(Some(&pool), &provider, &state, "confirmed-turn").await,
        "PRODUCTION_STARTED_AT_RECEIPT"
    );
    assert_eq!(
        peek(&pool, &provider, state.channel_id).await,
        None,
        "PRODUCTION_STARTED_AT_RECEIPT"
    );
    recovery_text::store_turn_end_wip_warning(Some(&pool), &provider, state.channel_id, "newer")
        .unwrap();
    assert!(settle(Some(&pool), &provider, &state, "confirmed-turn").await);
    assert_eq!(
        peek(&pool, &provider, state.channel_id).await.as_deref(),
        Some("newer"),
        "COMPARE_DELETE_PRESERVES_NEWER_STASH"
    );
    pool.close().await;
    db.drop().await;
}

async fn peek(pool: &sqlx::PgPool, provider: &ProviderKind, channel: u64) -> Option<String> {
    sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
        .bind(format!(
            "turn_end_wip_warning:{}:{channel}",
            provider.as_str()
        ))
        .fetch_optional(pool)
        .await
        .unwrap()
}

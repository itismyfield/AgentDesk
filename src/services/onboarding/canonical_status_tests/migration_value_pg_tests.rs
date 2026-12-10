use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::onboarding::{
    ChannelResolutionKind, CompleteBody, ResolvedChannelMapping, persist_onboarding_pg,
};

/// Runs the onboarding agent write on a fully migrated schema, so the status
/// under test is the value the write path binds, checked by the live CHECK.
#[tokio::test(flavor = "current_thread")]
async fn onboarding_status_is_accepted_by_migrated_constraint_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let body: CompleteBody = serde_json::from_value(serde_json::json!({
        "token": "onboarding-token", "guild_id": "guild-1", "channels": []
    }))
    .expect("onboarding body");
    let mapping = ResolvedChannelMapping {
        channel_id: "channel-1".to_string(),
        channel_name: "dev".to_string(),
        requested_channel_name: "dev".to_string(),
        role_id: "onboarded-agent".to_string(),
        description: None,
        system_prompt: None,
        created: false,
        resolution: ChannelResolutionKind::ProvidedId,
    };

    persist_onboarding_pg(&pool, &body, "codex", &[mapping])
        .await
        .expect("the onboarding agent write must satisfy agents_status_known_check");
    let stored: String =
        sqlx::query_scalar("SELECT status FROM agents WHERE id = 'onboarded-agent'")
            .fetch_one(&pool)
            .await
            .expect("read the onboarded agent");
    assert_eq!(
        stored, "idle",
        "new onboarding agents start in canonical idle"
    );

    let rejected =
        sqlx::query("UPDATE agents SET status = 'archived' WHERE id = 'onboarded-agent'")
            .execute(&pool)
            .await
            .expect_err("the migrated CHECK must still narrow agents.status");
    assert_eq!(
        rejected.as_database_error().and_then(|db| db.constraint()),
        Some("agents_status_known_check")
    );

    pool.close().await;
    fixture.drop().await;
}

/// Bot tokens stay out of kv_meta: completion clears legacy plaintext rows, and the
/// saved command token is the one completion wrote, ahead of an older credential file.
#[tokio::test(flavor = "current_thread")]
async fn onboarding_bot_tokens_never_rest_in_kv_meta_pg() {
    let root = tempfile::tempdir().expect("runtime root");
    let _root_guard = crate::config::set_agentdesk_root_for_test(root.path());
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let token_keys = [
        "onboarding_bot_token",
        "onboarding_announce_token",
        "onboarding_notify_token",
        "onboarding_command_token_2",
    ];
    for key in token_keys {
        sqlx::query("INSERT INTO kv_meta (key, value) VALUES ($1, 'legacy-plaintext')")
            .bind(key)
            .execute(&pool)
            .await
            .expect("seed a legacy plaintext token row");
    }
    let body: CompleteBody = serde_json::from_value(serde_json::json!({
        "token": "command-token", "guild_id": "guild-1", "channels": [],
        "announce_token": "announce-token", "notify_token": "notify-token",
        "command_token_2": "command-token-2"
    }))
    .expect("onboarding body");

    persist_onboarding_pg(&pool, &body, "codex", &[])
        .await
        .expect("persist onboarding");
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM kv_meta WHERE key = ANY($1)")
        .bind(&token_keys[..])
        .fetch_one(&pool)
        .await
        .expect("count token rows");
    assert_eq!(remaining, 0, "kv_meta must hold no onboarding bot token");

    super::super::write_credential_token(root.path(), "command", Some("file-command-token"))
        .expect("write command credential");
    assert_eq!(
        super::super::channel::saved_onboarding_bot_token().as_deref(),
        Some("file-command-token")
    );
    super::super::write_agentdesk_discord_config(
        root.path(),
        "guild-1",
        "rotated-command-token",
        "codex",
        None,
        None,
        None,
    )
    .expect("write completion discord config");
    assert_eq!(
        super::super::channel::saved_onboarding_bot_token().as_deref(),
        Some("rotated-command-token"),
        "a re-onboarded command token must win over the older credential file"
    );

    pool.close().await;
    fixture.drop().await;
}

/// #8466: completion still records agents, channels and the complete flag, but it no
/// longer creates a template department row or assigns new agents to one.
#[tokio::test(flavor = "current_thread")]
async fn onboarding_completion_skips_department_writes_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let departments_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM departments")
        .fetch_one(&pool)
        .await
        .expect("count departments before");
    let body: CompleteBody = serde_json::from_value(serde_json::json!({
        "token": "onboarding-token", "guild_id": "guild-1", "channels": [],
        "template": "delivery"
    }))
    .expect("onboarding body");
    let mapping = ResolvedChannelMapping {
        channel_id: "channel-dept".to_string(),
        channel_name: "delivery".to_string(),
        requested_channel_name: "delivery".to_string(),
        role_id: "delivery-agent".to_string(),
        description: None,
        system_prompt: None,
        created: false,
        resolution: ChannelResolutionKind::ProvidedId,
    };

    persist_onboarding_pg(&pool, &body, "codex", &[mapping])
        .await
        .expect("persist onboarding");

    let (channel, department): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT discord_channel_id, department FROM agents WHERE id = 'delivery-agent'",
    )
    .fetch_one(&pool)
    .await
    .expect("read the onboarded agent");
    assert_eq!(channel.as_deref(), Some("channel-dept"));
    assert_eq!(department, None, "onboarding must not assign a department");
    let complete: Option<String> =
        sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = 'onboarding_complete'")
            .fetch_optional(&pool)
            .await
            .expect("read onboarding_complete");
    assert_eq!(complete.as_deref(), Some("true"));
    let departments_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM departments")
        .fetch_one(&pool)
        .await
        .expect("count departments after");
    assert_eq!(
        departments_after, departments_before,
        "onboarding must not create a department row"
    );

    pool.close().await;
    fixture.drop().await;
}

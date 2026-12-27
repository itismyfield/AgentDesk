use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::onboarding::{
    ChannelResolutionKind, CompleteBody, ResolvedChannelMapping, persist_onboarding_pg,
};

#[tokio::test(flavor = "current_thread")]
async fn onboarding_status_is_accepted_by_migrated_constraint_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let body: CompleteBody = serde_json::from_value(serde_json::json!({
        "token": "onboarding-token", "guild_id": "guild-1", "channels": []
    }))
    .expect("onboarding body");
    let mappings = [ResolvedChannelMapping {
        channel_id: "101".to_string(),
        channel_name: "dev".to_string(),
        requested_channel_name: "dev".to_string(),
        role_id: "onboarded-agent".to_string(),
        kind: None,
        description: None,
        system_prompt: None,
        secretary_answers: None,
        created: false,
        resolution: ChannelResolutionKind::ProvidedId,
    }];

    super::super::write_agentdesk_config(root.path(), &body, "codex", &mappings).unwrap();
    persist_onboarding_pg(pool.begin().await.unwrap(), &body, "codex", &mappings)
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

#[tokio::test(flavor = "current_thread")]
async fn onboarding_bot_tokens_never_rest_in_kv_meta_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let token_keys = [
        "onboarding_bot_token",
        "onboarding_command_token",
        "onboarding_announce_token",
        "onboarding_notify_token",
        "onboarding_provider_token_2",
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
        "token": "provider-token", "guild_id": "guild-1", "channels": [],
        "announce_token": "announce-token", "notify_token": "notify-token",
        "provider_token_2": "provider-token-2"
    }))
    .expect("onboarding body");

    persist_onboarding_pg(pool.begin().await.unwrap(), &body, "codex", &[])
        .await
        .expect("persist onboarding");
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM kv_meta WHERE key = ANY($1)")
        .bind(&token_keys[..])
        .fetch_one(&pool)
        .await
        .expect("count token rows");
    assert_eq!(remaining, 0, "kv_meta must hold no onboarding bot token");

    super::super::write_credential_token(root.path(), "provider", Some("file-provider-token"))
        .expect("write provider credential");
    assert_eq!(
        super::super::channel::saved_onboarding_bot_token().as_deref(),
        Some("file-provider-token")
    );
    let rotated = CompleteBody {
        token: "rotated-provider-token".into(),
        ..body.clone()
    };
    super::super::write_agentdesk_config(root.path(), &rotated, "codex", &[])
        .expect("write completion discord config");
    assert_eq!(
        super::super::channel::saved_onboarding_bot_token().as_deref(),
        Some("rotated-provider-token"),
        "a re-onboarded provider token must win over the older credential file"
    );

    pool.close().await;
    fixture.drop().await;
}

#[test]
fn new_onboarding_writes_provider_bot_keys() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let body: CompleteBody = serde_json::from_value(serde_json::json!({
        "token": "first-demo", "guild_id": "guild-1", "channels": [],
        "provider_token_2": "second-demo", "provider_provider_2": "claude"
    }))
    .unwrap();
    super::super::write_agentdesk_config(root.path(), &body, "codex", &[]).unwrap();
    let raw: serde_yaml::Value = serde_yaml::from_slice(
        &std::fs::read(super::super::onboarding_config_path(root.path())).unwrap(),
    )
    .unwrap();
    let bots = &raw["discord"]["bots"];
    assert_eq!(
        raw["discord"]["bots"]["provider"]["provider"].as_str(),
        Some("codex")
    );
    assert_eq!(
        raw["discord"]["bots"]["provider_2"]["provider"].as_str(),
        Some("claude")
    );
    for key in ["command", "command_2"] {
        assert!(bots.get(key).is_none());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn onboarding_completion_skips_department_writes_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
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
    let mappings = [ResolvedChannelMapping {
        channel_id: "202".to_string(),
        channel_name: "delivery".to_string(),
        requested_channel_name: "delivery".to_string(),
        role_id: "delivery-agent".to_string(),
        kind: None,
        description: None,
        system_prompt: None,
        secretary_answers: None,
        created: false,
        resolution: ChannelResolutionKind::ProvidedId,
    }];

    super::super::write_agentdesk_config(root.path(), &body, "codex", &mappings).unwrap();
    persist_onboarding_pg(pool.begin().await.unwrap(), &body, "codex", &mappings)
        .await
        .expect("persist onboarding");

    let status = super::super::status_pg(&pool).await.unwrap();
    assert_eq!(status.agents[0].channel_id.as_deref(), Some("202"));
    let department: Option<String> =
        sqlx::query_scalar("SELECT department FROM agents WHERE id = 'delivery-agent'")
            .fetch_one(&pool)
            .await
            .expect("read the onboarded agent");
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

#[tokio::test(flavor = "current_thread")]
async fn onboarding_moves_secondary_provider_metadata_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    sqlx::query("INSERT INTO kv_meta (key, value, expires_at) VALUES ('onboarding_command_provider_2', 'codex', NULL), ('onboarding_command_token_2', 'legacy-fixture', now() + interval '1 day')")
        .execute(&pool)
        .await
        .unwrap();
    let migration =
        include_str!("../../../../migrations/postgres/0239_onboarding_provider_bot_keys.sql");
    for _ in 0..2 {
        sqlx::query(migration).execute(&pool).await.unwrap();
    }
    let status = serde_json::json!(super::super::status_pg(&pool).await.unwrap());
    assert!(status["bot_tokens"]["provider2"].is_null());
    let preserved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM kv_meta WHERE key = 'onboarding_provider_token_2' AND value = 'legacy-fixture' AND expires_at IS NOT NULL)
           AND NOT EXISTS(SELECT FROM kv_meta WHERE key = 'onboarding_command_token_2')",
    ).fetch_one(&pool).await.unwrap();
    assert!(preserved);
    assert_eq!(status["bot_providers"]["provider2"], "codex");
    assert!(status["bot_providers"].get("command2").is_none());
    let stored: Vec<(String, String)> = sqlx::query_as(
        "SELECT key, value FROM kv_meta WHERE key IN ('onboarding_command_provider_2', 'onboarding_provider_provider_2')",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        vec![(
            "onboarding_provider_provider_2".to_owned(),
            "codex".to_owned()
        )]
    );
    pool.close().await;
    fixture.drop().await;
    drop(root);
}

#[test]
fn onboarding_preserves_old_draft_when_saved_as_provider_bot() {
    let root = tempfile::tempdir().unwrap();
    let draft_path = super::super::onboarding_draft_path(root.path());
    std::fs::create_dir_all(draft_path.parent().unwrap()).unwrap();
    std::fs::write(&draft_path, r#"{"version":1,"step":3,"selected_template":"delivery","command_bots":[{"provider":"claude"},{"provider":"codex"}]}"#).unwrap();
    let draft = super::super::load_onboarding_draft(root.path())
        .unwrap()
        .unwrap()
        .normalize()
        .unwrap();
    super::super::save_onboarding_draft(root.path(), &draft).unwrap();
    let migrated: serde_json::Value =
        serde_json::from_slice(&std::fs::read(draft_path).unwrap()).unwrap();
    assert_eq!(migrated["step"], 3);
    assert_eq!(migrated["selected_template"], "delivery");
    assert!(migrated.get("command_bots").is_none());
    assert_eq!(migrated["provider_bots"][0]["provider"], "claude");
    assert_eq!(migrated["provider_bots"][1]["provider"], "codex");
}

#[tokio::test(flavor = "current_thread")]
async fn onboarding_draft_responses_keep_their_json_bodies() {
    use crate::services::onboarding::{OnboardingDraft, draft_delete, draft_get, draft_put};
    use serde_json::json;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let draft: OnboardingDraft = serde_json::from_value(json!({
        "version": 1, "updated_at_ms": 7, "step": 2,
        "provider_bots": [{"provider": "codex", "token": "fixture"}],
        "provider_statuses": {"codex": {"installed": true}},
        "engine": "hc",
        "agents": [{"id": "coder"}],
        "channel_assignments": [{"agent_id": "coder"}],
    }))
    .unwrap();
    let secret_policy = json!({
        "stores_raw_tokens": false,
        "returns_raw_tokens_in_draft": false,
        "masked_in_status_after_completion": true,
        "cleared_on_complete": true,
        "cleared_on_delete": true,
    });
    let stored = json!({
        "version": 1, "updated_at_ms": 7, "step": 2,
        "provider_bots": [{"provider": "codex", "token": "", "bot_info": null}],
        "command_token": "", "notify_token": "",
        "command_bot_info": null, "notify_bot_info": null,
        "provider_statuses": {},
        "engine": "hc", "selected_template": null,
        "agents": [{"id": "coder", "name": "", "name_en": null, "description": "",
                    "description_en": null, "prompt": "", "custom": false}],
        "custom_name": "", "custom_desc": "", "custom_name_en": "", "custom_desc_en": "",
        "expanded_agent": null, "selected_guild": "",
        "channel_assignments": [{"agent_id": "coder", "agent_name": "", "recommended_name": "",
                                 "channel_id": "", "channel_name": ""}],
        "owner_id": "", "has_existing_setup": false, "confirm_rerun_overwrite": false,
    });
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = crate::app_state::AppState::<()> {
        pg_pool: None,
        config: std::sync::Arc::new(crate::config::Config::default()),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: None,
        cluster_instance_id: None,
    };
    let (_, body) = draft_put(draft)
        .await
        .unwrap_or_else(|_| panic!("draft put"));
    assert_eq!(
        json!(body.0),
        json!({"required":["command_token","agents","selected_guild","channel_assignments"],"ok": true, "available": true, "draft": stored, "secret_policy": secret_policy})
    );
    let (_, body) = draft_get(state.pg_pool_ref())
        .await
        .unwrap_or_else(|_| panic!("draft get"));
    assert_eq!(
        json!(body.0),
        json!({
            "available": true, "completed": false, "draft": stored,
            "setup_mode": "fresh", "resume_state": "draft_available",
            "completion_state": null, "secret_policy": secret_policy,
        })
    );
    let (_, body) = draft_delete()
        .await
        .unwrap_or_else(|_| panic!("draft delete"));
    assert_eq!(
        json!(body.0),
        json!({"ok": true, "available": false, "secret_policy": secret_policy})
    );
}

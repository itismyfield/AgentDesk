use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_scheduled_push_rejects_agent_id_before_foreign_key_insert() {
    let pg_db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "agentdesk_smsg_push_agent_id",
        "scheduled push rejects agent-only foreign key input",
    )
    .await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let body = CreateScheduledMessageBody {
        image_attachment: None,
        content: "push must not persist an unused agent association".to_string(),
        discord_mention_user_ids: None,
        title: None,
        target_channel_id: Some("123456789".to_string()),
        bot: None,
        delivery_kind: Some(db::KIND_PUSH.to_string()),
        agent_id: Some("typo-missing-agent".to_string()),
        agent_instruction: None,
        on_agent_failure: None,
        scheduled_at: (Utc::now() + chrono::Duration::minutes(5)).to_rfc3339(),
        schedule: None,
        timezone: Some("UTC".to_string()),
        expires_at: None,
        source: Some("postgres_test".to_string()),
        created_by: Some("postgres_test".to_string()),
        dedupe_key: None,
        provider_targets: None,
        context_strategy: None,
        on_context_failure: None,
    };

    let err = validate_create(&pool, &body, &[])
        .await
        .expect_err("push agentId must fail as a request error before INSERT");
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        err.to_json_value().get("error").and_then(JsonValue::as_str),
        Some("agentId is only valid for agent delivery")
    );
    let stored_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM scheduled_messages")
        .fetch_one(&pool)
        .await
        .expect("count scheduled definitions after rejected create");
    assert_eq!(stored_count, 0);

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_scheduled_push_patch_distinguishes_values_from_null_clears() {
    let pg_db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "agentdesk_smsg_push_patch_fields",
        "scheduled push patch agent-only field policy",
    )
    .await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let existing = db::insert_scheduled_message_pg(
        &pool,
        &db::NewScheduledMessage {
            image_attachment: None,
            content: "ordinary push patch definition".to_string(),
            discord_mention_user_ids: Vec::new(),
            title: None,
            target_channel_id: Some("123456789".to_string()),
            bot: "notify".to_string(),
            delivery_kind: db::KIND_PUSH.to_string(),
            agent_id: None,
            agent_instruction: None,
            on_agent_failure: "fail".to_string(),
            scheduled_at: Utc::now() + chrono::Duration::minutes(5),
            schedule: None,
            timezone: "UTC".to_string(),
            expires_at: None,
            source: "postgres_test".to_string(),
            created_by: Some("postgres_test".to_string()),
            dedupe_key: None,
            provider_targets: None,
            provider_target_summary: None,
            context_strategy: "fresh".to_string(),
            context_snapshot_id: None,
            on_context_failure: "fail".to_string(),
        },
    )
    .await
    .expect("insert ordinary push definition");

    let metadata_body = json!({"title": "metadata-only update"});
    let metadata_patch = build_patch(
        &pool,
        metadata_body.as_object().expect("metadata patch object"),
        &existing,
        &[],
    )
    .await
    .expect("metadata-only PATCH must not treat stored default fail as explicit input");
    assert_eq!(
        metadata_patch.title,
        Some(Some("metadata-only update".to_string()))
    );

    let clear_body = json!({"agentId": null, "agentInstruction": null});
    let clear_patch = build_patch(
        &pool,
        clear_body.as_object().expect("agent clear patch object"),
        &existing,
        &[],
    )
    .await
    .expect("explicit null clears leave no effective agent-only value");
    assert_eq!(clear_patch.agent_id, Some(None));
    assert_eq!(clear_patch.agent_instruction, Some(None));

    for (body, expected_error) in [
        (
            json!({"agentId": "typo-missing-agent"}),
            "agentId is only valid for agent delivery",
        ),
        (
            json!({"agentInstruction": "unused instruction"}),
            "agentInstruction is only valid for agent delivery",
        ),
        (
            json!({"onAgentFailure": "push_raw"}),
            "onAgentFailure is only valid for agent delivery",
        ),
    ] {
        let err = build_patch(
            &pool,
            body.as_object().expect("invalid push patch object"),
            &existing,
            &[],
        )
        .await
        .expect_err("push PATCH must reject effective agent-only values");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            err.to_json_value().get("error").and_then(JsonValue::as_str),
            Some(expected_error)
        );
    }

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_scheduled_message_explicit_target_still_requires_agent_primary_channel() {
    let pg_db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "agentdesk_smsg_primary_channel",
        "scheduled message agent primary channel validation",
    )
    .await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;

    sqlx::query(
        "INSERT INTO agents (id, name, discord_channel_id)
         VALUES ('scheduled-agent-without-primary', 'Scheduled Agent Without Primary', NULL)",
    )
    .execute(&pool)
    .await
    .expect("seed agent without a primary channel");

    let err = validate_targeting(
        &pool,
        db::KIND_AGENT,
        Some("987654321"),
        Some("scheduled-agent-without-primary"),
        false,
    )
    .await
    .expect_err("an explicit delivery target must not bypass the owner-channel requirement");

    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        err.to_json_value().get("error").and_then(JsonValue::as_str),
        Some("agent 'scheduled-agent-without-primary' has no primary Discord channel")
    );

    pool.close().await;
    pg_db.drop().await;
}

use super::*;
use crate::db::test_postgres_db::TestPostgresDb;

#[tokio::test]
async fn system_prompt_active_native_binding_precedes_persisted_session() {
    use crate::services::provider::{CancelToken, session_prompt};
    let token = CancelToken::new();
    session_prompt::arm(
        &token,
        None,
        &ProviderKind::Codex,
        42,
        "first-turn",
        Vec::new(),
    );
    session_prompt::observe(&token, "new-native");
    assert_eq!(
        inspection_binding(
            None,
            "42",
            Some(&token),
            ProviderKind::Claude,
            Some("old-native".into())
        )
        .await
        .unwrap(),
        Some((ProviderKind::Codex, "new-native".into(), false))
    );
    assert_eq!(
        inspection_binding(None, "42", Some(&token), ProviderKind::Claude, None)
            .await
            .unwrap(),
        Some((ProviderKind::Codex, "new-native".into(), false))
    );
    assert_eq!(
        inspection_binding(
            None,
            "42",
            None,
            ProviderKind::Claude,
            Some("persisted".into())
        )
        .await
        .unwrap(),
        Some((ProviderKind::Claude, "persisted".into(), false))
    );
    assert_eq!(
        inspection_binding(None, "42", None, ProviderKind::Claude, None)
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn system_prompt_missing_snapshot_is_labeled_reconstructed() {
    let inspection = load_or_reconstruct(None, "claude", "42", "abcdefgh-session", || async {
        Ok(("--key secret-value\nrebuilt current settings".into(), 0))
    })
    .await
    .unwrap();
    let messages = inspection.messages("abcdefgh-session", false);
    assert!(messages[0].contains("재구성"));
    assert!(messages[0].contains("시작 알 수 없음"));
    assert!(messages[0].contains("앵커 없음"));
    assert!(messages[1].contains("--key ***"));
    assert!(!messages.iter().any(|m| m.contains("secret-value")));
}

#[tokio::test]
async fn system_prompt_saved_snapshot_and_pg_absence_choose_correct_source_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let saved = provider_session_prompts::SessionPrompt {
        provider: "codex".into(),
        channel_id: "42".into(),
        provider_session_id: "native".into(),
        source_turn_id: "first-turn".into(),
        started_at: chrono::Utc::now(),
        system_prompt: "actual developer_instructions\n[ANCHOR MEMORY]\n- original".into(),
        anchor_count: 1,
        anchors: None,
    };
    provider_session_prompts::save(&pool, &saved).await.unwrap();
    let inspection = load_or_reconstruct(Some(&pool), "codex", "42", "native", || async {
        panic!("must not rebuild a saved original")
    })
    .await
    .unwrap();
    assert_eq!(inspection.prompt, saved.system_prompt);
    assert!(inspection.messages("native", false)[0].ends_with("원본"));
    assert!(inspection.messages("native", false)[0].contains("앵커 1개"));
    let missing = load_or_reconstruct(Some(&pool), "codex", "42", "other-native", || async {
        Ok(("rebuilt".into(), 0))
    })
    .await
    .unwrap();
    assert!(missing.messages("other-native", false)[0].ends_with("재구성"));
    assert!(missing.messages("other-native", false)[0].contains("시작 알 수 없음"));
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn system_prompt_idle_channel_uses_latest_scoped_snapshot_read_only_pg() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let saved = provider_session_prompts::SessionPrompt {
        provider: "codex".into(),
        channel_id: "42".into(),
        provider_session_id: "z-latest-session".into(),
        source_turn_id: "first-turn".into(),
        started_at: chrono::Utc::now() - chrono::Duration::days(1),
        system_prompt: "saved before restart".into(),
        anchor_count: 0,
        anchors: None,
    };
    provider_session_prompts::save(&pool, &saved).await.unwrap();
    for (provider, channel, session, offset) in [
        ("codex", "42", "zz-older-session", -1),
        ("codex", "42", "a-same-time", 0),
        ("claude", "42", "wrong-provider", 60),
        ("codex", "43", "wrong-channel", 60),
    ] {
        let mut other = saved.clone();
        other.provider = provider.into();
        other.channel_id = channel.into();
        other.provider_session_id = session.into();
        other.started_at += chrono::Duration::seconds(offset);
        other.system_prompt = "must not select this row".into();
        provider_session_prompts::save(&pool, &other).await.unwrap();
    }
    let read_only = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_connect(|connection, _| {
            Box::pin(async move {
                sqlx::query("SET default_transaction_read_only = on")
                    .execute(connection)
                    .await?;
                Ok(())
            })
        })
        .connect_with(pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    let (provider, session, historical) =
        inspection_binding(Some(&read_only), "42", None, ProviderKind::Codex, None)
            .await
            .unwrap()
            .expect("idle channel must use the stored session");
    assert_eq!(session, saved.provider_session_id);
    assert!(historical);
    let inspection = load_or_reconstruct(
        Some(&read_only),
        provider.as_str(),
        "42",
        &session,
        || async { panic!("must not reconstruct an idle channel's saved prompt") },
    )
    .await
    .unwrap();
    assert_eq!(inspection.prompt, saved.system_prompt);
    let messages = inspection.messages(&session, historical);
    assert!(messages[0].contains("원본"));
    assert!(messages[0].contains("현재 세션 없음 · 최근 저장본"));
    assert!(messages[0].contains(&saved.started_at.format("%Y-%m-%d %H:%M:%S UTC").to_string()));
    assert!(messages[1].contains("saved before restart"));
    assert!(
        inspection_binding(Some(&read_only), "44", None, ProviderKind::Codex, None)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        inspection_binding(
            Some(&read_only),
            "42",
            None,
            ProviderKind::Codex,
            Some("current-session".into())
        )
        .await
        .unwrap(),
        Some((ProviderKind::Codex, "current-session".into(), false))
    );
    #[cfg(unix)]
    {
        use crate::services::discord::commands::cancel_backstop_tests::{
            ActionTransport, invoke_real_slash_action,
        };
        use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
        use poise::serenity_prelude::{ChannelId, UserId};
        let agy = provider_session_prompts::SessionPrompt {
            provider: "antigravity".into(),
            system_prompt: "recorded ACP policy --key agy-private-value".into(),
            ..saved
        };
        provider_session_prompts::save(&pool, &agy).await.unwrap();
        let api = ActionTransport::new(discord_mock::DiscordMockState::new()).await;
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(
            read_only.clone(),
        ));
        shared.settings.write().await.owner_user_id = Some(1);
        let data = crate::services::discord::Data {
            shared,
            token: "audit-fixture".into(),
            provider: ProviderKind::Antigravity,
        };
        assert!(
            invoke_real_slash_action(
                &api.ctx,
                &data,
                ChannelId::new(42),
                UserId::new(1),
                cmd_system_prompt(),
                "system-prompt"
            )
            .await
        );
        let messages = api.followup_contents().join("\n");
        assert!(messages.contains("recorded ACP policy --key ***"));
        assert!(!messages.contains("agy-private-value"));
    }
    read_only.close().await;
    pool.close().await;
    db.drop().await;
}

#[test]
fn system_prompt_rebuilt_for_a_thread_keeps_its_parents_role_and_profile() {
    use crate::services::discord::DispatchProfile;
    use poise::serenity_prelude::ChannelId;

    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let parent = (ChannelId::new(1_489_000_000_010_926_370), None);
    let mut config = crate::config::Config::default();
    config.agents = serde_json::from_value(serde_json::json!([{
        "id": "parent-agent", "name": "Parent", "provider": "claude",
        "channels": {"claude": {"id": parent.0.to_string(), "workspace": "/fixture/parent",
            "prompt_file": "/fixture/parent.md", "dispatch_profile": "lite"}}
    }]))
    .unwrap();
    crate::config_live_reload::install(config);
    let thread = ChannelId::new(1_489_000_000_010_926_371);
    let rebuilt = reconstruct::prompt_binding(thread, Some("thread"), Some(&parent));
    assert_eq!(rebuilt.role.unwrap().prompt_file, "/fixture/parent.md");
    assert_eq!(rebuilt.profile, DispatchProfile::Lite);
    assert_eq!(rebuilt.workspace.as_deref(), Some("/fixture/parent"));
}

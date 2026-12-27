use super::*;
use crate::db::test_postgres_db::TestPostgresDb;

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

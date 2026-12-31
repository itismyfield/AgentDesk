use super::*;

fn parent_binding(id: u64) -> ChannelId {
    let parent = ChannelId::new(id);
    let mut config = crate::config::Config::default();
    config.agents = serde_json::from_value(serde_json::json!([{
        "id": "parent-agent", "name": "Parent", "provider": "claude",
        "channels": {"claude": {"id": parent.to_string()}}
    }]))
    .unwrap();
    crate::config_live_reload::install(config);
    parent
}

#[cfg(unix)]
#[tokio::test]
async fn remote_channel_settings_route_keeps_thread_and_owner_boundaries() {
    use crate::server::routes::{cancel_route_test_app, cancel_route_test_post as post};
    use crate::services::chat::{actions::channel_model_and_effort, settings::load_bot_settings};
    use crate::services::claude::capability_probe::tests::{answer, stand_in};
    use axum::http::StatusCode;

    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _config = set("AGENTDESK_CONFIG", &root.path().join("fixture.yaml"));
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let parent = parent_binding(1_489_000_000_010_926_420);
    let thread = ChannelId::new(parent.get() + 1);
    crate::services::channel_roles::config_projection::remember_thread_parent(thread, parent);
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let _hosts = crate::config::session_hosts::force_for_test(
        Some(&local),
        &[(thread.get(), &local), (parent.get(), "other-node")],
    );
    let cli = stand_in(root.path(), &answer(true, true, true));
    let _bin = set("AGENTDESK_CLAUDE_PATH", &cli);
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let shared = crate::services::chat::make_shared_data_for_tests();
    let token = "settings-fixture";
    shared.http.cached_bot_token.set(token.into()).unwrap();
    shared.settings.write().await.allowed_channel_ids = vec![thread.get(), parent.get()];
    test_support::seed_runtime_session(&shared, thread).await;
    shared
        .core
        .lock()
        .await
        .sessions
        .get_mut(&thread)
        .unwrap()
        .current_path = Some(root.path().display().to_string());
    registry.register("claude".into(), shared.clone()).await;
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some("fixture".into());
    let app = cancel_route_test_app(config, None, Some(registry), &local);
    let headers = [
        ("content-type", "application/json"),
        ("authorization", "Bearer fixture"),
    ];
    let uri = format!("/channels/{thread}/settings");
    let change = async |body: &str| post(&app, &uri, &headers, body).await;
    let model = r#"{"model":"claude-opus-4-8"}"#;
    assert_eq!(
        post(&app, &uri, &headers[..1], model).await.0,
        StatusCode::UNAUTHORIZED
    );
    for body in [
        r#"{"model":"opus","effort":"high"}"#,
        r#"{"fast":"on"}"#,
        "{}",
    ] {
        assert_eq!(change(body).await.0, StatusCode::BAD_REQUEST);
    }
    for body in [model, r#"{"effort":"ultra"}"#] {
        let (status, reply) = change(body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["provider"], "claude");
        assert_eq!(reply["outcome"], "deferred");
        assert_eq!(reply["channel_id"], thread.to_string());
    }
    assert_eq!(change(model).await.1["outcome"], "unchanged");
    std::fs::write(root.path().join("answer"), answer(true, false, false)).unwrap();
    assert_eq!(
        change(r#"{"model":"sonnet"}"#).await.0,
        StatusCode::CONFLICT
    );
    let launch = || channel_model_and_effort(&shared, &shared.provider, thread);
    let saved = (Some("claude-opus-4-8".into()), Some("ultra".into()));
    assert_eq!(launch().await, saved);
    let parent_uri = format!("/channels/{parent}/settings");
    assert_eq!(
        post(&app, &parent_uri, &headers, model).await.0,
        StatusCode::CONFLICT
    );
    for body in [r#"{"effort":"unknown"}"#, r#"{"model":"bad/model"}"#] {
        assert_eq!(change(body).await.0, StatusCode::CONFLICT);
    }
    {
        let _e2e = crate::services::chat::e2e_control::TestControlGuard::set(true, [thread.get()]);
        assert_eq!(
            change(r#"{"effort":"default"}"#).await.0,
            StatusCode::CONFLICT
        );
    }
    {
        let _blocked = set("AGENTDESK_CONFIG", &cli.join("unwritable"));
        assert_eq!(
            change(r#"{"model":"default"}"#).await.0,
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
    assert_eq!(launch().await, saved);
    let disk = load_bot_settings(token);
    assert_eq!(disk.channel_model_overrides.len(), 1);
    assert_eq!(
        disk.channel_model_overrides[&thread.to_string()],
        "claude-opus-4-8"
    );
    assert_eq!(disk.channel_effort_levels[&thread.to_string()], "ultra");
    assert_eq!(
        shared.core.lock().await.sessions[&thread]
            .session_id
            .as_deref(),
        Some("runtime-provider-session")
    );
    assert_eq!(change(r#"{"model":"default"}"#).await.0, StatusCode::OK);
    assert_eq!(launch().await, (None, None));
    std::fs::write(root.path().join("answer"), answer(true, true, true)).unwrap();
    for body in [model, r#"{"effort":"ultra"}"#, r#"{"effort":"default"}"#] {
        assert_eq!(change(body).await.0, StatusCode::OK);
    }
    assert_eq!(launch().await, (saved.0, None));
}

#[tokio::test]
async fn thread_mode_route_changes_only_an_idle_thread_pg() {
    use crate::domain::ids::{MessageId, UserId};
    use crate::server::routes::{cancel_route_test_app, cancel_route_test_post as post};
    use crate::services::session_host::terminal_choice::{Mode, saved_mode};
    use crate::services::{agent_protocol::RuntimeHandoffKind, chat, provider::CancelToken};
    use axum::http::StatusCode;

    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let parent = parent_binding(1_489_000_000_013_014_000);
    let thread = ChannelId::new(parent.get() + 1);
    crate::services::channel_roles::config_projection::remember_thread_parent(thread, parent);
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let _hosts =
        crate::config::session_hosts::force_for_test(Some(&local), &[(parent.get(), &local)]);
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[(
        parent.get(),
        RuntimeHandoffKind::ClaudeTui,
    )]);
    let shared = chat::make_shared_data_for_tests_with_storage(Some(pool));
    shared
        .http
        .cached_bot_token
        .set("mode-fixture".into())
        .unwrap();
    shared.settings.write().await.allowed_channel_ids = vec![thread.get(), parent.get()];
    let registry = Arc::new(chat::outbound::registry::new_registry());
    registry.register("claude".into(), shared.clone()).await;
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some("fixture".into());
    let app = cancel_route_test_app(config, None, Some(registry), &local);
    let headers = [
        ("content-type", "application/json"),
        ("authorization", "Bearer fixture"),
    ];
    let uri = format!("/channels/{thread}/mode");
    let change = async |body: &str| post(&app, &uri, &headers, body).await;
    let on = r#"{"tui":true}"#;
    let before = saved_mode(parent.get());
    assert_eq!(
        post(&app, &uri, &headers[..1], on).await.0,
        StatusCode::UNAUTHORIZED
    );
    let parent_uri = format!("/channels/{parent}/mode");
    let (status, reply) = post(&app, &parent_uri, &headers, on).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert!(reply["error"].as_str().unwrap().contains("스레드"));
    let (status, reply) = change(on).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(change("{}").await.1["mode"], "tui");
    assert_eq!(saved_mode(thread.get()), Some(Mode::Tui));
    assert_eq!(saved_mode(parent.get()), before);
    let active = Arc::new(CancelToken::new());
    assert!(
        chat::mailbox_try_start_turn(&shared, thread, active, UserId::new(7), MessageId::new(70))
            .await
    );
    let (status, reply) = change(r#"{"tui":false}"#).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert!(reply["error"].as_str().unwrap().contains("답하는 중"));
    assert_eq!(change("{}").await.1["mode"], "tui");
}

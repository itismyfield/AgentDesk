use super::*;

#[tokio::test]
async fn thread_mode_route_changes_only_an_idle_thread_pg() {
    use crate::domain::ids::{MessageId, UserId};
    use crate::server::routes::{cancel_route_test_app, cancel_route_test_post as post};
    use crate::services::session_host::terminal_choice::{Mode, saved_mode};
    use crate::services::session_host::thread_host::saved_mode_for_test;
    use crate::services::{agent_protocol::RuntimeHandoffKind, chat, provider::CancelToken};
    use axum::http::StatusCode;
    use chat::terminal::relay_e2e::discord_mock;

    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let parent = parent_binding(1_489_000_000_013_014_000);
    let thread = ChannelId::new(parent.get() + 1);
    let mock = discord_mock::DiscordMockState::new();
    mock.allow_guild_channel(parent.get(), "parent");
    mock.add_thread(thread.get(), parent.get());
    let (proxy, gateway, server) = discord_mock::start(mock).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let _hosts =
        crate::config::session_hosts::force_for_test(Some(&local), &[(parent.get(), &local)]);
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[(
        parent.get(),
        RuntimeHandoffKind::ClaudeTui,
    )]);
    let shared = chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    shared
        .http
        .gateway
        .set(chat::outbound::bot_http::connection(ctx))
        .unwrap();
    shared
        .http
        .cached_bot_token
        .set("mode-fixture".into())
        .unwrap();
    shared.settings.write().await.allowed_channel_ids = vec![parent.get()];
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
    for (mode, name) in [(Mode::Stream, "stream"), (Mode::Tui, "tui")] {
        saved_mode_for_test(parent.get(), Some(mode));
        let (status, reply) = post(&app, &parent_uri, &headers, "{}").await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["mode"], name);
    }
    saved_mode_for_test(parent.get(), before);
    let (status, reply) = change(on).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(change("{}").await.1["mode"], "tui");
    assert_eq!(saved_mode(thread.get()), Some(Mode::Tui));
    assert_eq!(saved_mode(parent.get()), before);
    for invalid in [
        r#"{"confirm_new":true}"#,
        r#"{"tui":false,"confirm_new":true}"#,
    ] {
        assert_eq!(change(invalid).await.0, StatusCode::BAD_REQUEST);
    }
    {
        let _switch =
            chat::queue::input_owner::restart_gate::Gate::begin(&shared, thread, true).unwrap();
        let (status, reply) = change(r#"{"tui":false}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(
            reply["error"],
            crate::services::session_host::terminal_choice::SwitchInProgress.to_string()
        );
    }
    let active = Arc::new(CancelToken::new());
    assert!(
        chat::mailbox_try_start_turn(&shared, thread, active, UserId::new(7), MessageId::new(70))
            .await
    );
    let (status, reply) = change(r#"{"tui":false}"#).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert!(reply["error"].as_str().unwrap().contains("답하는 중"));
    assert_eq!(change("{}").await.1["mode"], "tui");
    let _remote =
        crate::config::session_hosts::force_for_test(Some(&local), &[(parent.get(), "other")]);
    let (status, reply) = change("{}").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["mode"], "tui");
    server.abort();
    pool.close().await;
    db.drop().await;
}

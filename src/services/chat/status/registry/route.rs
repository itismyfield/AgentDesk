use super::*;

fn parent_binding(id: u64) -> ChannelId {
    provider_binding(id, "claude")
}

fn provider_binding(id: u64, provider: &str) -> ChannelId {
    let parent = ChannelId::new(id);
    let mut config = crate::config::Config::default();
    let role_model = (provider == "codex").then_some("model-b");
    config.agents = serde_json::from_value(serde_json::json!([{
        "id": "parent-agent", "name": "Parent", "provider": provider,
        "channels": {(provider): {"id": parent.to_string(),"model":role_model,"reasoning_effort":role_model.map(|_| "high")}}
    }]))
    .unwrap();
    crate::config_live_reload::install(config);
    parent
}

#[cfg(unix)]
#[tokio::test]
async fn remote_channel_settings_route_keeps_thread_and_owner_boundaries() {
    use crate::domain::provider::ProviderKind;
    use crate::server::routes::{cancel_route_test_app, cancel_route_test_post as post};
    use crate::services::chat::models::{AUTO_PICKER_VALUE, DEFAULT_PICKER_VALUE, known_models};
    use crate::services::chat::{actions::channel_model_and_effort, settings::load_bot_settings};
    use crate::services::claude::capability_probe::tests::{answer, stand_in};
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _home = set("HOME", root.path());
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
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let token = "settings-fixture";
    shared.http.cached_bot_token.set(token.into()).unwrap();
    shared.settings.write().await.allowed_channel_ids = vec![thread.get(), parent.get()];
    let seed_session = async |channel| {
        test_support::seed_runtime_session(&shared, channel).await;
        shared
            .core
            .lock()
            .await
            .sessions
            .get_mut(&channel)
            .unwrap()
            .current_path = Some(root.path().display().to_string());
    };
    seed_session(thread).await;
    registry.register("claude".into(), shared.clone()).await;
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some("fixture".into());
    let mut runner = config.clone();
    runner.cluster.runtime_profile = crate::config::RuntimeProfile::Runner;
    let runner = cancel_route_test_app(runner, None, Some(registry.clone()), &local);
    let app = cancel_route_test_app(config, None, Some(registry.clone()), &local);
    let headers = [
        ("content-type", "application/json"),
        ("authorization", "Bearer fixture"),
    ];
    let uri = format!("/channels/{thread}/settings");
    let change = async |body: &str| post(&app, &uri, &headers, body).await;
    let get = async |path: &str, authorized: bool| {
        let mut request = Request::get(path);
        if authorized {
            request = request.header("authorization", "Bearer fixture");
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (
            status,
            serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
        )
    };
    let view = async |id: ChannelId, model: Option<&str>, effort: Option<&str>| {
        let options: Vec<_> = known_models(&ProviderKind::Claude)
            .into_iter()
            .map(|e| e.value)
            .collect();
        assert!(options.iter().any(|value| value.as_ref() == "sonnet"));
        let expected = json!({"channel_id":id.to_string(),"provider":"claude",
                              "model":model,"effort":effort,"available_models":options});
        assert_eq!(
            get(&format!("/channels/{id}/settings"), true).await,
            (StatusCode::OK, expected)
        );
    };
    view(thread, None, None).await;
    for (request, expected) in [
        (Request::get(&uri), StatusCode::OK),
        (Request::post(&uri), StatusCode::FORBIDDEN),
    ] {
        let request = request.header("authorization", "Bearer fixture");
        let request = request.header("content-type", "application/json");
        let request = request.body(Body::from(r#"{"effort":"high"}"#)).unwrap();
        let answered = runner.clone().oneshot(request).await.unwrap();
        assert_eq!(answered.status(), expected);
    }
    assert_eq!(get(&uri, false).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(
        get("/channels/bad/settings", true).await.0,
        StatusCode::BAD_REQUEST
    );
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
    view(thread, Some("claude-opus-4-8"), Some("ultra")).await;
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
        view(thread, None, None).await;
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
    view(thread, None, None).await;
    std::fs::write(root.path().join("answer"), answer(true, true, true)).unwrap();
    for body in [model, r#"{"effort":"ultra"}"#, r#"{"effort":"default"}"#] {
        assert_eq!(change(body).await.0, StatusCode::OK);
    }
    assert_eq!(launch().await, (saved.0.clone(), None));
    view(thread, Some("claude-opus-4-8"), None).await;

    let _local_parent = crate::config::session_hosts::force_for_test(
        Some(&local),
        &[(parent.get(), &local), (thread.get(), &local)],
    );
    seed_session(parent).await;
    for body in [model, r#"{"effort":"ultra"}"#] {
        assert_eq!(
            post(&app, &parent_uri, &headers, body).await.0,
            StatusCode::OK
        );
    }
    view(parent, Some("claude-opus-4-8"), Some("ultra")).await;
    for body in [r#"{"effort":"ultra"}"#, r#"{"model":"default"}"#] {
        assert_eq!(change(body).await.0, StatusCode::OK);
    }
    view(thread, None, Some("ultra")).await;
    assert_eq!(change(r#"{"effort":"default"}"#).await.0, StatusCode::OK);
    view(thread, None, None).await;
    assert_eq!(launch().await, saved);

    let codex = root.path().join(".codex");
    std::fs::create_dir_all(&codex).unwrap();
    let models = json!({"models":[{"slug":"model-b"},{"slug":DEFAULT_PICKER_VALUE},
        {"slug":AUTO_PICKER_VALUE},{"slug":"z".repeat(101)},{"slug":"hidden","visibility":"hide"},{"slug":"model-a"}]});
    std::fs::write(codex.join("models_cache.json"), models.to_string()).unwrap();
    for (n, provider, options) in [
        (2, ProviderKind::Codex, json!(["model-b", "model-a"])),
        (3, ProviderKind::Antigravity, json!([])),
    ] {
        let id = provider_binding(parent.get() + n, provider.as_str());
        let runtime = crate::services::chat::status::register_inject_runtime_for_provider(
            &registry,
            &[id.get()],
            None,
            provider.clone(),
        )
        .await;
        runtime
            .http
            .cached_bot_token
            .set("catalog-fixture".into())
            .unwrap();
        let path = format!("/channels/{id}/settings");
        let first = get(&path, true).await;
        assert_eq!(
            first,
            (
                StatusCode::OK,
                json!({"channel_id":id.to_string(),"provider":provider.as_str(),"model":null,"effort":null,"available_models":options})
            )
        );
        assert_eq!(get(&path, true).await, first);
    }
}

#[path = "thread_mode_tests.rs"]
mod thread_mode_tests;

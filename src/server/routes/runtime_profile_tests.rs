use super::*;
use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use tower::ServiceExt;

fn request(method: &str, path: &str, bearer: bool) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    if bearer {
        builder = builder.header("authorization", "Bearer profile-test-token");
    }
    let mut request = builder.body(Body::empty()).unwrap();
    request.extensions_mut().insert(ConnectInfo(
        "192.0.2.2:1234".parse::<std::net::SocketAddr>().unwrap(),
    ));
    request
}

#[tokio::test]
async fn worker_profile_routes_preserve_execution_auth_and_remove_admin_methods() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = crate::config::Config::default();
    config.policies.dir = dir.path().join("policies");
    config.policies.hot_reload = false;
    config.data.dir = dir.path().join("data");
    config.server.auth_token = Some("profile-test-token".into());
    std::fs::create_dir_all(&config.policies.dir).unwrap();
    let engine = crate::ke_engine_test_host::policy_engine(&config).unwrap();
    for profile in [
        crate::config::RuntimeProfile::Runner,
        crate::config::RuntimeProfile::Full,
    ] {
        config.cluster.runtime_profile = profile;
        let state = AppState {
            engine: engine.clone(),
            config: Arc::new(config.clone()),
            pg_pool: None,
            broadcast_tx: crate::eventbus::new_broadcast(),
            batch_buffer: Default::default(),
            health_registry: None,
            cluster_instance_id: None,
        };
        let app = compose_api_router(state.clone()).with_state(state);
        let kill = "/sessions/host:fixture/force-kill";
        let mut ordinary = request("POST", kill, true);
        ordinary
            .headers_mut()
            .insert("content-type", "application/json".parse().unwrap());
        *ordinary.body_mut() = Body::from(r#"{"retry":true}"#);
        assert_eq!(
            app.clone().oneshot(ordinary).await.unwrap().status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        for (forwarded, local) in [(true, false), (false, false), (false, true)] {
            let mut cli = request("POST", kill, true);
            if local {
                cli.extensions_mut().insert(super::auth::loopback_peer());
            }
            cli.headers_mut().insert(
                "content-type",
                "application/vnd.agentdesk.force-kill.v1".parse().unwrap(),
            );
            *cli.body_mut() = Body::from(r#"{"retry":true}"#);
            if forwarded {
                cli.headers_mut()
                    .insert("x-agentdesk-forwarded-by", "full".parse().unwrap());
                cli.headers_mut()
                    .insert("x-agentdesk-session-owner", "owner".parse().unwrap());
            }
            let response = app.clone().oneshot(cli).await.unwrap();
            assert_eq!(
                response.status(),
                StatusCode::FORBIDDEN,
                "{profile:?} forwarded={forwarded}"
            );
        }
        for (method, path) in [
            ("GET", "/health/detail"),
            ("GET", "/quotas/local"),
            ("GET", "/dispatched-sessions"),
            ("POST", "/dispatched-sessions/webhook"),
            ("GET", "/sessions/example/tmux-output"),
            ("POST", "/sessions/example/force-kill"),
            ("POST", "/turns/123/cancel"),
            ("POST", "/hook/reset-status"),
            ("GET", "/channels/123/watcher-state"),
        ] {
            assert_eq!(
                app.clone()
                    .oneshot(request(method, path, false))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::UNAUTHORIZED,
                "{profile:?}: {method} {path}"
            );
        }
        // A valid administrator credential cannot mount disabled worker routes.
        for (method, path) in [
            ("GET", "/server-campaigns"),
            ("POST", "/server-campaigns"),
            ("GET", "/server-campaigns/example"),
            ("PUT", "/server-campaigns/example/definition"),
            ("POST", "/server-campaigns/example/commands"),
            ("GET", "/server-campaigns/example/events"),
            ("PUT", "/settings"),
            ("PATCH", "/settings/config"),
            ("POST", "/agents"),
            ("POST", "/agents/setup"),
            ("GET", "/agents/example/execution-node"),
            ("PUT", "/agents/example/execution-node"),
            ("POST", "/onboarding/complete"),
            ("POST", "/queue/reset-global"),
            ("POST", "/provider-auth-profiles/codex/login-start"),
        ] {
            let is_worker = profile == crate::config::RuntimeProfile::Runner;
            let response = app
                .clone()
                .oneshot(request(method, path, is_worker))
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                if is_worker {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::UNAUTHORIZED
                },
                "{profile:?}: {method} {path}"
            );
        }
        assert_eq!(
            app.clone()
                .oneshot(request("POST", "/sessions/example/idle-recap", true))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND,
            "idle recap production must be unavailable in every runtime profile"
        );
        assert_eq!(
            app.oneshot(request("GET", "/dispatched-sessions", true))
                .await
                .unwrap()
                .status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "authorized runtime request reaches the shared PG handler"
        );
    }
}

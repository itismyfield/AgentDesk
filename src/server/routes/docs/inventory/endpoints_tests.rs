mod public_surfaces {
    mod tests {
        #[test]
        fn root_mounted_control_surfaces_are_listed_with_their_auth_boundary() {
            let endpoints = super::super::super::all_endpoints();
            for (method, path, required_phrases) in [
                (
                    "GET",
                    "/ws",
                    &[
                        "Mounted when the dashboard is enabled",
                        "one-use `ticket` query parameter",
                        "Authorization: Bearer",
                        "configured peer filter",
                    ][..],
                ),
                (
                    "POST",
                    "/tui/send",
                    &[
                        "Only loopback peers",
                        "valid configured Bearer token",
                        "when `server.auth_token` is unset, loopback is required",
                        "Send user input",
                    ][..],
                ),
                (
                    "POST",
                    "/tui/wait",
                    &[
                        "Only loopback peers",
                        "valid configured Bearer token",
                        "when `server.auth_token` is unset, loopback is required",
                        "Wait for the active TUI session",
                    ][..],
                ),
                (
                    "POST",
                    "/hooks/{provider}/{event}",
                    &[
                        "Mounted when the provider hook receiver is configured",
                        "Only loopback peers",
                        "valid configured Bearer token",
                        "when `server.auth_token` is unset, loopback is required",
                        "Receive a provider lifecycle hook",
                    ][..],
                ),
            ] {
                let endpoint = endpoints
                    .iter()
                    .find(|endpoint| endpoint.method == method && endpoint.path == path)
                    .unwrap_or_else(|| panic!("missing {method} {path}"));
                for phrase in required_phrases {
                    assert!(
                        endpoint.description.contains(phrase),
                        "{method} {path} description missing {phrase:?}"
                    );
                }
                if path == "/ws" {
                    let ticket = endpoint
                        .params
                        .get("ticket")
                        .expect("missing ticket parameter");
                    assert!(ticket.description.contains("One-use, 15-second"));
                    assert!(
                        ticket
                            .description
                            .contains("bound to the request Origin and Host")
                    );
                }
            }
        }

        #[tokio::test]
        async fn department_routes_retired() {
            use std::sync::Arc;

            use axum::{
                body::Body,
                extract::Path,
                http::{Method, Request, StatusCode, header},
            };
            use tower::ServiceExt;

            use crate::server::routes::{
                AppState,
                docs::{api_docs_category, api_docs_group_category},
                domains,
            };

            let dir = tempfile::tempdir().expect("tempdir");
            let mut config = crate::config::Config::default();
            config.policies.dir = dir.path().join("policies");
            config.policies.hot_reload = false;
            config.data.dir = dir.path().join("data");
            config.server.auth_token = Some("departments-retired-test-token".into());
            std::fs::create_dir_all(&config.policies.dir).expect("policies dir");
            let state = AppState {
                engine: crate::ke_engine_test_host::policy_engine(&config).expect("policy engine"),
                config: Arc::new(config),
                pg_pool: None,
                broadcast_tx: crate::eventbus::new_broadcast(),
                batch_buffer: Default::default(),
                health_registry: None,
                cluster_instance_id: None,
            };
            let app = domains::admin::router(state.clone()).with_state(state);

            let stats_req = Request::builder()
                .method(Method::GET)
                .uri("/stats")
                .header(
                    header::AUTHORIZATION,
                    "Bearer departments-retired-test-token",
                )
                .body(Body::empty())
                .expect("stats request");
            let stats_resp = app
                .clone()
                .oneshot(stats_req)
                .await
                .expect("stats response");
            assert_eq!(
                stats_resp.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "neighbor /stats route must stay mounted behind admin auth"
            );

            for (method, path, body) in [
                (Method::GET, "/departments", None),
                (Method::POST, "/departments", Some(r#"{"name":"eng"}"#)),
                (
                    Method::PATCH,
                    "/departments/reorder",
                    Some(r#"{"order":[]}"#),
                ),
                (
                    Method::PATCH,
                    "/departments/dept-1",
                    Some(r#"{"name":"eng"}"#),
                ),
                (Method::DELETE, "/departments/dept-1", None),
            ] {
                let mut builder = Request::builder().method(method.clone()).uri(path).header(
                    header::AUTHORIZATION,
                    "Bearer departments-retired-test-token",
                );
                let body = match body {
                    Some(json) => {
                        builder = builder.header(header::CONTENT_TYPE, "application/json");
                        Body::from(json)
                    }
                    None => Body::empty(),
                };
                let resp = app
                    .clone()
                    .oneshot(builder.body(body).expect("dept request"))
                    .await
                    .expect("dept response");
                assert_eq!(
                    resp.status(),
                    StatusCode::NOT_FOUND,
                    "retired {method} {path} must return 404"
                );
            }

            let endpoints = super::super::super::all_endpoints();
            assert!(
                endpoints
                    .iter()
                    .any(|ep| ep.method == "GET" && ep.path == "/api/stats"),
                "neighbor GET /api/stats must remain in public docs inventory"
            );
            for (method, path) in [
                ("GET", "/api/departments"),
                ("POST", "/api/departments"),
                ("PATCH", "/api/departments/reorder"),
                ("PATCH", "/api/departments/{id}"),
                ("DELETE", "/api/departments/{id}"),
            ] {
                assert!(
                    !endpoints
                        .iter()
                        .any(|ep| ep.method == method && ep.path == path),
                    "retired {method} {path} must be absent from public docs inventory"
                );
            }
            assert!(
                !endpoints
                    .iter()
                    .any(|ep| ep.subcategory.as_deref() == Some("departments")),
                "retired departments subcategory must be absent from public docs inventory"
            );
            assert_eq!(
                api_docs_category(Path("departments".to_string())).await.0,
                StatusCode::NOT_FOUND
            );
            assert_eq!(
                api_docs_group_category(Path(("config".to_string(), "departments".to_string())))
                    .await
                    .0,
                StatusCode::NOT_FOUND
            );
        }
    }
}

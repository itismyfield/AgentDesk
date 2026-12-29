use super::*;

fn startup_options() -> DoctorOptions {
    DoctorOptions {
        fix: false,
        json: true,
        allow_restart: false,
        allow_remote: false,
        profile: None,
        run_context: RunContext::StartupOnce,
        artifact_path: None,
    }
}

#[test]
fn startup_health_snapshot_uses_published_port_and_boot_fallback() {
    use crate::config::snapshot_reader_support::{Fixture, isolated};
    isolated(|| {
        let fixture = Fixture::new();
        let first = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let second = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let first_port = first.local_addr().unwrap().port();
        let second_port = second.local_addr().unwrap().port();
        let initial = format!("server: {{host: 127.0.0.1, port: {first_port}}}");
        let disk = format!("server: {{host: 127.0.0.1, port: {second_port}}}");
        drop((first, second));
        unsafe { std::env::set_var("AGENTDESK_API_URL", "http://remote-target.invalid") };
        let options = startup_options();
        fixture.write(&initial);
        assert_eq!(
            fetch_health_snapshot(&options).base,
            format!("http://127.0.0.1:{first_port}")
        );
        fixture.install(&initial, &disk);
        assert_eq!(
            fetch_health_snapshot(&options).base,
            format!("http://127.0.0.1:{first_port}")
        );
        fixture.reload();
        assert_eq!(
            fetch_health_snapshot(&options).base,
            format!("http://127.0.0.1:{second_port}")
        );
    });
}

#[test]
fn doctor_explains_a_running_server_without_bots() {
    use crate::config::snapshot_reader_support::{Fixture, isolated};
    use axum::{Json, Router, http::StatusCode, routing::get};

    isolated(|| {
        let fixture = Fixture::new();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let probe = |app: Option<Router>| {
            let listener = runtime
                .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
                .unwrap();
            let port = listener.local_addr().unwrap().port();
            fixture.write(&format!("server: {{host: 127.0.0.1, port: {port}}}"));
            match app {
                Some(app) => drop(runtime.spawn(async move {
                    let service = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
                    axum::serve(listener, service).await
                })),
                None => drop(listener),
            }
            fetch_health_snapshot(&startup_options())
        };
        let live = || {
            let _entered = runtime.enter();
            let api = crate::server::routes::api_router_with_pg(
                Default::default(),
                crate::eventbus::new_broadcast(),
                Default::default(),
                Some(std::sync::Arc::new(
                    crate::services::chat::outbound::registry::new_registry(),
                )),
                None,
            );
            Router::new().nest("/api", api)
        };
        let detail = "/api/health/detail";
        let public_only = Router::new()
            .route(detail, get(|| async { StatusCode::NOT_FOUND }))
            .fallback_service(live());
        for app in [live(), public_only] {
            let snapshot = probe(Some(app));
            let server = runtime_checks::check_server_running(&snapshot).detail;
            assert!(server.starts_with("unhealthy"), "{server}");
            let reasons = runtime_checks::check_degraded_reasons(&snapshot).detail;
            assert!(
                reasons.contains("no providers are currently registered"),
                "{reasons}"
            );
        }

        let marker = "fixture-diagnostic-body";
        let refusals = [
            (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"status": "unhealthy", "degraded_reasons": [false], "diagnostic": marker}),
                "unreachable",
                "Request failed (503)",
            ),
            (
                StatusCode::UNAUTHORIZED,
                json!({"error": "denied", "diagnostic": marker}),
                "unauthorized",
                "Request failed (401): denied",
            ),
        ];
        for (status, body, classification, message) in refusals {
            let refuse = get(move || async move { (status, Json(body)) });
            let snapshot = probe(Some(Router::new().route(detail, refuse)));
            let server = runtime_checks::check_server_running(&snapshot).detail;
            assert!(server.starts_with(classification), "{server}");
            assert!(
                server.contains(message) && !server.contains(marker),
                "{server}"
            );
            assert_eq!(
                runtime_checks::check_degraded_reasons(&snapshot).detail,
                message
            );
        }

        let server = runtime_checks::check_server_running(&probe(None)).detail;
        assert!(server.starts_with("unreachable"), "{server}");
    });
}

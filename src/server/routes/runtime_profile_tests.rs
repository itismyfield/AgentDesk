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

fn ingest_request(body: &serde_json::Value, bearer: bool) -> Request<Body> {
    let mut req = request("POST", "/rate-limits/ingest", bearer);
    req.headers_mut()
        .insert("content-type", "application/json".parse().unwrap());
    *req.body_mut() = Body::from(body.to_string());
    req
}

#[tokio::test]
async fn worker_profile_routes_preserve_execution_auth_and_remove_admin_methods() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = crate::config::Config::default();
    config.data.dir = dir.path().join("data");
    config.server.auth_token = Some("profile-test-token".into());
    for profile in [
        crate::config::RuntimeProfile::Runner,
        crate::config::RuntimeProfile::Full,
    ] {
        config.cluster.runtime_profile = profile;
        let state = AppState {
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
            ("GET", "/dispatched-sessions"),
            ("POST", "/dispatched-sessions/webhook"),
            ("GET", "/sessions/example/output"),
            ("POST", "/sessions/example/force-kill"),
            ("POST", "/turns/123/cancel"),
            ("GET", "/channels/123/watcher-state"),
            ("GET", "/project-artifacts/sha256:00000000"),
            ("PUT", "/project-artifacts"),
            ("GET", "/project-timeline"),
            ("GET", "/project-runs"),
            ("GET", "/project-runs/00000000-0000-0000-0000-000000000000"),
            (
                "POST",
                "/project-runs/00000000-0000-0000-0000-000000000000/result",
            ),
            ("POST", "/projects/code/items/fix/ask"),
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
        for (method, path) in [
            ("PUT", "/settings"),
            ("PATCH", "/settings/config"),
            ("POST", "/agents"),
            ("POST", "/agents/setup"),
            ("GET", "/agents/example/execution-node"),
            ("PUT", "/agents/example/execution-node"),
            ("POST", "/onboarding/complete"),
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

#[tokio::test]
async fn rate_limit_ingest_requires_bearer_and_a_fresh_measured_account() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = crate::config::Config::default();
    config.data.dir = dir.path().join("data");
    let now = chrono::Utc::now().timestamp_millis();
    let valid = serde_json::json!({
        "provider": "claude",
        "profile_id": "work",
        "captured_at_millis": now,
        "observed_at_millis": now,
        "windows": [
            {"key": "session", "remaining_pct": 0.25, "resets_at_millis": now + 10000},
            {"key": "weekly_opus", "remaining_pct": null, "resets_at_millis": null}
        ]
    });
    let mut skewed = valid.clone();
    skewed["observed_at_millis"] = serde_json::json!(now + 5_000);
    skewed["captured_at_millis"] = serde_json::json!(now - 1_000);
    let mut ahead = skewed.clone();
    ahead["captured_at_millis"] = ahead["observed_at_millis"].clone();
    let mut invalid = vec![];
    for (field, value) in [
        ("provider", serde_json::json!("agy")),
        ("profile_id", serde_json::json!("../work")),
        ("source_profile_id", serde_json::json!("default")),
        ("source_profile_id", serde_json::json!("../work")),
        ("captured_at_millis", serde_json::json!(now - 1_800_001)),
        ("captured_at_millis", serde_json::json!(now + 1)),
        ("observed_at_millis", serde_json::json!(now + 60000)),
        ("available", serde_json::json!(false)),
        (
            "windows",
            serde_json::json!([{"key": "session", "remaining_pct": null}]),
        ),
        (
            "windows",
            serde_json::json!([{"key": "session", "remaining_pct": 101}]),
        ),
        (
            "windows",
            serde_json::json!([{
                "key": "session", "remaining_pct": 2, "resets_at_millis": now
            }]),
        ),
        (
            "windows",
            serde_json::json!([
                {"key":"session","remaining_pct":5},
                {"key":"session","remaining_pct":2}
            ]),
        ),
        (
            "windows",
            serde_json::json!([
                {"key":"weekly_opus","remaining_pct":5},
                {"key":"weekly_fable","remaining_pct":3},
                {"key":"weekly_opus","remaining_pct":2}
            ]),
        ),
        (
            "windows",
            serde_json::json!([
                {"key":"weekly_fable","remaining_pct":3},
                {"key":"weekly_opus","remaining_pct":101}
            ]),
        ),
    ] {
        let mut body = valid.clone();
        body[field] = value;
        invalid.push(body);
    }
    invalid.push(serde_json::json!({
        "provider": "claude",
        "profile_id": "default",
        "source_profile_id": "work",
        "observed_at_millis": now,
        "available": false
    }));
    for (token, bearer, body, expected) in [
        (None, false, valid.clone(), StatusCode::UNAUTHORIZED),
        (
            Some("profile-test-token"),
            true,
            skewed,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            Some("profile-test-token"),
            true,
            ahead,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            Some("profile-test-token"),
            false,
            valid.clone(),
            StatusCode::UNAUTHORIZED,
        ),
        (
            Some("profile-test-token"),
            true,
            valid,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ]
    .into_iter()
    .chain(invalid.into_iter().map(|body| {
        (
            Some("profile-test-token"),
            true,
            body,
            StatusCode::BAD_REQUEST,
        )
    })) {
        config.server.auth_token = token.map(String::from);
        let state = AppState {
            config: Arc::new(config.clone()),
            pg_pool: None,
            broadcast_tx: crate::eventbus::new_broadcast(),
            batch_buffer: Default::default(),
            health_registry: None,
            cluster_instance_id: None,
        };
        let app = compose_api_router(state.clone()).with_state(state);
        let mut query = ingest_request(&body, bearer);
        query.extensions_mut().insert(super::auth::loopback_peer());
        let host = format!("localhost:{}", config.server.port);
        query.headers_mut().insert("host", host.parse().unwrap());
        query
            .headers_mut()
            .insert("origin", format!("http://{host}").parse().unwrap());
        assert_eq!(app.oneshot(query).await.unwrap().status(), expected);
    }
}

fn ingest_state(root: &std::path::Path, pool: &sqlx::PgPool) -> AppState {
    let mut config = crate::config::Config::default();
    config.data.dir = root.join("data");
    config.server.auth_token = Some("profile-test-token".into());
    AppState {
        config: Arc::new(config),
        pg_pool: Some(pool.clone()),
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: None,
        cluster_instance_id: None,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn claude_footer_shows_fable_from_collector_only_pg() {
    use crate::services::turn_summary_line::quota::{publish_shared_profile_quotas, snapshot};
    use crate::services::turn_summary_line::{Footer, Outcome, render};

    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _tmp = root.set_value("TMPDIR", root.path().to_str().unwrap());
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let state = ingest_state(root.path(), &pool);
    let app = compose_api_router(state.clone()).with_state(state);
    let session = uuid::Uuid::new_v4().to_string();
    let logical = format!("collector-{session}");
    let profile = format!("work-{session}");
    crate::services::tmux_common::write_claude_session_auth(&logical, &session, &profile).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let body = serde_json::json!({
        "provider":"claude", "profile_id":profile,
        "captured_at_millis":now, "observed_at_millis":now,
        "windows":[{"key":"weekly_opus","remaining_pct":78,"resets_at_millis":now + 604_800_000}]
    });
    let response = app.oneshot(ingest_request(&body, true)).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    publish_shared_profile_quotas(&pool).await.unwrap();
    let quota = snapshot("claude", 11_438, None, Some(&session), Some(&logical), true).quota;
    let footer = render(
        Outcome::Completed,
        Footer {
            elapsed_ms: Some(2_000),
            quota,
            ..Footer::default()
        },
    );
    pool.close().await;
    fixture.drop().await;
    assert!(footer.contains("Fable 7d 22%"), "{footer}");
}

#[tokio::test]
async fn rate_limit_ingest_serves_four_accounts_without_direct_login_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let state = ingest_state(root.path(), &pool);
    let app = compose_api_router(state.clone()).with_state(state.clone());
    let now = chrono::Utc::now().timestamp_millis() - 2000;
    let post = |body| ingest_request(&body, true);
    for (provider, profile, remaining, side_window) in [
        ("claude", "default", 0.25, "weekly_opus"),
        ("claude", "work", 98.125, "weekly_fable"),
        ("claude", "personal", 66.25, "weekly"),
        ("codex", "default", 10.5, "weekly"),
    ] {
        for (captured, remaining) in [(now, remaining), (now - 1, 100.0)] {
            let response = app
                .clone()
                .oneshot(post(serde_json::json!({
                    "provider": provider,
                    "profile_id": profile,
                    "captured_at_millis": captured,
                    "observed_at_millis": now + (now - captured) + 1,
                    "windows": [
                        {"key":"session","remaining_pct":remaining,"resets_at_millis":now + 60000},
                        {"key":side_window,"remaining_pct":null}
                    ]
                })))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
        }
    }
    let response = app
        .clone()
        .oneshot(request("GET", "/rate-limits", true))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 16384)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let providers = body["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 4);
    for (provider, profile, remaining, side_name) in [
        ("claude", "default", 0.25, "7d Fable"),
        ("claude", "work", 98.125, "7d Fable"),
        ("claude", "personal", 66.25, "7d"),
        ("codex", "default", 10.5, "7d"),
    ] {
        let row = providers
            .iter()
            .find(|row| row["provider"] == provider && row["profile_id"] == profile)
            .unwrap();
        assert_eq!(row["source"], "external");
        assert_eq!(row["stale"], false);
        assert_eq!(row["captured_at_millis"], now);
        assert_eq!(row["buckets"][0]["name"], "5h");
        assert_eq!(row["buckets"][0]["key"], "session");
        assert_eq!(row["buckets"][0]["resets_at_millis"], now + 60000);
        if provider == "codex" {
            assert_eq!(row["buckets"][0]["used"], 90);
        }
        assert_eq!(row["buckets"][0]["remaining_pct"], remaining);
        assert_eq!(row["buckets"][0]["utilization"], 100.0 - remaining);
        assert_eq!(row["buckets"][1]["name"], side_name);
        assert!(row["buckets"][1].get("utilization").is_none());
        if side_name == "7d Fable" {
            assert_eq!(row["buckets"][1]["key"], "weekly_fable");
        }
    }
    for (case, (opus, fable, chosen)) in [
        (Some(90.0), Some(80.0), Some(80.0)),
        (Some(0.0), None, Some(0.0)),
        (None, Some(80.0), Some(80.0)),
        (None, None, None),
    ]
    .into_iter()
    .enumerate()
    {
        for reverse in [false, true] {
            let captured = now + 100 + case as i64 * 2 + i64::from(reverse);
            let mut windows = [
                serde_json::json!({"key":"weekly_opus","remaining_pct":opus,
                    "resets_at_millis":now+60000}),
                serde_json::json!({"key":"weekly_fable","remaining_pct":fable,
                    "resets_at_millis":now+120000}),
                serde_json::json!({"key":"session","remaining_pct":90}),
            ];
            if reverse {
                windows.swap(0, 1);
            }
            let response = app
                .clone()
                .oneshot(post(serde_json::json!({
                    "provider":"claude","profile_id":"work","captured_at_millis":captured,
                    "observed_at_millis":captured,"windows":windows
                })))
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::NO_CONTENT,
                "case={case}, reverse={reverse}"
            );
            let response = app
                .clone()
                .oneshot(request("GET", "/rate-limits", true))
                .await
                .unwrap();
            let bytes = axum::body::to_bytes(response.into_body(), 16384)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let row = body["providers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["provider"] == "claude" && row["profile_id"] == "work")
                .unwrap();
            assert_eq!(row["captured_at_millis"], captured);
            let buckets = row["buckets"].as_array().unwrap();
            assert_eq!(buckets.len(), 2);
            let model = &buckets[1];
            assert_eq!(model["name"], "7d Fable");
            assert_eq!(model["key"], "weekly_fable");
            assert_eq!(model["remaining_pct"], serde_json::json!(chosen));
            assert_eq!(
                model["resets_at_millis"],
                if case == 1 { now + 60000 } else { now + 120000 }
            );
        }
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM rate_limit_cache")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    let report = |observed, available, remaining| {
        let mut body = serde_json::json!({
            "provider": "claude",
            "profile_id": "default",
            "observed_at_millis": observed,
            "available": available
        });
        if available {
            body["captured_at_millis"] = now.into();
            body["windows"] = serde_json::json!([
                {"key": "weekly_opus", "remaining_pct": null},
                {"key": "session", "remaining_pct": remaining, "resets_at_millis": now + 60000}
            ]);
        }
        body
    };
    sqlx::query(
        "INSERT INTO rate_limit_cache (provider, profile_id, data, fetched_at)
         VALUES ('claude', 'default', $1, $2)",
    )
    .bind(r#"{"buckets":[{"name":"5h","utilization":17}]}"#)
    .bind(now / 1000)
    .execute(&pool)
    .await
    .unwrap();
    for (body, preferred_source) in [
        (report(now + 3, false, 0.0), "direct"),
        (report(now + 2, true, 0.25), "direct"),
        (report(now + 4, true, 38.5), "direct"),
        (report(now + 5, true, 0.25), "external"),
        (report(now + 4, false, 0.0), "external"),
    ] {
        let response = app.clone().oneshot(post(body)).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = app
            .clone()
            .oneshot(request("GET", "/rate-limits", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 16384)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let providers = body["providers"].as_array().unwrap();
        assert_eq!(providers.len(), 4);
        let row = providers
            .iter()
            .find(|row| row["provider"] == "claude" && row["profile_id"] == "default")
            .unwrap();
        assert_eq!(row["source"], preferred_source);
        if preferred_source == "external" {
            assert_eq!(row["captured_at_millis"], now);
            assert_eq!(row["buckets"][0]["remaining_pct"], 0.25);
        } else {
            assert_eq!(row["buckets"][0]["utilization"], 17);
        }
    }
    for (step, (sample, available, captured, remaining)) in [
        (Some(("account-1", 0, 40.0)), true, 0, 40.0),
        (Some(("account-1", -1000, 90.0)), true, 0, 40.0),
        (Some(("account-1", 0, 90.0)), true, 0, 40.0),
        (Some(("account-3", -1000, 80.0)), true, -1000, 80.0),
        (None, false, -1000, 80.0),
        (Some(("account-3", -1000, 80.0)), true, -1000, 80.0),
        (None, false, -1000, 80.0),
        (Some(("account-1", -2000, 30.0)), true, -2000, 30.0),
    ]
    .into_iter()
    .enumerate()
    {
        let mut body = serde_json::json!({
            "provider": "claude",
            "profile_id": "personal",
            "observed_at_millis": now + 10 + step as i64,
            "available": sample.is_some()
        });
        if let Some((source, offset, remaining)) = sample {
            body["source_profile_id"] = source.into();
            body["captured_at_millis"] = (now + offset).into();
            body["windows"] = serde_json::json!([
                {"key": "session", "remaining_pct": remaining, "resets_at_millis": now + 60000}
            ]);
        }
        let response = app.clone().oneshot(post(body)).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT, "step={step}");
        let response = app
            .clone()
            .oneshot(request("GET", "/rate-limits", true))
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 16384)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let row = body["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["provider"] == "claude" && row["profile_id"] == "personal")
            .unwrap();
        assert_eq!(row["available"], available, "step={step} {row}");
        assert_eq!(row["captured_at_millis"], now + captured, "step={step}");
        assert_eq!(row["buckets"][0]["remaining_pct"], remaining, "step={step}");
    }
    assert_ingest_callers(&state, &report(now + 6, false, 0.0)).await;
    pool.close().await;
    fixture.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn tracker_adapter_moves_default_to_an_earlier_sampled_account_pg() {
    use std::os::unix::fs::PermissionsExt;

    let root = crate::config::TestRuntimeRootGuard::new();
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let mut config = crate::config::Config::default();
    config.data.dir = root.path().join("data");
    config.server.auth_token = Some("profile-test-token".into());
    let state = AppState {
        config: Arc::new(config),
        pg_pool: Some(pool.clone()),
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: None,
        cluster_instance_id: None,
    };
    let app = axum::Router::new()
        .nest("/api", compose_api_router(state.clone()))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let service = app
        .clone()
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    let serving = tokio::spawn(async move { axum::serve(listener, service).await });

    let captured = chrono::Utc::now().timestamp_millis();
    let account = |captured: i64, remaining: i64| {
        serde_json::json!({
            "providerId": "claude_code",
            "capturedAtMillis": captured,
            "windows": [{"key": "weekly", "remainingPct": remaining}]
        })
    };
    let snapshot = serde_json::json!({
        "schemaVersion": 1,
        "providers": {"one": account(captured - 1000, 80), "three": account(captured, 0)}
    });
    let scratch = tempfile::tempdir().unwrap();
    let [source, mapping, cswap] =
        ["source", "mapping", "cswap"].map(|name| scratch.path().join(name));
    let mut preferences = plist::Dictionary::new();
    preferences.insert(
        "menubar.lastKnownSnapshot".into(),
        plist::Value::Data(snapshot.to_string().into_bytes()),
    );
    plist::Value::Dictionary(preferences)
        .to_file_xml(&source)
        .unwrap();
    std::fs::write(
        &mapping,
        r#"{"one":["claude","account-1",1],"three":["claude","account-3",3]}"#,
    )
    .unwrap();

    for (active, captured, remaining) in [
        (3, captured, 0.0),
        (1, captured - 1000, 80.0),
        (3, captured, 0.0),
    ] {
        std::fs::write(
            &cswap,
            format!("#!/bin/sh\necho '{{\"active\":{{\"number\":{active}}}}}'\n"),
        )
        .unwrap();
        std::fs::set_permissions(&cswap, std::fs::Permissions::from_mode(0o700)).unwrap();
        let run = tokio::process::Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/scripts/tracker_usage_ingest.py"
            ))
            .arg("--plist")
            .arg(&source)
            .arg("--mapping")
            .arg(&mapping)
            .arg("--cswap")
            .arg(&cswap)
            .args(["--server", &server])
            .output()
            .await
            .unwrap();
        assert!(run.status.success(), "{run:?}");
        let response = app
            .clone()
            .oneshot(request("GET", "/api/rate-limits", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 16384)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let row = body["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["provider"] == "claude" && row["profile_id"] == "default")
            .unwrap();
        assert_eq!(row["source"], "external", "active={active} {row}");
        assert_eq!(row["available"], true, "active={active} {row}");
        assert_eq!(row["captured_at_millis"], captured, "active={active}");
        assert_eq!(row["buckets"][0]["remaining_pct"], remaining);
    }
    serving.abort();
    pool.close().await;
    fixture.drop().await;
}

async fn assert_ingest_callers(state: &AppState, body: &serde_json::Value) {
    const LOCAL: &str = "127.0.0.1:1000";
    for configured in [false, true] {
        let mut state = state.clone();
        Arc::make_mut(&mut state.config).server.auth_token =
            configured.then(|| "profile-test-token".into());
        let app = axum::Router::new()
            .nest("/api", compose_api_router(state.clone()))
            .with_state(state);
        for (peer, header, accepted) in [
            (Some(LOCAL), None, true),
            (Some("[::1]:1000"), Some(("host", "[::1]:8791")), true),
            (Some("100.64.0.5:1000"), None, false),
            (Some("192.0.2.2:1000"), None, false),
            (None, None, false),
            (Some(LOCAL), Some(("forwarded", "for=192.0.2.2")), false),
            (Some(LOCAL), Some(("x-forwarded-for", "192.0.2.2")), false),
            (Some(LOCAL), Some(("referer", "http://localhost/")), false),
            (Some(LOCAL), Some(("sec-fetch-site", "same-origin")), false),
            (Some(LOCAL), Some(("host", "tailnet.example")), false),
            (
                Some(LOCAL),
                Some(("authorization", "Bearer incorrect")),
                false,
            ),
        ] {
            let mut query = ingest_request(body, false);
            *query.uri_mut() = "/api/rate-limits/ingest".parse().unwrap();
            query
                .headers_mut()
                .insert("host", "127.0.0.1:8791".parse().unwrap());
            query
                .extensions_mut()
                .remove::<ConnectInfo<std::net::SocketAddr>>();
            if let Some(peer) = peer {
                query
                    .extensions_mut()
                    .insert(ConnectInfo(peer.parse::<std::net::SocketAddr>().unwrap()));
            }
            if let Some((name, value)) = header {
                query.headers_mut().insert(name, value.parse().unwrap());
            }
            let expected = if accepted {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::UNAUTHORIZED
            };
            assert_eq!(
                app.clone().oneshot(query).await.unwrap().status(),
                expected,
                "configured={configured} peer={peer:?} header={header:?}"
            );
        }
    }
}

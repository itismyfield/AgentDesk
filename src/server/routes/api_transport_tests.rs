use super::*;
use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Request, StatusCode, header},
};
use serde_json::json;
use std::{io::Read, net::SocketAddr};
use tower::ServiceExt;

#[test]
fn quota_contract_projects_local_cli_observations() {
    use super::local_quotas::local_response;
    use crate::services::cswap::{ClaudeAccountsResponse, ClaudeAccountsStatus, CswapError};

    let unknown = serde_json::to_value(local_response(
        "test-node".into(),
        None,
        Err(CswapError::NotInstalled),
        None,
        None,
    ))
    .unwrap();
    for provider in unknown["providers"].as_array().unwrap() {
        assert_eq!(provider["status"], "unavailable");
        assert_eq!(provider["accounts"], json!([]));
    }

    let now = chrono::Utc::now();
    let claude = ClaudeAccountsResponse {
        schema_version: 1,
        status: ClaudeAccountsStatus::UsageDataStale,
        hostname: "test-node".into(),
        instance_id: None,
        fetched_at: now,
        served_at: now,
        cache_ttl_seconds: 60,
        usage_data_stale: true,
        stale_reason: Some("token-fixture".into()),
        active_account_number: Some(3),
        accounts: serde_json::from_value(json!([{
            "number": 3, "active": true, "email": "fixture@example.test",
            "usage": {
                "fiveHour": {"pct": 0, "resetsAt": "2026-12-04T00:00:00Z"},
                "scoped": [{"name": "Fable", "pct": 12.5, "resetsAt": "invalid"}]
            }
        }]))
        .unwrap(),
    };
    let codex = serde_json::from_value(json!([{
        "provider": "openai", "type": "codex", "id": "fixture@example.test", "paused": false,
        "quota": {"shortPercent": 0, "shortWindowSeconds": 18000, "shortResetAt": 1796342400,
            "weeklyResetAt": 0, "updatedAt": 1_796_342_400_000_i64},
        "credits": {"balance": "124.75"}, "label": "token-fixture"
    }]))
    .unwrap();
    let antigravity = serde_json::from_value(json!([{
        "provider": "google-antigravity", "type": "oauth", "id": "fixture-slot", "active": true,
        "quota": {"fiveHourPercent": 0, "weeklyPercent": 0}
    }]))
    .unwrap();
    let response = serde_json::to_value(local_response(
        "test-node".into(),
        Some("fixture-node".into()),
        Ok(claude),
        Some(codex),
        Some(antigravity),
    ))
    .unwrap();
    assert_eq!(response["hostname"], "test-node");
    assert_eq!(response["instance_id"], "fixture-node");
    let providers = response["providers"].as_array().unwrap();
    assert_eq!(providers[0]["status"], "stale");
    let claude = &providers[0]["accounts"][0];
    assert_eq!(claude["slot_id"], "3");
    assert_eq!(claude["label"], "#3");
    assert!(claude["paused"].is_null());
    assert_eq!(
        claude["windows"],
        json!({
            "5h": {"unit":"percent", "used":0.0, "resets_at_kst":"2026-12-04T09:00:00+09:00"},
            "7d": {"unit":"percent", "used":null, "resets_at_kst":null},
            "fable_7d": {"unit":"percent", "used":12.5, "resets_at_kst":null}
        })
    );
    let codex = &providers[1]["accounts"][0];
    assert_eq!(codex["paused"], false);
    assert_eq!(
        codex["windows"]["credits"],
        json!({
            "unit":"credits", "used":null, "balance":124.75, "resets_at_kst":null
        })
    );
    assert_eq!(codex["windows"]["5h"], claude["windows"]["5h"]);
    assert_eq!(codex["windows"]["7d"], claude["windows"]["7d"]);
    assert!(codex["measured_at"].is_string());
    for (entry, name) in providers[2..]
        .iter()
        .zip(["antigravity_claude", "antigravity_gemini"])
    {
        assert_eq!(entry["provider"], name);
        assert_eq!(
            entry["accounts"][0]["windows"]["usage"],
            json!({
                "unit":"percent", "used":null, "resets_at_kst":null
            })
        );
        assert!(entry["accounts"][0]["measured_at"].is_null());
    }
    for private in ["fixture@example.test", "token-fixture", "fixture-slot"] {
        assert!(!response.to_string().contains(private));
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn quota_overview_preserves_reachable_nodes_when_a_peer_fails() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::session_forwarding::loopback_seam::allow_loopback_for_test;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use axum::{Json, response::IntoResponse, routing::get};
    use serde_json::Value;

    const TOKEN: &str = "quota-fixture-token";
    const PATH: &str = "/api/quotas/overview";
    const PRIVATE: &str = "quota-fixture@example.test";

    let fixture = await_within(TestPostgresDb::create(), WAIT_CAP).await;
    let pool = await_within(fixture.connect_and_migrate(), WAIT_CAP).await;
    let measured =
        json!({"unit":"percent", "used":0.0, "resets_at_kst":"2026-12-04T09:00:00+09:00"});
    let unknown = json!({"unit":"percent", "used":null, "resets_at_kst":null});
    let credits = json!({"unit":"credits", "used":null, "balance":124.75, "resets_at_kst":null});
    let healthy = json!({
        "instance_id": "failed-peer", "hostname": PRIVATE, "cli_output": PRIVATE,
        "providers": [
            {"provider":"claude", "status":"stale", "accounts":[{
                "slot_id":"7", "label":PRIVATE, "email":PRIVATE, "active":true,
                "windows":{"5h":measured, "7d":unknown, (PRIVATE):unknown}
            }]},
            {"provider":"codex", "status":"ok", "accounts":[{
                "slot_id":"a".repeat(64), "label":"#1", "paused":false,
                "windows":{"5h":measured, "7d":unknown, "credits":credits}
            }]},
            {"provider":"antigravity_claude", "status":"ok", "accounts":[{
                "slot_id":PRIVATE, "label":PRIVATE, "windows":{"usage":unknown}
            }]},
            {"provider":"antigravity_gemini", "status":"unavailable", "accounts":[]}
        ]
    });
    for (stall, lookup_status, lookup_error) in [
        (false, "unsupported", Value::Null),
        (true, "lookup_failed", json!("timeout")),
    ] {
        let listener = await_within(tokio::net::TcpListener::bind("127.0.0.1:0"), WAIT_CAP)
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let _loopback = allow_loopback_for_test(address);
        let origin = format!("http://{address}");
        let peer_body = healthy.clone();
        let peer = Router::new().route(
            "/api/quotas/local",
            get(move |headers: HeaderMap| {
                let peer_body = peer_body.clone();
                async move {
                    assert_eq!(
                        headers[header::AUTHORIZATION].to_str().unwrap(),
                        format!("Bearer {TOKEN}")
                    );
                    assert_eq!(headers["x-agentdesk-forwarded-by"], "local-node");
                    match headers["x-agentdesk-session-owner"].to_str().unwrap() {
                        "healthy-peer" => Json(peer_body).into_response(),
                        "failed-peer" if stall => std::future::pending().await,
                        "failed-peer" => (StatusCode::NOT_FOUND, PRIVATE).into_response(),
                        id => panic!("unexpected quota request for {id}"),
                    }
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
        let mut state = pg_route_state(pool.clone(), Some(TOKEN));
        state.cluster_instance_id = Some("local-node".into());
        let config = Arc::make_mut(&mut state.config);
        for (id, hostname) in [
            ("local-node", "local-host"),
            ("healthy-peer", "healthy-host"),
            ("failed-peer", "failed-host"),
        ] {
            config.cluster.nodes.insert(
                id.into(),
                crate::config::ClusterNodeConfig {
                    trusted_forward_origin: Some(origin.clone()),
                    allow_private_forwarding: true,
                    allow_insecure_http_forwarding: true,
                    ..Default::default()
                },
            );
            await_within(
                sqlx::query(
                    "INSERT INTO worker_nodes(instance_id,hostname,status,capabilities,last_heartbeat_at)
                     VALUES ($1,$2,'online',$3,NOW())
                     ON CONFLICT (instance_id) DO UPDATE SET capabilities=$3,last_heartbeat_at=NOW()",
                )
                .bind(id)
                .bind(hostname)
                .bind(json!({"agentdesk_api":{"base_url":origin,"node_probe_v1":true}}))
                .execute(&pool),
                WAIT_CAP,
            )
            .await
            .unwrap();
        }
        let app = Router::new().nest("/api", compose_api_router(state.clone()).with_state(state));
        let mut req = request("GET", PATH, "192.0.2.2:1234", "");
        req.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {TOKEN}").parse().unwrap(),
        );
        let response = await_within(app.clone().oneshot(req), WAIT_CAP)
            .await
            .unwrap();
        server.abort();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let unauthorized = await_within(
            app.oneshot(request("GET", PATH, "192.0.2.2:1234", "")),
            WAIT_CAP,
        )
        .await
        .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let bytes = await_within(to_bytes(response.into_body(), 1_000_000), WAIT_CAP)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(!std::str::from_utf8(&bytes).unwrap().contains(PRIVATE));
        assert_eq!(body["registry_status"], "ok");
        let nodes = body["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 3);
        let node = |id: &str| nodes.iter().find(|node| node["instance_id"] == id).unwrap();
        assert_eq!(node("local-node")["lookup_status"], "reached");
        assert_eq!(node("local-node")["providers"].as_array().unwrap().len(), 4);
        let reached = node("healthy-peer");
        assert_eq!(reached["hostname"], "healthy-host");
        assert_eq!(reached["lookup_status"], "reached");
        let providers = &reached["providers"];
        assert_eq!(providers[0]["status"], "stale");
        assert_eq!(providers[0]["accounts"][0]["label"], "#7");
        assert_eq!(
            providers[0]["accounts"][0]["windows"],
            json!({"5h":measured,"7d":unknown})
        );
        assert_eq!(
            providers[1]["accounts"][0]["windows"],
            json!({"5h":measured,"7d":unknown,"credits":credits})
        );
        assert_eq!(providers[2]["accounts"][0]["label"], "#1");
        assert_eq!(
            providers[2]["accounts"][0]["windows"],
            json!({"usage":unknown})
        );
        assert_eq!(providers[3]["status"], "unavailable");
        let failed = node("failed-peer");
        assert_eq!(failed["hostname"], "failed-host");
        assert_eq!(failed["lookup_status"], lookup_status);
        assert_eq!(failed["lookup_error"], lookup_error);
        assert_eq!(failed.get("providers"), Some(&Value::Null));
    }
    await_within(pool.close(), WAIT_CAP).await;
    await_within(fixture.drop(), WAIT_CAP).await;
}

pub(super) fn pg_route_state(pool: sqlx::PgPool, auth_token: Option<&str>) -> AppState {
    let mut config = crate::config::Config::default();
    if let Some(auth_token) = auth_token {
        config.server.auth_token = Some(auth_token.to_owned());
    }
    let broadcast_tx = crate::eventbus::new_broadcast();
    let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());
    AppState {
        pg_pool: Some(pool),
        config: Arc::new(config),
        broadcast_tx,
        batch_buffer,
        health_registry: None,
        cluster_instance_id: None,
    }
}

fn app(root: &std::path::Path, pool: sqlx::PgPool, token: Option<&str>, host: &str) -> Router {
    let mut config = crate::config::Config::default();
    config.server.host = host.into();
    config.server.auth_token = token.map(str::to_owned);
    config.data.dir = root.join("data");
    let state = AppState {
        config: Arc::new(config),
        pg_pool: Some(pool),
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: None,
        cluster_instance_id: None,
    };
    let access = crate::server::dashboard_auth::DashboardAccess::new(&state.config);
    Router::new().nest("/api", api_router_with_dashboard_access(state, access))
}

fn request(method: &str, path: &str, peer: &str, body: &str) -> Request<Body> {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    req
}

#[tokio::test]
async fn runtime_config_patch_merges_and_clears_overrides_without_leaking_pg() {
    use serde_json::Value;

    const PATH: &str = "/api/settings/runtime-config";
    const WARNING: &str = "rateLimitWarningPct";
    const GATE: &str = "dispatchRateLimitGateEnabled";
    const EXPLICIT: &str = "__runtimeConfigExplicitKeys";
    const MARKER: &str = "private-value-marker";
    const UNSUPPORTED: &str = "private-key-marker";

    async fn call(app: &Router, method: &str, body: Value) -> (StatusCode, String) {
        let response = app
            .clone()
            .oneshot(request(method, PATH, "127.0.0.1:12345", &body.to_string()))
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    async fn stored_blob(pool: &sqlx::PgPool) -> Option<Value> {
        sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE key = 'runtime-config'")
            .fetch_optional(pool)
            .await
            .unwrap()
            .map(|value| serde_json::from_str(&value).unwrap())
    }

    let root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let app = app(root.path(), pool.clone(), None, "127.0.0.1");
    assert!(stored_blob(&pool).await.is_none());

    let (warning, gate) = tokio::join!(
        call(&app, "PATCH", json!({(WARNING): 71})),
        call(&app, "PATCH", json!({(GATE): false})),
    );
    let mut snapshots = Vec::new();
    for ((status, raw), (key, value)) in [
        (warning, (WARNING, json!(71))),
        (gate, (GATE, json!(false))),
    ] {
        assert_eq!(status, StatusCode::OK, "{raw}");
        let snapshot: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(snapshot["current"][key], value);
        assert!(snapshot["defaults"][key].is_boolean() || snapshot["defaults"][key].is_number());
        assert!(snapshot["key_metadata"][key]["label_ko"].is_string());
        snapshots.push(snapshot);
    }
    assert!(snapshots.iter().any(|snapshot| {
        snapshot["current"][WARNING] == 71
            && snapshot["current"][GATE] == false
            && snapshot["explicit_keys"] == json!([GATE, WARNING])
    }));

    let merged = json!({(WARNING): 71, (GATE): false, (EXPLICIT): [GATE, WARNING]});
    assert_eq!(stored_blob(&pool).await, Some(merged.clone()));
    for invalid in [
        json!({(WARNING): 12, (UNSUPPORTED): MARKER}),
        json!({(WARNING): 12, (GATE): MARKER}),
        json!({(WARNING): 12, (EXPLICIT): [MARKER]}),
        json!([MARKER]),
    ] {
        let (status, raw) = call(&app, "PATCH", invalid).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!raw.contains(MARKER) && !raw.contains(UNSUPPORTED));
        assert_eq!(stored_blob(&pool).await, Some(merged.clone()));
    }

    for invalid in [
        json!({(WARNING): 12, (UNSUPPORTED): MARKER}),
        json!({(GATE): MARKER}),
    ] {
        let (status, raw) = call(&app, "PUT", invalid).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!raw.contains(MARKER) && !raw.contains(UNSUPPORTED));
        assert_eq!(stored_blob(&pool).await, Some(merged.clone()));
    }

    let (status, raw) = call(&app, "PATCH", json!({(WARNING): null})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        stored_blob(&pool).await,
        Some(json!({(GATE): false, (EXPLICIT): [GATE]}))
    );
    let patched: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(patched["current"][WARNING], patched["defaults"][WARNING]);
    assert_eq!(patched["current"][GATE], false);
    assert_eq!(patched["explicit_keys"], json!([GATE]));
    let (status, raw) = call(&app, "GET", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_str::<Value>(&raw).unwrap(), patched);

    let (status, _) = call(&app, "PUT", json!({(WARNING): 73, (EXPLICIT): []})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        stored_blob(&pool).await,
        Some(json!({(WARNING): 73, (EXPLICIT): []}))
    );

    pool.close().await;
    db.drop().await;
}

#[test]
fn claude_accounts_public_response_omits_raw_identity() {
    use super::claude_accounts_api::{list_response, switch_response};
    use crate::server::ClaudeRateLimitRefreshOutcome;
    use crate::services::cswap::{ClaudeAccountsResponse, ClaudeAccountsStatus, CswapError};
    use axum::Json;

    let email = "private.operator@example.com";
    let secret = "nested-secret-marker";
    let reset = "2026-12-03T09:00:00+09:00";
    let fetched_at = "2026-12-02T23:30:00Z".parse().unwrap();
    let fresh = ClaudeAccountsResponse {
        schema_version: 1,
        status: ClaudeAccountsStatus::Ok,
        hostname: "fixture-node".to_owned(),
        instance_id: None,
        fetched_at,
        served_at: fetched_at,
        cache_ttl_seconds: 60,
        usage_data_stale: false,
        stale_reason: None,
        active_account_number: Some(2),
        accounts: serde_json::from_value(json!([{
            "number": 2,
            "email": email,
            "active": true,
            "usageStatus": "ok",
            "usageFetchedAt": email,
            "metadata": {"private": secret},
            "usage": {
                "fiveHour": {"pct": 0, "resetsAt": reset, "metadata": {"private": secret}},
                "sevenDay": {"pct": 23, "resetsAt": email},
                "7d Fable": {"pct": 64, "resetsAt": reset, "metadata": {"private": secret}},
                "scoped": [{"name": "Sonnet", "pct": 39, "resetsAt": reset, "private": secret}],
                "unapprovedWindow": {"pct": 12, "resetsAt": reset, "private": secret}
            }
        }, {
            "number": 3,
            "active": false,
            "usageStatus": "token_expired"
        }]))
        .unwrap(),
    };
    let stale = ClaudeAccountsResponse {
        status: ClaudeAccountsStatus::UsageDataStale,
        usage_data_stale: true,
        stale_reason: Some(format!("CLI refresh failed for {email} with {secret}")),
        ..fresh.clone()
    };
    let failure = CswapError::CommandFailed {
        status: "exit status: 1".to_owned(),
        stderr: format!("CLI error for {email} with {secret}"),
        stdout: format!("CLI output with {secret}"),
    };
    let cases = [
        ("fresh", Ok(fresh), StatusCode::OK, "ok"),
        ("stale", Ok(stale), StatusCode::OK, "usage_data_stale"),
        (
            "failed",
            Err(failure),
            StatusCode::BAD_GATEWAY,
            "execution_failure",
        ),
    ];
    let mut leaks = Vec::new();
    let responses = cases.map(|(name, input, expected_http, expected_status)| {
        let (http, Json(body)) = list_response(input, "fixture-node".to_owned(), None);
        assert_eq!(http, expected_http, "{name}");
        let body = serde_json::to_value(body).unwrap();
        assert_eq!(body["status"], expected_status, "{name}");
        let serialized = body.to_string();
        if serialized.contains(email) || serialized.contains(secret) {
            leaks.push(name);
        }
        body
    });
    assert!(
        leaks.is_empty(),
        "raw CLI identity or secret exposed in {leaks:?}"
    );

    let [fresh, stale, failure] = responses;
    for body in [&fresh, &stale] {
        let account = &body["accounts"][0];
        assert_eq!(body["activeAccountNumber"], 2);
        assert_eq!(account["number"], 2);
        assert_eq!(account["active"], true);
        assert_eq!(account["label"], "#2");
        assert_eq!(account["usage"]["fiveHour"]["pct"], 0.0);
        assert_eq!(account["usage"]["fiveHour"]["resetsAt"], reset);
        assert_eq!(account["usage"]["sevenDay"]["pct"], 23.0);
        assert!(account["usage"]["sevenDay"]["resetsAt"].is_null());
        assert_eq!(account["usage"]["7d Fable"]["pct"], 64.0);
        assert_eq!(account["usage"]["7d Sonnet"]["pct"], 39.0);
        assert!(account["usage"].get("unapprovedWindow").is_none());
        assert_eq!(body["accounts"][1]["usageStatus"], "token_expired");
    }
    assert_eq!(stale["usageDataStale"], true);
    assert_eq!(stale["staleCode"], "refresh_failed");
    assert_eq!(stale["staleReason"], "Claude usage refresh failed");
    assert_eq!(failure["code"], "execution_failure");
    let (missing_status, missing) =
        list_response(Err(CswapError::NotInstalled), "fixture-node".into(), None);
    let switched = serde_json::from_value(json!({
        "switched": true, "from": {"email": email}, "to": 2,
        "reason": email, "debug": {"identity": secret}
    }))
    .unwrap();
    let (switch_status, switch) = switch_response(
        switched,
        "fixture-node".into(),
        None,
        fetched_at,
        Some(ClaudeRateLimitRefreshOutcome {
            triggered: true,
            dispatch_gate_refreshed: false,
            refreshed_at: None,
            reason: Some("refresh_scheduled"),
            error: Some(email.into()),
        }),
    );

    let missing = serde_json::to_value(missing.0).unwrap();
    for (description, body) in [("missing CLI", &missing), ("switch", &switch.0)] {
        let serialized = body.to_string();
        assert!(
            !serialized.contains(email),
            "{description} contains raw identity"
        );
        assert!(
            !serialized.contains(secret),
            "{description} contains raw CLI data"
        );
    }
    assert_eq!(missing_status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(missing["code"], "not_installed");
    assert_eq!(switch_status, StatusCode::OK);
    assert_eq!(switch["switched"], true);
    assert!(switch["from"].is_null());
    assert_eq!(switch["to"], 2);
    assert_eq!(switch["rateLimitRefresh"]["triggered"], true);
}

#[tokio::test]
async fn search_requires_auth_and_redacts_results_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    sqlx::raw_sql(
        r#"
        INSERT INTO agents (id, name, name_ko) VALUES
            ('search-contract', 'Exact agent', NULL),
            ('search-contract-prefix', 'Prefix agent', NULL),
            ('other-agent', 'Another agent', '이름 search-contract');
        INSERT INTO campaigns (id, revision, document) VALUES
            ('search-campaign', 1, '{"id":"search-campaign","revision":1,
                "title":"search-contract legacy","status":"active"}');
        INSERT INTO routines (id, script_ref, name) VALUES
            ('routine-owner@example.test', 'fixture.js', 'search-contract routine');
        INSERT INTO agents (id, name)
            SELECT 'cap-agent-' || n, 'cap-check agent' FROM generate_series(1, 12) n;
        INSERT INTO campaigns (id, revision, document)
            SELECT id, 1, jsonb_build_object('id', id, 'revision', 1, 'title', 'cap-check legacy')
            FROM (SELECT 'cap-legacy-' || n AS id FROM generate_series(1, 12) n) fixture;
        INSERT INTO routines (id, script_ref, name)
            SELECT 'cap-routine-' || n, 'fixture.js', 'cap-check routine' FROM generate_series(1, 12) n;
        "#,
    )
    .execute(&pool)
    .await
    .unwrap();

    let app = app(root.path(), pool.clone(), Some("fixture-token"), "0.0.0.0");
    let get = async |path: &str, authenticated: bool| {
        let mut req = request("GET", path, "192.168.1.7:1", "");
        if authenticated {
            req.headers_mut().insert(
                header::AUTHORIZATION,
                "Bearer fixture-token".parse().unwrap(),
            );
        }
        app.clone().oneshot(req).await.unwrap()
    };
    let path = "/api/search?q=SEARCH-contract";
    let started = std::time::Instant::now();
    let response = get(path, true).await;
    let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
    assert_eq!(response.status(), StatusCode::OK);
    eprintln!("search fixture first request {elapsed_ms:.2} ms (target 50 ms)");
    let body = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let raw = std::str::from_utf8(&body).unwrap();
    for sensitive in ["routine-owner@example.test"] {
        assert!(!raw.contains(sensitive));
    }
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 5);
    let ids: Vec<_> = results
        .iter()
        .filter(|hit| hit["kind"] == "agent")
        .map(|hit| hit["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["search-contract", "search-contract-prefix", "other-agent"]
    );
    assert_eq!(results[0]["id"], "search-contract");
    for (kind, source, id, title) in [
        (
            "campaign",
            Some("legacy"),
            "search-campaign",
            "search-contract legacy",
        ),
        ("routine", None, "***@***", "search-contract routine"),
    ] {
        assert!(
            results.iter().any(|hit| {
                hit["kind"] == kind
                    && hit["source"].as_str() == source
                    && hit["id"] == id
                    && hit["title"] == title
            }),
            "missing {kind} result"
        );
    }
    assert_eq!(get(path, false).await.status(), StatusCode::UNAUTHORIZED);

    let started = std::time::Instant::now();
    let warm_status = get(path, true).await.status();
    let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
    assert_eq!(warm_status, StatusCode::OK);
    eprintln!("search fixture warm request {elapsed_ms:.2} ms (target 50 ms)");

    for path in ["/api/search?q=%20%20", "/api/search?q=%25_"] {
        let response = get(path, true).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1_000_000).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["results"], json!([]));
    }

    let response = get("/api/search?q=cap-check", true).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 30);
    for kind in ["agent", "campaign", "routine"] {
        assert!(results.iter().filter(|hit| hit["kind"] == kind).count() <= 10);
    }

    let response = get("/api/docs?format=flat", true).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(
        body["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|endpoint| {
                endpoint["path"] == "/api/search"
                    && endpoint["method"] == "GET"
                    && endpoint["params"]["q"]["location"] == "query"
            })
    );

    pool.close().await;
    let response = get(path, true).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["code"], "database");
    fixture.drop().await;
}

#[tokio::test]
async fn session_audit_logs_filters_and_counts_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    sqlx::raw_sql(
        r#"
        INSERT INTO agents (id, name) VALUES ('audit-agent', 'Audit agent');
        INSERT INTO kanban_cards (id, title, assigned_agent_id) VALUES
            ('session-a', 'Audit card', 'audit-agent');
        INSERT INTO audit_logs (entity_type, entity_id, action, actor, timestamp) VALUES
            ('session', 'session-a', 'inject', 'api:operator', '2026-12-04 14:59:58+00'),
            ('session', 'session-a', 'inject', 'api:operator', '2026-12-04 14:59:59+00'),
            ('session', 'session-a', 'inject', 'api:operator', '2026-12-04 15:00:00+00'),
            ('session', 'session-a', 'reset', 'api:operator', '2026-12-04 15:00:01+00'),
            ('session', 'session-b', 'reset', 'api:operator', '2026-12-04 15:00:02+00'),
            ('session', 'session-a', 'reset', 'api:other', '2026-12-04 15:00:03+00'),
            ('kanban_card', 'session-a', 'updated', 'api:operator', '2026-12-04 15:00:04+00');
        "#,
    )
    .execute(&pool)
    .await
    .unwrap();

    let app = app(root.path(), pool.clone(), Some("fixture-token"), "0.0.0.0");
    let get = async |path: &str, authenticated: bool| {
        let mut req = request("GET", path, "192.168.1.7:1", "");
        if authenticated {
            req.headers_mut().insert(
                header::AUTHORIZATION,
                "Bearer fixture-token".parse().unwrap(),
            );
        }
        app.clone().oneshot(req).await.unwrap()
    };
    let read = async |path: &str| {
        let response = get(path, true).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
    };
    let path = "/api/audit-logs?entity=session&entityId=session-a&actor=api%3Aoperator&since=2026-12-04T23:59:59%2B09:00&limit=1";
    assert_eq!(get(path, false).await.status(), StatusCode::UNAUTHORIZED);
    let body = read(path).await;
    assert_eq!(
        body["daily_counts"],
        json!([
            {"date": "2026-12-04", "count": 1},
            {"date": "2026-12-05", "count": 2}
        ])
    );
    assert_eq!(body["logs"].as_array().unwrap().len(), 1);
    assert_eq!(body["logs"][0]["entity_type"], "session");
    assert_eq!(body["logs"][0]["entity_id"], "session-a");
    assert_eq!(body["logs"][0]["actor"], "api:operator");
    assert_eq!(body["logs"][0]["action"], "reset");

    let response = get(
        "/api/audit-logs?entity=session&since=2026-12-04T23:59:59",
        true,
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let body =
        read("/api/audit-logs?entityType=kanban_card&entityId=session-a&agentId=audit-agent").await;
    assert_eq!(body["logs"].as_array().unwrap().len(), 1);
    assert_eq!(body["logs"][0]["entity_type"], "kanban_card");
    assert_eq!(body["logs"][0]["card_title"], "Audit card");
    assert_eq!(body["logs"][0]["card_assigned_agent_id"], "audit-agent");
    assert!(body["logs"][0].get("decision_trace").is_none());
    super::agents_input_result::tests::assert_intake_routing_audit(&pool, &app).await;
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn tailnet_read_and_control_route_matrix_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let reads = [
        "/api/health/detail",
        "/api/doctor/startup/latest",
        "/api/message-outbox/failed?ids=1",
    ];
    // Valid extractor bodies let each request reach the handler's access gate.
    let controls = [
        (
            "/api/doctor/stale-mailbox/repair",
            "{}",
            StatusCode::BAD_REQUEST,
        ),
        ("/api/discord/send", "{}", StatusCode::SERVICE_UNAVAILABLE),
        (
            "/api/discord/send-to-agent",
            "{}",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            "/api/discord/bot-tokens/reload",
            "{}",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            "/api/message-outbox/failed/redrive",
            r#"{"ids":[],"idempotency_key":"fixture","reason":"fixture","dry_run":true}"#,
            StatusCode::BAD_REQUEST,
        ),
    ];
    let mut failures = Vec::new();
    for token in [None, Some(""), Some("fixture-token")] {
        let app = app(root.path(), pool.clone(), token, "0.0.0.0");
        for (peer, read_allowed, local) in [
            ("100.64.0.0:1", true, false),
            ("100.127.255.255:1", true, false),
            ("[fd7a:115c:a1e0::7]:1", true, false),
            ("[::ffff:100.64.0.7]:1", true, false),
            ("[fd7a:115c:a1e0::7%1]:1", false, false),
            ("[::ffff:100.64.0.7%1]:1", false, false),
            ("100.63.255.255:1", false, false),
            ("100.128.0.0:1", false, false),
            ("192.168.1.7:1", false, false),
            ("10.1.2.3:1", false, false),
            ("[fd00::7]:1", false, false),
            ("127.0.0.1:1", true, true),
            ("[::1]:1", true, true),
        ] {
            for bearer in [None, Some("fixture-token"), Some("wrong")] {
                let configured = token.is_some_and(|token| !token.is_empty());
                let authenticated = !configured || bearer == token;
                for (method, path, body, allowed, status) in reads
                    .iter()
                    .map(|path| ("GET", *path, "", read_allowed, StatusCode::OK))
                    .chain(controls.iter().map(|(path, body, status)| {
                        ("POST", *path, *body, local || configured, *status)
                    }))
                {
                    let mut req = request(method, path, peer, body);
                    // Spoofed forwarding headers must never turn a LAN/scoped peer into tailnet.
                    req.headers_mut()
                        .insert("x-forwarded-for", "100.64.0.7".parse().unwrap());
                    req.headers_mut()
                        .insert("forwarded", "for=100.64.0.7".parse().unwrap());
                    if let Some(bearer) = bearer {
                        req.headers_mut().insert(
                            header::AUTHORIZATION,
                            format!("Bearer {bearer}").parse().unwrap(),
                        );
                    }
                    let expected = if !authenticated {
                        StatusCode::UNAUTHORIZED
                    } else if allowed || configured {
                        status
                    } else {
                        StatusCode::FORBIDDEN
                    };
                    let response = app.clone().oneshot(req).await.unwrap();
                    if response.status() != expected {
                        failures.push(format!("token={token:?} bearer={bearer:?} {peer} {method} {path}: {} != {expected}", response.status()));
                    }
                }
            }
        }
    }
    // A loopback bind retains the pre-existing read-access exception.
    let app = app(root.path(), pool.clone(), None, "127.0.0.1");
    for path in reads {
        let response = app
            .clone()
            .oneshot(request("GET", path, "192.168.1.7:1", ""))
            .await
            .unwrap();
        if response.status() != StatusCode::OK {
            failures.push(format!("loopback bind {path}: {}", response.status()));
        }
    }
    drop(app);
    pool.close().await;
    fixture.drop().await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

async fn get(
    app: &Router,
    path: &str,
    encoding: &str,
    tag: Option<&str>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut req = request("GET", path, "127.0.0.1:1", "");
    req.headers_mut()
        .insert(header::ACCEPT_ENCODING, encoding.parse().unwrap());
    if let Some(tag) = tag {
        req.headers_mut()
            .insert(header::IF_NONE_MATCH, tag.parse().unwrap());
    }
    let response = app.clone().oneshot(req).await.unwrap();
    let (parts, body) = response.into_parts();
    (
        parts.status,
        parts.headers,
        to_bytes(body, 1_000_000).await.unwrap().to_vec(),
    )
}

fn varies_encoding(headers: &HeaderMap) -> bool {
    headers.get_all(header::VARY).iter().any(|value| {
        value
            .to_str()
            .unwrap()
            .split(',')
            .any(|name| name.trim().eq_ignore_ascii_case("accept-encoding"))
    })
}

#[tokio::test]
async fn api_gzip_sse_and_conditional_response_matrix_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(root.path(), pool.clone(), None, "0.0.0.0");
    let mut create = request(
        "POST",
        "/api/campaigns",
        "127.0.0.1:1",
        &json!({"id":"transport", "title":"Transport", "status":"active", "round":1, "nodes":[]})
            .to_string(),
    );
    create
        .headers_mut()
        .insert(header::AUTHORIZATION, "Bearer unused".parse().unwrap());
    assert_eq!(
        app.clone().oneshot(create).await.unwrap().status(),
        StatusCode::CREATED
    );
    for path in ["/api/campaigns/transport", "/api/doctor/startup/latest"] {
        let (status, plain_headers, plain) = get(&app, path, "identity", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!plain_headers.contains_key(header::CONTENT_ENCODING));
        let (status, headers, compressed) = get(&app, path, "gzip", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers
                .get(header::CONTENT_ENCODING)
                .map(|v| v.to_str().unwrap()),
            Some("gzip"),
            "{path}"
        );
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(compressed.as_slice())
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded, plain, "{path}");
        assert!(varies_encoding(&headers));
        assert!(varies_encoding(&plain_headers));
        if let Some(tag) = headers.get(header::ETAG) {
            let tag = tag.to_str().unwrap();
            assert!(tag.starts_with("W/\""));
            assert_eq!(plain_headers[header::ETAG], tag);
            for candidate in [
                tag.to_owned(),
                tag.trim_start_matches("W/").to_owned(),
                format!("\"other\", {tag}"),
                "*".into(),
            ] {
                for encoding in ["gzip", "identity"] {
                    let (status, headers, bytes) =
                        get(&app, path, encoding, Some(&candidate)).await;
                    assert_eq!(status, StatusCode::NOT_MODIFIED);
                    assert!(bytes.is_empty());
                    assert_eq!(headers[header::ETAG], tag);
                    assert!(!headers.contains_key(header::CONTENT_ENCODING));
                    assert!(varies_encoding(&headers));
                }
            }
        }
    }
    // No API handler currently emits SSE; exercise its streaming body with the same default layer.
    let stream = Router::new()
        .route(
            "/sse",
            axum::routing::get(|| async {
                axum::response::Sse::new(futures::stream::iter([
                    Ok::<_, std::convert::Infallible>(
                        axum::response::sse::Event::default().data("event".repeat(100)),
                    ),
                ]))
            }),
        )
        .layer(tower_http::compression::CompressionLayer::new());
    let (status, headers, bytes) = get(&stream, "/sse", "gzip", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!headers.contains_key(header::CONTENT_ENCODING));
    assert!(bytes.starts_with(b"data: "));
    drop(app);
    pool.close().await;
    fixture.drop().await;
}

/// `GET /api/telemetry/latency-range` aggregation contract.
mod telemetry_latency_range {
    use chrono::{DateTime, Duration, Utc};
    use serde_json::Value;
    use sqlx::PgPool;

    use crate::db::dispatch_test_db::DispatchPostgresTestDb;
    use crate::server::routes::telemetry_latency::{
        LatencyRangeResponse, LatencyScope, LatencyWindow, load_latency_range,
        load_latency_range_observed,
    };

    async fn insert_turn(
        pool: &PgPool,
        turn_id: &str,
        agent_id: &str,
        channel_id: &str,
        finished_at: DateTime<Utc>,
        duration_ms: Option<i64>,
    ) {
        sqlx::query(
            "INSERT INTO turns (turn_id, channel_id, agent_id, started_at, finished_at, duration_ms)
             VALUES ($1, $2, $3, $4, $4, $5)",
        )
        .bind(turn_id)
        .bind(channel_id)
        .bind(agent_id)
        .bind(finished_at)
        .bind(duration_ms)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn insert_event(
        pool: &PgPool,
        event_type: &str,
        channel_id: &str,
        turn_id: Option<&str>,
        created_at: DateTime<Utc>,
        payload: Value,
    ) {
        sqlx::query(
            "INSERT INTO observability_events (event_type, channel_id, turn_id, payload_json, created_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(event_type)
        .bind(channel_id)
        .bind(turn_id)
        .bind(payload)
        .bind(created_at)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn relay_event(
        pool: &PgPool,
        channel_id: &str,
        turn_id: Option<&str>,
        at: DateTime<Utc>,
        ms: i64,
    ) {
        let payload = serde_json::json!({ "turn_start_to_first_relay_ms": ms });
        insert_event(
            pool,
            "bridge_latency_spans",
            channel_id,
            turn_id,
            at,
            payload,
        )
        .await;
    }

    async fn load(
        pool: &PgPool,
        window: LatencyWindow,
        scope: LatencyScope,
        agent_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Value {
        let body: LatencyRangeResponse =
            load_latency_range(pool, window, scope, agent_id.map(str::to_string), now)
                .await
                .unwrap();
        serde_json::to_value(body).unwrap()
    }

    fn total_count(body: &Value) -> i64 {
        body["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|bucket| bucket["count"].as_i64().unwrap())
            .sum()
    }

    #[tokio::test]
    async fn turn_latency_range_uses_completed_duration_buckets_pg() {
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use chrono::DurationRound;

        await_within(
            async {
                let root = crate::config::TestRuntimeRootGuard::new();
                let db =
                    DispatchPostgresTestDb::create("agentdesk_turn_latency", "turn latency range")
                        .await;
                let pool = db.connect_and_migrate().await;
                let app = super::app(root.path(), pool.clone(), None, "0.0.0.0");
                let hour = Duration::hours(1);
                let tick = Duration::microseconds(1);
                let anchor = Utc::now().duration_trunc(hour).unwrap();
                let week_start = anchor - hour * 168;
                let day_start = anchor - hour * 24;
                let shared_hour = anchor - hour * 3;
                for (id, agent, finished, ms) in [
                    ("before-week", "alpha", week_start - tick, Some(8000)),
                    ("week-start", "alpha", week_start, Some(700)),
                    ("before-day", "beta", day_start - tick, Some(600)),
                    ("day-start", "alpha", day_start, Some(500)),
                    ("alpha-first", "alpha", shared_hour, Some(100)),
                    ("alpha-last", "alpha", shared_hour + hour - tick, Some(250)),
                    ("beta", "beta", shared_hour + hour - tick, Some(400)),
                    ("missing", "alpha", shared_hour + hour, None),
                    ("negative", "beta", shared_hour + hour, Some(-1)),
                    ("before-end", "beta", anchor - tick, Some(0)),
                    ("at-end", "alpha", anchor, Some(9000)),
                    ("next-hour", "alpha", anchor + hour, Some(10000)),
                ] {
                    insert_turn(&pool, id, agent, "123", finished, ms).await;
                }

                for (window, hours, agent) in [
                    ("7d", 168, None),
                    ("24h", 24, None),
                    ("24h", 24, Some("alpha")),
                ] {
                    let mut path =
                        format!("/api/telemetry/latency-range?scope=turn&window={window}");
                    if let Some(agent) = agent {
                        path.push_str(&format!("&agent_id={agent}"));
                    }
                    let (status, _, bytes) = super::get(&app, &path, "identity", None).await;
                    assert_eq!(status, super::StatusCode::OK, "{path}");
                    let body: Value = serde_json::from_slice(&bytes).unwrap();
                    assert_eq!(
                        body["bucket_ms"], 3_600_000,
                        "{path} should use hourly buckets"
                    );
                    assert_eq!(body["scope"], "turn");
                    assert_eq!(body["timezone"], "Asia/Seoul");
                    assert_eq!(body["target_ms"], 60_000);
                    assert_eq!(body["agent_id"], serde_json::json!(agent));
                    assert_eq!(body["window"], window);
                    let as_of: DateTime<Utc> =
                        serde_json::from_value(body["as_of"].clone()).unwrap();
                    let end = as_of.duration_trunc(hour).unwrap();
                    // The requests may cross into the next hour after the rows are seeded.
                    assert!(end == anchor || end == anchor + hour);
                    let start = end - hour * hours;
                    assert_eq!(body["window_start"], serde_json::json!(start));
                    assert_eq!(body["window_end"], serde_json::json!(end));
                    let buckets = body["buckets"].as_array().unwrap();
                    assert_eq!(buckets.len(), hours as usize);
                    for (index, bucket) in buckets.iter().enumerate() {
                        let at = start + hour * index as i32;
                        let single = |ms: i64| (1, Some(ms as f64), Some(ms as f64), Some(ms));
                        let (count, p50, p95, max) = match at {
                            at if at == week_start => single(700),
                            at if at == day_start - hour && agent.is_none() => single(600),
                            at if at == day_start => single(500),
                            at if at == shared_hour && agent.is_none() => {
                                (3, Some(250.0), Some(385.0), Some(400))
                            }
                            at if at == shared_hour => (2, Some(175.0), Some(242.5), Some(250)),
                            at if at == anchor - hour && agent.is_none() => single(0),
                            at if at == anchor => single(9000),
                            _ => (0, None, None, None),
                        };
                        let expected = serde_json::json!({
                            "bucket_start": at, "count": count,
                            "p50_ms": p50, "p95_ms": p95, "max_ms": max,
                        });
                        assert_eq!(*bucket, expected, "{path} bucket {index}");
                    }
                }

                let protected =
                    super::app(root.path(), pool.clone(), Some("fixture-token"), "0.0.0.0");
                for (router, scope, expected) in [
                    (&app, "unsupported", super::StatusCode::BAD_REQUEST),
                    (&protected, "turn", super::StatusCode::UNAUTHORIZED),
                ] {
                    let path = format!("/api/telemetry/latency-range?scope={scope}&window=24h");
                    let (status, _, _) = super::get(router, &path, "identity", None).await;
                    assert_eq!(status, expected);
                }

                drop(protected);
                drop(app);
                pool.close().await;
                db.drop().await;
            },
            WAIT_CAP,
        )
        .await;
    }

    /// Relay samples stay with the emitting turn's agent when another agent reuses the channel.
    #[tokio::test]
    async fn latency_range_contract_buckets_percentiles_and_filters_pg() {
        let Some(db) = DispatchPostgresTestDb::try_create(
            "agentdesk_latency_range",
            "telemetry latency-range contract",
        )
        .await
        else {
            eprintln!("SOFT-SKIP: telemetry latency-range contract requires PostgreSQL");
            return;
        };
        let pool = db.connect_and_migrate().await;
        let now: DateTime<Utc> = "2026-12-03T10:30:00Z".parse().unwrap();

        // discord_relay: channel 111 is reused by a1 then a2; attribution follows turn_id.
        for (turn_id, agent_id) in [
            ("r-a1-1", "a1"),
            ("r-a1-2", "a1"),
            ("r-a1-3", "a1"),
            ("r-a2", "a2"),
        ] {
            insert_turn(
                &pool,
                turn_id,
                agent_id,
                "111",
                now - Duration::minutes(20),
                None,
            )
            .await;
        }
        let relay_at = now - Duration::minutes(10);
        relay_event(&pool, "111", Some("r-a1-1"), relay_at, 200).await;
        relay_event(&pool, "111", Some("r-a1-2"), relay_at, 400).await;
        relay_event(&pool, "333", Some("r-a1-3"), relay_at, 600).await;
        relay_event(&pool, "111", Some("r-a2"), relay_at, 90_000).await;
        // Legacy rows (pre turn_id stamping) attribute through the turn whose run
        // covers them in that channel: 444 was a2's hours earlier, a1's now.

        // In 555, a1 finished just before the row was flushed and a2 started
        // right after: both could have emitted it, so it stays unattributed.
        let ms = Duration::milliseconds;
        for (turn_id, agent_id, channel, started, finished) in [
            (
                "legacy-a2",
                "a2",
                "444",
                now - Duration::hours(3),
                now - Duration::minutes(170),
            ),
            (
                "legacy-a1",
                "a1",
                "444",
                now - Duration::minutes(30),
                now - Duration::minutes(5),
            ),
            (
                "adjacent-a1",
                "a1",
                "555",
                relay_at - Duration::minutes(2),
                relay_at - ms(700),
            ),
            (
                "adjacent-a2",
                "a2",
                "555",
                relay_at - ms(600),
                relay_at + Duration::seconds(19),
            ),
        ] {
            sqlx::query(
                "INSERT INTO turns (turn_id, channel_id, agent_id, started_at, finished_at)
                 VALUES ($1, $5, $2, $3, $4)",
            )
            .bind(turn_id)
            .bind(agent_id)
            .bind(started)
            .bind(finished)
            .bind(channel)
            .execute(&pool)
            .await
            .unwrap();
        }
        relay_event(&pool, "444", None, relay_at, 300).await;
        relay_event(&pool, "555", None, relay_at, 700).await;
        // No turn covers this legacy row: counted only unfiltered.
        relay_event(&pool, "111", None, relay_at, 50).await;
        insert_event(
            &pool,
            "bridge_latency_spans",
            "111",
            Some("r-a1-1"),
            relay_at,
            serde_json::json!({ "turn_start_to_first_relay_ms": null, "turn_start_to_first_output_ms": 5 }),
        )
        .await;
        insert_event(
            &pool,
            "relay_delivery",
            "111",
            Some("r-a1-1"),
            relay_at,
            serde_json::json!({ "turn_start_to_first_relay_ms": 1 }),
        )
        .await;

        let relay = load(
            &pool,
            LatencyWindow::Day,
            LatencyScope::DiscordRelay,
            None,
            now,
        )
        .await;
        assert_eq!(relay["target_ms"], 30_000);
        assert_eq!(relay["scope"], "discord_relay");
        assert_eq!(relay["source"], "turn_bridge.turn_start_to_first_relay_ms");
        assert_eq!(relay["buckets"][24]["count"], 7);
        // 111's legacy row has no candidate turn and 555's has two agents.
        assert_eq!(relay["unattributed_count"], 2);
        assert_eq!(relay["buckets"][24]["max_ms"], 90_000);
        let relay_a1 = load(
            &pool,
            LatencyWindow::Day,
            LatencyScope::DiscordRelay,
            Some("a1"),
            now,
        )
        .await;
        assert_eq!(relay_a1["buckets"][24]["count"], 4);
        assert_eq!(relay_a1["unattributed_count"], 2);
        assert_eq!(relay_a1["buckets"][24]["p50_ms"], 350);
        assert_eq!(relay_a1["buckets"][24]["max_ms"], 600);
        let relay_a2 = load(
            &pool,
            LatencyWindow::Day,
            LatencyScope::DiscordRelay,
            Some("a2"),
            now,
        )
        .await;
        assert_eq!(total_count(&relay_a2), 1);
        assert_eq!(relay_a2["buckets"][24]["p50_ms"], 90_000);

        pool.close().await;
        db.drop().await;
    }

    /// Retention may delete a legacy relay row between the bucket read and the
    /// unattributed count; one response must still describe one snapshot.
    #[tokio::test]
    async fn latency_range_unattributed_count_matches_buckets_across_retention_pg() {
        let Some(db) = DispatchPostgresTestDb::try_create(
            "agentdesk_latency_range_snapshot",
            "telemetry latency-range snapshot",
        )
        .await
        else {
            eprintln!("SOFT-SKIP: telemetry latency-range snapshot requires PostgreSQL");
            return;
        };
        // The open snapshot holds one connection while the sweep commits on another.
        let pool = db.connect_and_migrate_with_max_connections(2).await;
        let now: DateTime<Utc> = "2026-12-03T10:30:00Z".parse().unwrap();
        relay_event(&pool, "999", None, now - Duration::days(2), 400).await;

        let sweeper = pool.clone();
        let racing = load_latency_range_observed(
            &pool,
            LatencyWindow::Week,
            LatencyScope::DiscordRelay,
            None,
            now,
            move || async move {
                sqlx::query("DELETE FROM observability_events WHERE created_at < $1")
                    .bind(now - Duration::days(1))
                    .execute(&sweeper)
                    .await
                    .unwrap();
            },
        )
        .await
        .unwrap();
        let racing = serde_json::to_value(racing).unwrap();
        assert_eq!(
            (total_count(&racing), racing["unattributed_count"].clone()),
            (1, Value::from(1))
        );

        let after = load(
            &pool,
            LatencyWindow::Week,
            LatencyScope::DiscordRelay,
            None,
            now,
        )
        .await;
        assert_eq!(
            (total_count(&after), after["unattributed_count"].clone()),
            (0, Value::from(0))
        );

        pool.close().await;
        db.drop().await;
    }
}

/// Route contract without Postgres: every case pins the status and the whole JSON body.
mod pg_less_contracts {
    use super::*;
    use serde_json::Value;

    struct PgLess {
        _root: tempfile::TempDir,
        router: Router,
    }

    fn pg_less() -> PgLess {
        let root = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        config.data.dir = root.path().join("data");
        let state = AppState {
            config: Arc::new(config),
            pg_pool: None,
            broadcast_tx: crate::eventbus::new_broadcast(),
            batch_buffer: Default::default(),
            health_registry: None,
            cluster_instance_id: None,
        };
        let access = crate::server::dashboard_auth::DashboardAccess::new(&state.config);
        let router = Router::new().nest("/api", api_router_with_dashboard_access(state, access));
        PgLess {
            _root: root,
            router,
        }
    }

    async fn call(router: &Router, method: &str, path: &str, body: &str) -> (StatusCode, Value) {
        let response = router
            .clone()
            .oneshot(request(method, path, "127.0.0.1:12345", body))
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn health_detail_counts_only_matched_route_templates() {
        let app = pg_less();
        let detail = "/api/health/detail";
        let route = "/api/campaigns/{id}/nodes/{node_id}";
        let (_, before) = call(&app.router, "GET", detail, "").await;
        let requests = [
            (
                "GET",
                "/api/campaigns/private-a/nodes/private-b?q=private-c",
            ),
            ("GET", "/api/campaigns/private-d/nodes/private-e"),
            ("PATCH", "/api/campaigns/private-f/nodes/private-g"),
        ];
        for (method, path) in requests {
            let (status, _) = call(&app.router, method, path, r#"{"expected_revision":1}"#).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{method} {path}");
        }
        let (status, _) = call(&app.router, "GET", "/api/private-unknown", "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (_, after) = call(&app.router, "GET", detail, "").await;
        let counts = after["route_calls"].as_object().unwrap();
        let previous = before["route_calls"][route].as_u64().unwrap_or(0);
        let current = counts.get(route).and_then(Value::as_u64).unwrap_or(0);
        assert!(
            current >= previous + requests.len() as u64,
            "{route}: {previous} -> {current}"
        );
        assert!(
            counts
                .keys()
                .all(|path| !path.contains("private-") && !path.contains('?'))
        );
        let (_, public) = call(&app.router, "GET", "/api/health", "").await;
        assert!(public.get("route_calls").is_none());
    }

    async fn assert_cases(cases: Vec<(&str, &str, &str, StatusCode, Value)>) {
        let app = pg_less();
        let mut mismatches = Vec::new();
        for (method, path, body, status, expected) in cases {
            let actual = call(&app.router, method, path, body).await;
            if actual != (status, expected.clone()) {
                mismatches.push(format!(
                    "{method} {path}: expected {status} {expected}, got {} {}",
                    actual.0, actual.1
                ));
            }
        }
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    }

    fn pool_503() -> Value {
        json!({"error": "postgres pool unavailable"})
    }

    fn app_error(error: &str, code: &str) -> Value {
        json!({"error": error, "code": code, "context": {}})
    }

    #[tokio::test]
    async fn pg_less_simple_error_bodies() {
        use StatusCode as S;
        assert_cases(vec![
            ("GET", "/api/maintenance/jobs", "", S::SERVICE_UNAVAILABLE, pool_503()),
            ("GET", "/api/home/kpi-trends", "", S::SERVICE_UNAVAILABLE, pool_503()),
            ("GET", "/api/prompt-manifest/retention", "", S::SERVICE_UNAVAILABLE, pool_503()),
            (
                "POST",
                "/api/sessions/s-1/resume-previous",
                "{}",
                S::INTERNAL_SERVER_ERROR,
                pool_503(),
            ),
            (
                "GET",
                "/api/session-termination-events",
                "",
                S::OK,
                json!({"error": "PostgreSQL pool unavailable for termination events", "events": []}),
            ),
            (
                "GET",
                "/api/github-issues",
                "",
                S::OK,
                json!({"issues": [], "repo": "", "error": "query param 'repo' is required"}),
            ),
            (
                "POST",
                "/api/channels/870000000000000001/monitoring",
                r#"{"key":" ","description":"d"}"#,
                S::BAD_REQUEST,
                json!({"status": "error", "error": "key is required"}),
            ),
            (
                "POST",
                "/api/channels/870000000000000001/monitoring",
                r#"{"key":"k","description":" "}"#,
                S::BAD_REQUEST,
                json!({"status": "error", "error": "description is required"}),
            ),
            (
                "GET",
                "/api/channels/870000000000000001/monitoring",
                "",
                S::OK,
                json!({"status": "ok", "active_count": 0, "entries": []}),
            ),
            (
                "POST",
                "/api/decision",
                "{",
                S::BAD_REQUEST,
                json!({"error": "decision_no_answer", "reason": "invalid_request"}),
            ),
            ("GET", "/api/discord/bindings", "", S::OK, json!({"bindings": []})),
            ("POST", "/api/discord/send-dm", "{}", S::NOT_FOUND, Value::Null),
        ])
        .await;
    }

    #[tokio::test]
    async fn pg_less_app_error_bodies() {
        use StatusCode as S;
        let pool = || app_error("postgres pool unavailable", "config");
        assert_cases(vec![
            ("GET", "/api/stats", "", S::SERVICE_UNAVAILABLE, pool()),
            ("GET", "/api/messages", "", S::SERVICE_UNAVAILABLE, pool()),
            (
                "POST",
                "/api/messages",
                r#"{"receiver_type":"agent","content":"c"}"#,
                S::SERVICE_UNAVAILABLE,
                pool(),
            ),
            (
                "GET",
                "/api/agents/a-1/prompt-audit",
                "",
                S::SERVICE_UNAVAILABLE,
                pool(),
            ),
            (
                "GET",
                "/api/agents/a-1/anchors",
                "",
                S::SERVICE_UNAVAILABLE,
                pool(),
            ),
            (
                "GET",
                "/api/search?q=x",
                "",
                S::INTERNAL_SERVER_ERROR,
                app_error("search database unavailable", "database"),
            ),
            (
                "GET",
                "/api/agents/a-1/session-evidence",
                "",
                S::INTERNAL_SERVER_ERROR,
                app_error("postgres required", "internal"),
            ),
            (
                "POST",
                "/api/sessions/s-1/reconcile-stale-turn",
                "",
                S::INTERNAL_SERVER_ERROR,
                app_error("Postgres pool unavailable", "database"),
            ),
            (
                "GET",
                "/api/discord/channels/x/messages",
                "",
                S::BAD_REQUEST,
                app_error("invalid channel id", "validation"),
            ),
            (
                "GET",
                "/api/channels/x/watcher-state",
                "",
                S::BAD_REQUEST,
                app_error(
                    "channel_id must be a numeric Discord channel ID",
                    "validation",
                ),
            ),
            (
                "GET",
                "/api/channels/1/watcher-state",
                "",
                S::SERVICE_UNAVAILABLE,
                app_error("health registry unavailable in this runtime", "config"),
            ),
        ])
        .await;
    }

    #[tokio::test]
    async fn pg_less_human_input_reads_keep_ok_false_shape() {
        use StatusCode as S;
        let fail = |error: &str| json!({"ok": false, "error": error});
        assert_cases(vec![
            (
                "GET",
                "/api/decisions/00000000-0000-0000-0000-000000000001",
                "",
                S::SERVICE_UNAVAILABLE,
                fail("postgres pool unavailable"),
            ),
            (
                "GET",
                "/api/agents/a-1/input-result",
                "",
                S::BAD_REQUEST,
                fail("origin_id_required"),
            ),
            (
                "GET",
                &format!(
                    "/api/agents/a-1/input-result?origin_id={}",
                    "o".repeat(1024)
                ),
                "",
                S::BAD_REQUEST,
                fail("origin_id_too_long"),
            ),
            (
                "GET",
                "/api/agents/a-1/input-result?origin_id=o-1",
                "",
                S::SERVICE_UNAVAILABLE,
                fail("postgres pool unavailable"),
            ),
        ])
        .await;
    }

    #[tokio::test]
    async fn pg_less_turn_entry_refusals_keep_ok_false_shape() {
        use StatusCode as S;
        let fail = |error: &str| json!({"ok": false, "error": error});
        assert_cases(vec![
            (
                "POST",
                "/api/agents/a-1/turn/start",
                r#"{"prompt":" "}"#,
                S::BAD_REQUEST,
                fail("prompt is required"),
            ),
            (
                "POST",
                "/api/agents/a-1/turn/start",
                r#"{"prompt":"p","origin_id":"dlg:x"}"#,
                S::BAD_REQUEST,
                fail("origin_id_reserved"),
            ),
            (
                "POST",
                "/api/agents/a-1/turn/start",
                r#"{"prompt":"p","source":"decision"}"#,
                S::BAD_REQUEST,
                fail("decision_source_not_allowed"),
            ),
            (
                "POST",
                "/api/agents/a-1/handoff",
                r#"{"from_agent_id":"a-0","prompt":"p","source":"decision"}"#,
                S::BAD_REQUEST,
                fail("decision_source_not_allowed"),
            ),
            (
                "POST",
                "/api/agents/a-1/turn/deliver",
                "{",
                S::BAD_REQUEST,
                fail("invalid_body"),
            ),
            (
                "POST",
                "/api/agents/a-1/turn/deliver",
                r#"{"text":" ","author_discord_user_id":"1"}"#,
                S::BAD_REQUEST,
                fail("text_required"),
            ),
            (
                "POST",
                "/api/agents/a-1/turn/deliver",
                r#"{"text":"t","author_discord_user_id":"1","origin_id":"dlg:x"}"#,
                S::BAD_REQUEST,
                fail("origin_id_reserved"),
            ),
        ])
        .await;
    }

    #[tokio::test]
    async fn secretary_worker_handoff_checks_caller_and_exact_parent_context() {
        let app = pg_less();
        let url = "/api/agents/sec/handoff";
        let worker = json!({
            "from_agent_id": "sec", "prompt": "plan a test",
            "delegation": true, "thread_parent_id": "700001", "origin_id": "test-task",
        });
        for (peer, parent, from, delegated, forwarded, code, reason) in [
            (
                "127.0.0.1:4310",
                "700001",
                "sec",
                true,
                false,
                StatusCode::SERVICE_UNAVAILABLE,
                "postgres pool unavailable",
            ),
            (
                "127.0.0.1:4310",
                "700002",
                "sec",
                true,
                false,
                StatusCode::FORBIDDEN,
                "thread_worker_context_mismatch",
            ),
            (
                "127.0.0.1:4310",
                "700001",
                "other",
                true,
                false,
                StatusCode::FORBIDDEN,
                "thread_worker_context_mismatch",
            ),
            (
                "127.0.0.1:4310",
                "700001",
                "sec",
                false,
                false,
                StatusCode::FORBIDDEN,
                "thread_worker_context_mismatch",
            ),
            (
                "127.0.0.1:4310",
                "700001",
                "sec",
                true,
                true,
                StatusCode::FORBIDDEN,
                "caller_not_allowed",
            ),
        ] {
            let mut body = worker.clone();
            body["from_agent_id"] = json!(from);
            body["delegation"] = json!(delegated);
            let mut req = request("POST", url, peer, &body.to_string());
            req.headers_mut()
                .insert("x-channel-id", parent.parse().unwrap());
            if forwarded {
                req.headers_mut()
                    .insert("x-forwarded-for", "192.0.2.10".parse().unwrap());
            }
            let response = app.router.clone().oneshot(req).await.unwrap();
            assert_eq!(response.status(), code);
            let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
            let answer: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(answer["error"], reason);
        }
        let (status, body) = call(
            &app.router,
            "POST",
            url,
            r#"{"from_agent_id":"other","prompt":"ordinary handoff","delegation":true}"#,
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["error"], "postgres pool unavailable");
    }

    #[tokio::test]
    async fn pg_less_docs_and_cron_bodies() {
        use StatusCode as S;
        assert_cases(vec![
            ("GET", "/api/cron-jobs", "", S::OK, json!({"jobs":[]})),
            ("GET", "/api/agents/a-1/cron", "", S::OK, json!({"jobs":[]})),
            (
                "GET",
                "/api/docs/no-such-segment",
                "",
                S::NOT_FOUND,
                json!({"error": "unknown docs group or category: no-such-segment"}),
            ),
            (
                "GET",
                "/api/docs/no-such-group/kanban",
                "",
                S::NOT_FOUND,
                json!({"error": "unknown docs group: no-such-group"}),
            ),
            (
                "GET",
                "/api/docs/runtime/no-such-category",
                "",
                S::NOT_FOUND,
                json!({"error": "category no-such-category does not belong to group runtime"}),
            ),
        ])
        .await;
    }
}

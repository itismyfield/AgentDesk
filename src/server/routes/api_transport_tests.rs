use super::*;
use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Request, StatusCode, header},
};
use serde_json::json;
use std::{io::Read, net::SocketAddr};
use tower::ServiceExt;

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
async fn session_audit_logs_filters_and_counts_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    sqlx::raw_sql(
        r#"
        INSERT INTO agents (id, name) VALUES ('audit-agent', 'Audit agent');
        INSERT INTO kanban_cards (id, title, assigned_agent_id) VALUES
            ('session-a', 'Audit card', 'audit-agent');
        UPDATE kanban_cards SET github_issue_number = 9307 WHERE id = 'session-a';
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
    assert_eq!(body["logs"][0]["card_issue_number"], json!(9307));
    assert_eq!(body["logs"][0]["summary"], "#9307 Audit card · updated");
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
    let reads = ["/api/health/detail", "/api/doctor/startup/latest"];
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

#[tokio::test]
async fn skill_catalog_sync_and_ranking_pg() {
    use serde_json::Value;
    use std::fs;

    let root = crate::config::TestRuntimeRootGuard::new();
    let _home = root.set_value("HOME", root.path().to_str().unwrap());
    let _source = root.set_value("AGENTDESK_OBSIDIAN_SKILL_ROOT", "");
    let commands = root.path().join(".claude/commands");
    fs::create_dir_all(&commands).unwrap();
    fs::write(commands.join("deploy.md"), "Deploy").unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let app = app(root.path(), pool.clone(), None, "127.0.0.1");
    sqlx::query(
        "INSERT INTO skill_usage (skill_id, agent_id, used_at) VALUES
         ('deploy', 'ops', to_timestamp(100)), ('/deploy', 'ops', to_timestamp(200)),
         ('deploy', NULL, to_timestamp(300))",
    )
    .execute(&pool)
    .await
    .unwrap();

    let fetch = async |path: &str| {
        let (status, _, body) = get(&app, path, "identity", None).await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_slice::<Value>(&body).unwrap()
    };
    let version = async || {
        sqlx::query_scalar::<_, String>(
            "SELECT xmin::text FROM skills WHERE id = 'deploy' AND deleted_at IS NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let catalog = "/api/skills/catalog";
    let first = fetch(catalog).await;
    let row = &first["catalog"][0];
    assert_eq!(row["name"], "deploy");
    assert_eq!(row["total_calls"], 3);
    assert_eq!(row["last_used_at"], 300_000);
    let original = version().await;
    assert_eq!(fetch(catalog).await, first);
    assert_eq!(version().await, original);

    let ranking = fetch("/api/skills/ranking?window=all").await;
    let overall = &ranking["overall"];
    assert_eq!(overall.as_array().unwrap().len(), 1);
    assert_eq!(overall[0]["skill_name"], "deploy");
    assert_eq!(overall[0]["calls"], 3);
    assert_eq!(overall[0]["last_used_at"], 300_000);
    let agents = &ranking["byAgent"];
    assert_eq!(agents.as_array().unwrap().len(), 1);
    assert_eq!(agents[0]["agent_role_id"], "ops");
    assert_eq!(agents[0]["skill_name"], "deploy");
    assert_eq!(agents[0]["calls"], 2);
    assert_eq!(agents[0]["last_used_at"], 200_000);
    assert_eq!(version().await, original);

    fs::rename(&commands, root.path().join("offline")).unwrap();
    fs::write(&commands, "").unwrap();
    assert_eq!(fetch(catalog).await["catalog"], json!([]));
    assert_eq!(version().await, original);
    fs::remove_file(&commands).unwrap();
    let stale = fetch("/api/skills/catalog?include_stale=true").await;
    assert_eq!(stale["catalog"][0]["disk_present"], false);
    assert_eq!(stale["catalog"][0]["total_calls"], 3);
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT deleted_at IS NOT NULL FROM skills WHERE id = 'deploy'"
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    );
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

mod telemetry_latency_range {
    use chrono::{DateTime, Duration, Utc};
    use serde_json::Value;
    use sqlx::PgPool;

    use crate::db::dispatch_test_db::DispatchPostgresTestDb;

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
                    (&app, "discord_relay", super::StatusCode::BAD_REQUEST),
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
}

mod agent_telemetry {
    use chrono::{DateTime, Duration, DurationRound, Utc};
    use chrono_tz::Asia::Seoul;
    use serde_json::{Value, json};

    use super::StatusCode;
    use crate::db::dispatch_test_db::DispatchPostgresTestDb;

    const AGENT: &str = "i8555-agent";
    const AGY_CHANNEL: &str = "855500000000000003";

    #[tokio::test]
    async fn agent_time_split_and_tool_activity_contract_pg() {
        let root = crate::config::TestRuntimeRootGuard::new();
        let db =
            DispatchPostgresTestDb::create("agentdesk_agent_telemetry", "agent telemetry").await;
        let pool = db.connect_and_migrate().await;
        let app = super::app(root.path(), pool.clone(), None, "0.0.0.0");
        let anchor = Utc::now().duration_trunc(Duration::minutes(1)).unwrap();
        let at = |minutes: i64| anchor - Duration::hours(24) + Duration::minutes(minutes);
        let today = anchor.with_timezone(&Seoul).date_naive();
        let kst_midnight = |days_ago: i64| {
            (today - Duration::days(days_ago))
                .and_hms_opt(0, 0, 0)
                .unwrap()
                .and_utc()
                - Duration::hours(9)
        };

        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_cc, discord_channel_cdx,
                                 provider_channels)
             VALUES ($1, 'split', 'claude', '855500000000000001', '855500000000000002',
                     jsonb_build_object('antigravity', $2::text)),
                    ('i8555-blank', 'blank', 'claude', NULL, NULL, NULL)",
        )
        .bind(AGENT)
        .bind(AGY_CHANNEL)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (session_key, agent_id, status, created_at, last_heartbeat)
             VALUES ('i8555-session', $1, 'idle', $2, $3)",
        )
        .bind(AGENT)
        .bind(at(120))
        .bind(at(540))
        .execute(&pool)
        .await
        .unwrap();
        for (turn, agent, channel, thread, started, finished, duration) in [
            (
                "edge",
                Some(AGENT),
                "855500000000000001",
                None,
                -60,
                60,
                None,
            ),
            (
                "codex",
                Some(AGENT),
                "855500000000000002",
                None,
                180,
                240,
                None,
            ),
            ("agy", None, AGY_CHANNEL, None, 210, 270, None),
            (
                "thread",
                Some(AGENT),
                "855500000000000001",
                Some("855500000000000004"),
                360,
                390,
                None,
            ),
            (
                "duration-only",
                Some(AGENT),
                "855500000000000001",
                None,
                480,
                480,
                Some(600_000_i64),
            ),
            (
                "unowned",
                None,
                "855500000000000009",
                None,
                600,
                1_200,
                None,
            ),
        ] {
            sqlx::query(
                "INSERT INTO turns (turn_id, agent_id, channel_id, thread_id, started_at,
                                    finished_at, duration_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(turn)
            .bind(agent)
            .bind(channel)
            .bind(thread)
            .bind(at(started))
            .bind(at(finished))
            .bind(duration)
            .execute(&pool)
            .await
            .unwrap();
        }
        for (turn, agent, channel, events) in [
            (
                "edge",
                Some(AGENT),
                "855500000000000001",
                json!([
                    {"kind": "tool_use", "tool_name": "Agent", "offset_ms": 5_400_000, "exec_ms": 600_000},
                    {"kind": "tool_use", "tool_name": "Bash", "offset_ms": 1_000},
                    {"kind": "tool_result", "tool_name": "Bash"},
                ]),
            ),
            (
                "agy",
                None,
                AGY_CHANNEL,
                json!([{"kind": "tool_use", "tool_name": "Bash", "offset_ms": 500, "exec_ms": 22_168}]),
            ),
            (
                "codex",
                Some(AGENT),
                "855500000000000002",
                json!([
                    {"kind": "task", "tool_name": "CommandExecution", "offset_ms": 100, "exec_ms": 250},
                    {"kind": "task", "tool_name": "McpToolCall"},
                ]),
            ),
            (
                "unowned",
                None,
                "855500000000000009",
                json!([{"kind": "tool_use", "tool_name": "Bash", "offset_ms": 0, "exec_ms": 7_000}]),
            ),
        ] {
            sqlx::query(
                "INSERT INTO session_transcripts (turn_id, agent_id, channel_id, events_json,
                                                  created_at)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(turn)
            .bind(agent)
            .bind(channel)
            .bind(events)
            .bind(kst_midnight(2))
            .execute(&pool)
            .await
            .unwrap();
        }
        for (key, record_only, created, selected, closed) in [
            ("closed", false, 240, None, Some(300)),
            ("selected", false, 600, Some(615), None),
            ("record-only", true, 720, None, Some(780)),
            ("open", false, 1_430, None, None),
        ] {
            let request = uuid::Uuid::new_v4();
            sqlx::query(
                "INSERT INTO decision_requests (request_id, requester_agent_id, logical_channel_id,
                     target_channel_id, request_ref, idempotency_key, payload_sha256,
                     capability_sha256, title, context, record_only, created_at, closed_at,
                     conclusion)
                 VALUES ($1, $2, '1', '1', $3, $3, '', '', '', '', $4, $5, $6,
                         CASE WHEN $6 IS NOT NULL THEN 'done' END)",
            )
            .bind(request)
            .bind(AGENT)
            .bind(key)
            .bind(record_only)
            .bind(at(created))
            .bind(closed.map(at))
            .execute(&pool)
            .await
            .unwrap();
            if let Some(selected) = selected {
                sqlx::query(
                    "INSERT INTO decision_input_events (event_id, kind, source_key, origin,
                         requester_agent_id, logical_channel_id, actor_user_id, text_sha256,
                         request_id, option_ordinals, created_at)
                     VALUES ($1, 'selection', $2, $2, $3, '1', '1', '', $1, '{1}', $4)",
                )
                .bind(request)
                .bind(key)
                .bind(AGENT)
                .bind(at(selected))
                .execute(&pool)
                .await
                .unwrap();
            }
        }
        for (skill, agent, used_at) in [
            ("deploy", AGENT, kst_midnight(3) - Duration::microseconds(1)),
            ("/deploy", AGENT, kst_midnight(3)),
            ("deploy", AGENT, kst_midnight(0)),
            ("deploy", AGENT, kst_midnight(20)),
            ("deploy", "i8555-blank", kst_midnight(3)),
        ] {
            sqlx::query(
                "INSERT INTO skill_usage (skill_id, agent_id, used_at) VALUES ($1, $2, $3)",
            )
            .bind(skill)
            .bind(agent)
            .bind(used_at)
            .execute(&pool)
            .await
            .unwrap();
        }

        let fetch = async |id: &str, query: &str, tag: Option<&str>| {
            let path = format!("/api/agents/{id}/{query}");
            let (status, headers, bytes) = super::get(&app, &path, "identity", tag).await;
            let body = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
            (status, headers, body)
        };

        let (status, headers, split) = fetch(AGENT, "time-split?window=24h", None).await;
        assert_eq!(status, StatusCode::OK, "{split}");
        assert_eq!(headers["x-analytics-cache"], "miss");
        let time =
            |key: &str| -> DateTime<Utc> { serde_json::from_value(split[key].clone()).unwrap() };
        let (start, end) = (time("window_start"), time("window_end"));
        assert_eq!(end - start, Duration::hours(24));
        let minutes = |minutes: i64| minutes * 60_000;
        let edge = (at(60) - start).num_milliseconds();
        let working = edge + minutes(90 + 30 + 10);
        let waiting = minutes(30 + 15) + (end - at(1_430)).num_milliseconds();
        let idle = minutes(420 - 130 - 30);
        for (key, expected) in [
            ("window_ms", 86_400_000),
            ("working_ms", working),
            ("tool_calls_ms", 600_000 + 22_168 + 250),
            ("tool_calls_count", 3),
            ("waiting_human_ms", waiting),
            ("idle_ms", idle),
        ] {
            assert_eq!(split[key], expected, "{key}: {split}");
        }
        let accounted_ms: i64 = ["working_ms", "waiting_human_ms", "idle_ms", "unknown_ms"]
            .iter()
            .map(|&key| split[key].as_i64().unwrap())
            .sum();
        assert_eq!(split["window_ms"], accounted_ms);
        assert_eq!(
            split["coverage"],
            json!({"turns_count": 5, "tool_timed_count": 2, "tool_untimed_count": 1,
                   "decisions_count": 3})
        );
        let (_, _, week) = fetch(AGENT, "time-split?window=7d", None).await;
        assert_eq!(week["window_ms"], 604_800_000);
        assert_eq!(week["working_ms"], minutes(120 + 130));
        let (_, _, blank) = fetch("i8555-blank", "time-split", None).await;
        assert_eq!(blank["tool_calls_ms"], 0);
        assert_eq!(blank["tool_calls_count"], 0);
        assert_eq!(
            (&blank["idle_ms"], &blank["unknown_ms"]),
            (&json!(0), &json!(86_400_000))
        );

        let query = "tool-activity?days=14&kind=skill";
        let (status, headers, skills) = fetch(AGENT, query, None).await;
        assert_eq!(status, StatusCode::OK, "{skills}");
        let tag = headers["etag"].to_str().unwrap();
        let (status, headers, _) = fetch(AGENT, query, Some(tag)).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert_eq!(headers["x-analytics-cache"], "hit");
        let (_, _, tools) = fetch(AGENT, "tool-activity", None).await;
        for (body, expected) in [
            (&skills, vec![("deploy", vec![(4, 1), (3, 1), (0, 1)])]),
            (
                &tools,
                vec![("Bash", vec![(2, 2)]), ("Agent", vec![(2, 1)])],
            ),
        ] {
            let dates = body["dates"].as_array().unwrap();
            assert_eq!(dates.len(), 14);
            let series = body["series"].as_array().unwrap();
            assert_eq!(series.len(), expected.len(), "{body}");
            for (item, (name, days)) in series.iter().zip(expected) {
                let mut daily = vec![0; 14];
                for (days_ago, calls) in days {
                    let day = json!(today - Duration::days(days_ago));
                    daily[dates.iter().position(|date| *date == day).unwrap()] = calls;
                }
                let expected = json!({"name": name, "today_calls": daily[13],
                    "total_calls": daily.iter().sum::<i64>(), "daily": daily});
                assert_eq!(*item, expected);
            }
        }

        for (id, query, expected) in [
            (AGENT, "time-split?window=3d", StatusCode::BAD_REQUEST),
            (AGENT, "tool-activity?kind=foo", StatusCode::BAD_REQUEST),
            ("i8555-missing", "time-split", StatusCode::NOT_FOUND),
            ("i8555-missing", "tool-activity", StatusCode::NOT_FOUND),
        ] {
            let (status, _, body) = fetch(id, query, None).await;
            assert_eq!(status, expected, "{id} {query}: {body}");
            assert!(body["error"].is_string(), "{id} {query}: {body}");
        }

        drop(app);
        pool.close().await;
        db.drop().await;
    }
}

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
    async fn continuous_e2e_latest_copies_results_and_names_missing_or_broken_files() {
        let base = tempfile::tempdir().unwrap();
        let release = base.path().join("release");
        let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", &release);
        let state = base.path().join("e2e-continuous/state");
        std::fs::create_dir_all(state.join("agy")).unwrap();
        let write = |file: &str, body: String| std::fs::write(state.join(file), body).unwrap();
        let app = pg_less();
        let path = "/api/e2e/continuous/latest";
        let head = "9a1ad474dcacce2f8acdf3e9850c185a11211417";
        write(
            "status.json",
            json!({"schema_version": 1, "enabled": true, "tick_interval_s": 300}).to_string(),
        );
        let mut summary = json!({
            "schema_version": 1, "run_id": "run-1", "head": head, "lease_key": "lease-1",
            "started_at": 100.5, "completed_at": 167.5, "result": "PARTIAL",
            "reason": "codex/hosted: capability missing",
            "occurrences": [{
                "scenario": "E-50", "status": "PASS", "elapsed_s": 64.5, "tokens": null,
                "driver_report_path": "/Users/x/report.json",
            }],
        });
        write("summary.json", summary.to_string());
        let (status, body) = call(&app.router, "GET", path, "").await;
        assert_eq!(status, StatusCode::OK);
        let deploy = json!({
            "data": "ok", "data_reason": null, "enabled": true,
            "run": {
                "run_id": "run-1", "head": head, "started_at": 100.5, "completed_at": 167.5,
                "result": "PARTIAL", "reason": "codex/hosted: capability missing",
                "scenarios": [{
                    "scenario": "E-50", "status": "PASS", "answers": null,
                    "elapsed_s": 64.5, "tokens": null,
                }],
            },
        });
        let agy = json!({
            "data": "no_data", "data_reason": "status_missing", "enabled": null, "run": null,
        });
        assert_eq!(body, json!({"deploy": deploy, "agy": agy}));

        for reason in ["no /Users/x/report.json", "channel 1500000000000000000"] {
            summary["reason"] = json!(reason);
            write("summary.json", summary.to_string());
            let (_, body) = call(&app.router, "GET", path, "").await;
            assert_eq!(body["deploy"]["run"]["reason"], "redacted");
        }
        for (broken, reason) in [
            ("{".to_string(), "summary_malformed"),
            ("[]".into(), "summary_malformed"),
            (
                r#"{"schema_version":1,"occurrences":[1]}"#.into(),
                "summary_malformed",
            ),
            (
                r#"{"schema_version":2}"#.into(),
                "summary_unsupported_schema",
            ),
            (" ".repeat(1024 * 1024 + 1), "summary_too_large"),
        ] {
            write("summary.json", broken);
            let (status, body) = call(&app.router, "GET", path, "").await;
            let unknown = json!({
                "data": "unknown", "data_reason": reason, "enabled": true, "run": null,
            });
            assert_eq!((status, &body["deploy"]), (StatusCode::OK, &unknown));
        }
        std::fs::create_dir(state.join("agy/summary.json")).unwrap();
        let (_, body) = call(&app.router, "GET", path, "").await;
        assert_eq!(body["agy"]["data"], "unknown");
        assert_eq!(body["agy"]["data_reason"], "summary_unreadable");
    }

    #[tokio::test]
    async fn retired_read_only_routes_return_not_found() {
        let app = pg_less();
        for path in [
            "/api/projects/example/shadow",
            "/api/workspaces/example/tools",
            "/api/routines/runs/search?q=example",
        ] {
            let (status, _) = call(&app.router, "GET", path, "").await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[tokio::test]
    async fn health_detail_counts_only_matched_route_templates() {
        let app = pg_less();
        let detail = "/api/health/detail";
        let route = "/api/campaigns/{id}/nodes/{node_id}";
        let (_, before) = call(&app.router, "GET", detail, "").await;
        let requests = [
            (
                "PATCH",
                "/api/campaigns/private-a/nodes/private-b?q=private-c",
            ),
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
            (
                "GET",
                "/api/prompt-manifest/retention",
                "",
                S::SERVICE_UNAVAILABLE,
                pool_503(),
            ),
            (
                "POST",
                "/api/sessions/s-1/resume-previous",
                "{}",
                S::INTERNAL_SERVER_ERROR,
                pool_503(),
            ),
            (
                "POST",
                "/api/decision",
                "{",
                S::BAD_REQUEST,
                json!({"error": "decision_no_answer", "reason": "invalid_request"}),
            ),
            (
                "GET",
                "/api/discord/bindings",
                "",
                S::OK,
                json!({"bindings": []}),
            ),
            (
                "POST",
                "/api/discord/send-dm",
                "{}",
                S::NOT_FOUND,
                Value::Null,
            ),
        ])
        .await;
    }

    #[tokio::test]
    async fn pg_less_app_error_bodies() {
        use StatusCode as S;
        let pool = || app_error("postgres pool unavailable", "config");
        assert_cases(vec![
            ("GET", "/api/stats", "", S::SERVICE_UNAVAILABLE, pool()),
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
    async fn pg_less_docs_bodies() {
        use StatusCode as S;
        assert_cases(vec![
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

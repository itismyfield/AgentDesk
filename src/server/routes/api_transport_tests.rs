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
    let engine =
        crate::ke_engine_test_host::policy_engine(&config).expect("construct policy engine");
    let broadcast_tx = crate::eventbus::new_broadcast();
    let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());
    AppState {
        pg_pool: Some(pool),
        engine,
        config: Arc::new(config),
        broadcast_tx,
        batch_buffer,
        health_registry: None,
        cluster_instance_id: None,
    }
}

pub(super) fn pg_policy_engine(pool: sqlx::PgPool) -> PolicyEngine {
    let mut config = crate::config::Config::default();
    config.policies.dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("policies");
    config.policies.hot_reload = false;
    PolicyEngine::new_with_pg(
        &config,
        Some(pool),
        crate::services::discord::health::slot_row_host_refusal,
    )
    .unwrap()
}

fn app(root: &std::path::Path, pool: sqlx::PgPool, token: Option<&str>, host: &str) -> Router {
    let mut config = crate::config::Config::default();
    config.server.host = host.into();
    config.server.auth_token = token.map(str::to_owned);
    config.policies.hot_reload = false;
    config.policies.dir = root.join("policies");
    config.data.dir = root.join("data");
    std::fs::create_dir_all(&config.policies.dir).unwrap();
    let state = AppState {
        engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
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
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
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
        INSERT INTO server_campaign_keys (campaign_id) VALUES ('search-campaign');
        INSERT INTO server_campaign_definitions
            (campaign_id, revision, definition, control, nodes, event_sequence, last_event_at) VALUES
            ('search-campaign', 1,
                '{"input":{"title":"search-contract server","repository":"adk"}}',
                '"prepared"', '{}', 1, now());
        INSERT INTO github_repos (id) VALUES ('fixture/adk');
        INSERT INTO kanban_cards (id, repo_id, title, github_issue_number, deleted_at) VALUES
            ('search-card', 'fixture/adk',
                'search-contract contact fixture.user@example.test token sk-fake12345678901234',
                83770, NULL),
            ('search-deleted', 'fixture/adk', 'search-contract deleted', 83771, now()),
            ('search-unregistered', 'search-contract/private', 'search-contract hidden card', 83772, NULL),
            ('pr-repo-card', 'fixture/adk', 'Check pull visibility', 83773, NULL);
        INSERT INTO pr_tracking (card_id, repo_id, pr_number) VALUES
            ('search-card', 'fixture/adk', 8377),
            ('search-deleted', 'fixture/adk', 8378),
            ('pr-repo-card', 'search-contract/private', 8379),
            ('search-unregistered', 'fixture/adk', 8380);
        INSERT INTO routines (id, script_ref, name) VALUES
            ('routine-owner@example.test', 'fixture.js', 'search-contract routine');
        INSERT INTO agents (id, name)
            SELECT 'cap-agent-' || n, 'cap-check agent' FROM generate_series(1, 12) n;
        INSERT INTO campaigns (id, revision, document)
            SELECT id, 1, jsonb_build_object('id', id, 'revision', 1, 'title', 'cap-check legacy')
            FROM (SELECT 'cap-legacy-' || n AS id FROM generate_series(1, 6) n) fixture;
        INSERT INTO server_campaign_keys (campaign_id)
            SELECT 'cap-server-' || n FROM generate_series(1, 6) n;
        INSERT INTO server_campaign_definitions
            (campaign_id, revision, definition, control, nodes, event_sequence, last_event_at)
            SELECT campaign_id, 1, '{"input":{"title":"cap-check server"}}', '"prepared"', '{}', 1, now()
            FROM server_campaign_keys WHERE campaign_id LIKE 'cap-server-%';
        INSERT INTO routines (id, script_ref, name)
            SELECT 'cap-routine-' || n, 'fixture.js', 'cap-check routine' FROM generate_series(1, 12) n;
        INSERT INTO kanban_cards (id, repo_id, title) VALUES ('cap-card', 'fixture/adk', 'cap-check card');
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
    for sensitive in [
        "fixture.user@example.test",
        "routine-owner@example.test",
        "sk-fake12345678901234",
    ] {
        assert!(!raw.contains(sensitive));
    }
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 8);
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
        (
            "campaign",
            Some("server"),
            "search-campaign",
            "search-contract server",
        ),
        (
            "card",
            None,
            "search-card",
            "search-contract contact ***@*** token ***",
        ),
        (
            "pr",
            None,
            "fixture/adk#8377",
            "search-contract contact ***@*** token ***",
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

    for (path, first_id) in [
        ("/api/search?q=%238377", Some("fixture/adk#8377")),
        ("/api/search?q=%20%20", None),
        ("/api/search?q=%25_", None),
    ] {
        let response = get(path, true).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1_000_000).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["results"][0]["id"].as_str(), first_id);
        if first_id.is_none() {
            assert_eq!(body["results"], json!([]));
        }
    }

    let response = get("/api/search?q=cap-check", true).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 30);
    for kind in ["agent", "campaign", "card", "pr", "routine"] {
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
async fn tailnet_read_and_control_route_matrix_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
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
        (
            "/api/channels/1/relay-recovery",
            "{}",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        ("/api/discord/send", "{}", StatusCode::SERVICE_UNAVAILABLE),
        (
            "/api/discord/send-dm",
            "{}",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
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
            "/api/inflight/rebind",
            "{}",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            "/api/message-outbox/failed/redrive",
            r#"{"ids":[],"idempotency_key":"fixture","reason":"fixture","dry_run":true}"#,
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/message-outbox/monitor-alerts",
            r#"{"target":"invalid","content":"fixture","action_id":"00000000000000000000000000000000","action":"alert","kind":"STUCK"}"#,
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

#[tokio::test]
async fn skills_trend_groups_direct_calls_by_kst_day_pg() {
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use chrono::{Days, TimeDelta, TimeZone, Utc};
    use chrono_tz::Asia::Seoul;

    let root = crate::config::TestRuntimeRootGuard::new();
    await_within(
        async {
            let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
            let pool = fixture.connect_and_migrate().await;
            let today = Utc::now().with_timezone(&Seoul).date_naive();
            let first_day = today - Days::new(3);
            let midnight = |day: chrono::NaiveDate| {
                Seoul
                    .from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap())
                    .single()
                    .unwrap()
                    .to_utc()
            };
            let boundary = midnight(first_day + Days::new(1));
            sqlx::query(
                "INSERT INTO skill_usage (skill_id, used_at) VALUES
                    ('zeta', $1), ('zeta', $2), ('zeta', $3),
                    ('alpha', $2), ('alpha', $2), ('beta', $3), ('beta', $3),
                    ('outside', $4), ('outside', $5)",
            )
            .bind(boundary - TimeDelta::seconds(1))
            .bind(boundary)
            .bind(midnight(today))
            .bind(midnight(first_day) - TimeDelta::seconds(1))
            .bind(midnight(today + Days::new(1)))
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO skill_usage (skill_id, used_at)
                 SELECT 'extra-' || LPAD(n::text, 2, '0'), $1
                 FROM generate_series(1, 20) AS extras(n)",
            )
            .bind(midnight(first_day))
            .execute(&pool)
            .await
            .unwrap();

            let app = app(root.path(), pool.clone(), None, "0.0.0.0");
            let legacy_path = "/api/skills-trend?days=4";
            let grouped_path = "/api/skills-trend?days=4&group_by=skill";
            let (legacy_status, legacy_headers, legacy_body) =
                get(&app, legacy_path, "identity", None).await;
            let (status, headers, bytes) = get(&app, grouped_path, "identity", None).await;
            assert_eq!(legacy_status, StatusCode::OK);
            assert_eq!(status, StatusCode::OK);
            let legacy: serde_json::Value = serde_json::from_slice(&legacy_body).unwrap();
            assert!(legacy["trend"].is_array());
            let matrix: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

            let dates: Vec<_> = (0..4).map(|offset| first_day + Days::new(offset)).collect();
            let mut series = vec![
                json!({"name": "zeta", "today_calls": 1, "total_calls": 3, "daily": [1, 1, 0, 1]}),
                json!({"name": "alpha", "today_calls": 0, "total_calls": 2, "daily": [0, 2, 0, 0]}),
                json!({"name": "beta", "today_calls": 2, "total_calls": 2, "daily": [0, 0, 0, 2]}),
            ];
            series.extend((1..=17).map(|n| {
                json!({"name": format!("extra-{n:02}"), "today_calls": 0, "total_calls": 1, "daily": [1, 0, 0, 0]})
            }));
            assert_eq!(matrix, json!({"dates": dates, "series": series}));

            let tag = headers[header::ETAG].to_str().unwrap();
            assert_ne!(headers[header::ETAG], legacy_headers[header::ETAG]);
            let (status, _, bytes) = get(&app, grouped_path, "identity", Some(tag)).await;
            assert_eq!(status, StatusCode::NOT_MODIFIED);
            assert!(bytes.is_empty());
            let (status, headers, bytes) = get(&app, legacy_path, "identity", Some(tag)).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(headers[header::ETAG], legacy_headers[header::ETAG]);
            assert_eq!(bytes, legacy_body);

            drop(app);
            pool.close().await;
            fixture.drop().await;
        },
        WAIT_CAP,
    )
    .await;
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
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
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

    use crate::dispatch::test_support::DispatchPostgresTestDb;
    use crate::server::routes::telemetry_latency::{
        LatencyRangeResponse, LatencyScope, LatencyWindow, load_latency_range,
        load_latency_range_observed,
    };

    /// Linear-interpolation percentile (PG `percentile_cont`) computed app-side.
    fn reference_percentile(sorted: &[f64], fraction: f64) -> i64 {
        let position = fraction * (sorted.len() - 1) as f64;
        let lower = position.floor() as usize;
        let upper = position.ceil() as usize;
        let value = sorted[lower] + (sorted[upper] - sorted[lower]) * (position - lower as f64);
        value.round() as i64
    }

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

    /// Covers `[now - window, now]`, including the partial first bucket and excluding future rows.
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
        let current_hour: DateTime<Utc> = "2026-12-03T10:00:00Z".parse().unwrap();

        // a1: 101 turns in the current hour with irregular durations.
        let mut durations: Vec<f64> = (0..101_i64)
            .map(|i| ((i * 37) % 101 * 13 + 7) as f64)
            .collect();
        for (index, ms) in durations.iter().enumerate() {
            let at = current_hour + Duration::seconds(index as i64);
            insert_turn(
                &pool,
                &format!("a1-{index}"),
                "a1",
                "111",
                at,
                Some(*ms as i64),
            )
            .await;
        }
        durations.sort_by(f64::total_cmp);
        let turns = [
            ("a2-recent", "a2", now - Duration::minutes(135), Some(5_000)),
            (
                "a2-23h45",
                "a2",
                now - Duration::minutes(23 * 60 + 45),
                Some(777),
            ),
            ("a2-25h", "a2", now - Duration::hours(25), Some(9_000)),
            (
                "a2-6d23h",
                "a2",
                now - Duration::hours(6 * 24 + 23),
                Some(888),
            ),
            (
                "a2-7d10m",
                "a2",
                now - Duration::days(7) - Duration::minutes(10),
                Some(999),
            ),
            ("a2-future", "a2", now + Duration::minutes(10), Some(111)),
            ("a3-low", "a3", now - Duration::hours(5), Some(100)),
            ("a3-high", "a3", now - Duration::hours(5), Some(200)),
            ("a1-null", "a1", now - Duration::hours(3), None),
        ];
        for (turn_id, agent_id, at, ms) in turns {
            insert_turn(&pool, turn_id, agent_id, "222", at, ms).await;
        }

        // 24h: [now-24h, now] → 25 hourly buckets, the first and last partial.
        let day = load(&pool, LatencyWindow::Day, LatencyScope::Turn, None, now).await;
        assert_eq!(day["target_ms"], 60_000);
        assert_eq!(day["bucket_ms"], 3_600_000);
        assert_eq!(day["source"], "turns.duration_ms");
        assert_eq!(day.get("unattributed_count"), Some(&Value::Null));
        assert_eq!(day["window_start"], "2026-12-02T10:30:00Z");
        assert_eq!(day["window_end"], "2026-12-03T10:30:00Z");
        let buckets = day["buckets"].as_array().unwrap();
        assert_eq!(buckets.len(), 25);
        assert_eq!(buckets[0]["bucket_start"], "2026-12-02T10:00:00Z");
        assert_eq!(buckets[24]["bucket_start"], "2026-12-03T10:00:00Z");
        // 23h45m ago (10:45 yesterday) is inside the window.
        assert_eq!(buckets[0]["count"], 1);
        assert_eq!(buckets[0]["max_ms"], 777);
        // The future row (10:40 today) is outside the window.
        let latest = &buckets[24];
        assert_eq!(latest["count"], 101);
        assert_eq!(latest["p50_ms"], reference_percentile(&durations, 0.5));
        assert_eq!(latest["p95_ms"], reference_percentile(&durations, 0.95));
        assert_eq!(latest["max_ms"], *durations.last().unwrap() as i64);
        assert_eq!(buckets[22]["bucket_start"], "2026-12-03T08:00:00Z");
        assert_eq!(buckets[22]["count"], 1);
        // NULL durations skipped; 25h/6d23h/7d10m-old rows outside 24h.
        assert_eq!(total_count(&day), 101 + 1 + 1 + 2);
        assert_eq!(buckets[1]["count"], 0);
        assert!(buckets[1]["p50_ms"].is_null() && buckets[1]["max_ms"].is_null());

        // Interpolated percentiles: [100, 200] → p50 150, p95 195.
        let a3 = load(
            &pool,
            LatencyWindow::Day,
            LatencyScope::Turn,
            Some("a3"),
            now,
        )
        .await;
        assert_eq!(a3["agent_id"], "a3");
        assert_eq!(total_count(&a3), 2);
        assert_eq!(a3["buckets"][19]["p50_ms"], 150);
        assert_eq!(a3["buckets"][19]["p95_ms"], 195);

        // 7d: [now-7d, now] → 29 six-hour buckets aligned to 00/06/12/18 KST.
        let week = load(&pool, LatencyWindow::Week, LatencyScope::Turn, None, now).await;
        let week_buckets = week["buckets"].as_array().unwrap();
        assert_eq!(week["bucket_ms"], 21_600_000);
        assert_eq!(week_buckets.len(), 29);
        assert_eq!(week_buckets[0]["bucket_start"], "2026-11-26T09:00:00Z");
        assert_eq!(week_buckets[28]["bucket_start"], "2026-12-03T09:00:00Z");
        // 6d23h ago is in; 7d10m ago shares the first bucket but precedes the window.
        assert_eq!(week_buckets[0]["count"], 1);
        assert_eq!(week_buckets[0]["max_ms"], 888);
        assert_eq!(total_count(&week), 101 + 1 + 1 + 1 + 1 + 2);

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

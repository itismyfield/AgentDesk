use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use axum::{Extension, Router};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{AppState, DELIVERY_PROBE_FOR_TEST, DeliveryProbe};
use crate::config::{Config, PeerFilterMode};
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::discord::health::{HealthRegistry, InjectPane, register_inject_runtime};
use crate::test_support::wait::{WAIT_CAP, await_within};

const LOCAL: &str = "127.0.0.1:50000";
const TAILNET: &str = "100.71.169.11:50000";
const BEARER: &str = "Bearer desktop-handoff-fixture";
const COLLECTION: &str = "/api/handoffs";

fn app(root: &Path, pool: Option<sqlx::PgPool>, token: Option<&str>) -> Router {
    app_with_registry(root, pool, token, Arc::new(HealthRegistry::new()))
}

fn app_with_registry(
    root: &Path,
    pool: Option<sqlx::PgPool>,
    token: Option<&str>,
    registry: Arc<HealthRegistry>,
) -> Router {
    let mut config = Config::default();
    config.server.auth_token = token.map(str::to_owned);
    config.server.peer_filter = PeerFilterMode::Off;
    config.server.host = "0.0.0.0".into();
    config.server.allow_insecure_nonloopback_bind = true;
    config.cluster.api_base_url = Some("http://100.71.169.10:8791".into());
    config.cluster.instance_id = Some("handoff-test-node".into());
    config.discord.owner_id = Some(200);
    config.policies.dir = root.join("policies");
    config.policies.hot_reload = false;
    config.data.dir = root.join("data");
    std::fs::create_dir_all(&config.policies.dir).unwrap();
    config.desktop_handoff.cua_driver_bin = Some(root.join("fake-cua"));
    let dashboard = root.join("dashboard");
    std::fs::create_dir_all(&dashboard).unwrap();
    std::fs::write(dashboard.join("index.html"), "desktop handoff fixture").unwrap();
    let state = AppState {
        engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
        config: Arc::new(config),
        pg_pool: pool,
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: Some(registry),
        cluster_instance_id: Some("handoff-test-node".into()),
    };
    crate::server::web_surface::router(state, &dashboard, false)
}

fn install_fake_driver(root: &Path) {
    let script = root.join("fake-cua");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import base64
import json
from pathlib import Path
import sys

assert sys.argv[1] == "call"
tool = sys.argv[2]
args = json.load(sys.stdin)
with Path(__file__).with_name("driver.log").open("a") as log:
    log.write(json.dumps([tool, args]) + "\n")
if tool == "list_windows":
    print(json.dumps({"windows": [{"pid": 41, "window_id": 93, "app_name": "TextEdit", "title": "Fixture"}]}))
elif tool == "get_window_state":
    assert args["include_accessibility_tree"] is False
    output = sys.argv[sys.argv.index("--screenshot-out-file") + 1]
    Path(output).write_bytes(base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAMAAAACCAAAAAC4HznGAAAAC0lEQVR4nGNggAAAAAgAAbdYc5UAAAAASUVORK5CYII="))
    print(json.dumps({"ok": True}))
else:
    print(json.dumps({"ok": True}))
"#,
    )
    .unwrap();
    std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o700)).unwrap();
}

async fn request(
    app: &Router,
    method: Method,
    path: &str,
    peer: &str,
    headers: &[(&str, &str)],
    body: Value,
) -> Response {
    let host = if peer == LOCAL {
        "localhost:8791"
    } else {
        "100.71.169.10:8791"
    };
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json");
    for (key, value) in headers {
        builder = builder.header(*key, *value);
    }
    let mut req = builder.body(Body::from(body.to_string())).unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    await_within(app.clone().oneshot(req), WAIT_CAP)
        .await
        .unwrap()
}

async fn body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap()
}

#[tokio::test]
async fn desktop_handoff_routes_enforce_direct_peer_and_create_auth() {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path(), None, Some("desktop-handoff-fixture"));
    let claim = "/api/handoffs/AAAAAAAAAAAAAAAAAAAAAA/claim";
    for (path, peer, headers, expected) in [
        (claim, "192.168.0.5:50000", vec![], StatusCode::FORBIDDEN),
        (
            claim,
            LOCAL,
            vec![("forwarded", "for=100.71.169.11")],
            StatusCode::FORBIDDEN,
        ),
        (
            claim,
            TAILNET,
            vec![("x-forwarded-for", "192.168.0.5")],
            StatusCode::FORBIDDEN,
        ),
        (COLLECTION, LOCAL, vec![], StatusCode::UNAUTHORIZED),
        (
            COLLECTION,
            TAILNET,
            vec![("authorization", BEARER)],
            StatusCode::FORBIDDEN,
        ),
        (
            COLLECTION,
            LOCAL,
            vec![
                ("authorization", BEARER),
                ("origin", "http://localhost:8791"),
            ],
            StatusCode::FORBIDDEN,
        ),
    ] {
        let response = request(&app, Method::POST, path, peer, &headers, json!({})).await;
        assert_eq!(response.status(), expected, "{path} {peer} {headers:?}");
    }
    assert_eq!(
        request(
            &app,
            Method::GET,
            "/api/health/detail",
            TAILNET,
            &[],
            Value::Null
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
}

async fn issue(app: &Router, headers: &[(&str, &str)]) -> String {
    let response = request(
        app,
        Method::POST,
        COLLECTION,
        LOCAL,
        headers,
        json!({
            "agent_id": "handoff-agent", "channel_id": "7896451", "provider": "claude",
            "pid": 41, "window_id": 93, "resume_prompt": "Continue after checking the window."
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let payload = body(response).await;
    let url = payload["url"].as_str().unwrap();
    let id = url
        .strip_prefix("http://100.71.169.10:8791/handoff/")
        .unwrap();
    assert_eq!(id.len(), 22);
    format!("{COLLECTION}/{id}")
}

async fn claim(app: &Router, link: &str) -> String {
    let response = request(
        app,
        Method::POST,
        &format!("{link}/claim"),
        TAILNET,
        &[],
        json!({}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("SameSite=Strict"));
    assert!(cookie.contains(&format!("Path={link}")));
    cookie.split(';').next().unwrap().to_owned()
}

#[tokio::test]
async fn desktop_handoff_claim_window_input_done_and_expiration_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        "handoff-agent",
        Some("7896451"),
        None,
    )
    .await;
    install_fake_driver(root.path());
    let registry = Arc::new(HealthRegistry::new());
    let _runtime = register_inject_runtime(&registry, &[7_896_451], Some(pool.clone())).await;
    let pane = InjectPane::new(7_896_451, "external");
    pane.set("fail_paste", "");
    let protected = app_with_registry(
        root.path(),
        Some(pool.clone()),
        Some("desktop-handoff-fixture"),
        registry,
    );
    let link = issue(&protected, &[("authorization", BEARER)]).await;
    let cookie = claim(&protected, &link).await;
    let auth = [("cookie", cookie.as_str())];
    let post = |op: &str| format!("{link}/{op}");
    for (headers, status) in [(&[][..], StatusCode::GONE), (&auth[..], StatusCode::OK)] {
        assert_eq!(
            request(
                &protected,
                Method::POST,
                &post("claim"),
                TAILNET,
                headers,
                json!({})
            )
            .await
            .status(),
            status
        );
    }
    let frame = request(
        &protected,
        Method::GET,
        &post("frame"),
        TAILNET,
        &auth,
        Value::Null,
    )
    .await;
    assert_eq!(frame.status(), StatusCode::OK);
    assert_eq!(frame.headers()[header::CONTENT_TYPE], "image/png");
    let seq: u64 = frame.headers()["x-frame-seq"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let next = request(
        &protected,
        Method::GET,
        &post("frame"),
        TAILNET,
        &auth,
        Value::Null,
    )
    .await;
    assert_eq!(next.status(), StatusCode::OK);
    let tap = json!({"u": 1.0, "v": 0.0, "frame_seq": seq});
    let stale = request(
        &protected,
        Method::POST,
        &post("tap"),
        TAILNET,
        &auth,
        tap.clone(),
    )
    .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let latest: u64 = stale.headers()["x-frame-seq"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let click = request(
        &protected,
        Method::POST,
        &post("tap"),
        TAILNET,
        &auth,
        json!({"u": 1.0, "v": 0.0, "frame_seq": latest}),
    )
    .await;
    assert_eq!(click.status(), StatusCode::OK);
    for (op, payload) in [
        (
            "tap",
            json!({"u": 0.0, "v": 0.0, "frame_seq": seq, "pid": 99}),
        ),
        ("type", json!({"text": "fixture", "window_id": 999})),
        ("key", json!({"key": "Return", "pid": 99})),
    ] {
        let response = request(&protected, Method::POST, &post(op), TAILNET, &auth, payload).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{op}");
    }
    let input = request(
        &protected,
        Method::POST,
        &post("type"),
        TAILNET,
        &auth,
        json!({"text": "fixture"}),
    )
    .await;
    assert_eq!(input.status(), StatusCode::OK);
    let probe = DeliveryProbe::default();
    let done = post("done");
    let finish = || request(&protected, Method::POST, &done, TAILNET, &auth, json!({}));
    DELIVERY_PROBE_FOR_TEST
        .scope(probe.clone(), async {
            let (first, duplicate) = tokio::join!(finish(), finish());
            assert_eq!(first.status(), StatusCode::OK);
            assert_eq!(duplicate.status(), StatusCode::OK);
            let result = body(first).await;
            assert_eq!(result["resume_status"], "failed");
            assert_eq!(result["resume_error"], "inject_unconfirmed");
            assert_eq!(body(duplicate).await, result);
        })
        .await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    for (op, payload) in [("tap", tap), ("type", json!({"text": "terminal"}))] {
        assert_eq!(
            request(&protected, Method::POST, &post(op), TAILNET, &auth, payload)
                .await
                .status(),
            StatusCode::GONE
        );
    }
    let log = std::fs::read_to_string(root.path().join("driver.log")).unwrap();
    let calls: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        calls.iter().filter(|call| call[0] == "type_text").count(),
        1
    );
    let clicks: Vec<_> = calls.iter().filter(|call| call[0] == "click").collect();
    assert_eq!(clicks.len(), 1);
    assert_eq!(
        (clicks[0][1]["x"].as_u64(), clicks[0][1]["y"].as_u64()),
        (Some(2), Some(0))
    );
    let captures: Vec<_> = calls
        .iter()
        .filter(|call| call[0] == "get_window_state")
        .collect();
    for call in captures
        .iter()
        .copied()
        .chain(clicks.into_iter())
        .chain(calls.iter().filter(|call| call[0] == "type_text"))
    {
        assert_eq!(
            (call[1]["pid"].as_u64(), call[1]["window_id"].as_u64()),
            (Some(41), Some(93))
        );
        assert_eq!(call[1]["session"], captures[0][1]["session"]);
    }
    let ended: Vec<_> = calls
        .iter()
        .filter(|call| call[0] == "end_session")
        .collect();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0][1]["session"], captures[0][1]["session"]);

    let tokenless = app(root.path(), Some(pool.clone()), None);
    let expiry = issue(&tokenless, &[]).await;
    let later = tokenless.clone().layer(Extension(
        chrono::Utc::now() + chrono::TimeDelta::minutes(10),
    ));
    let response = request(
        &later,
        Method::POST,
        &format!("{expiry}/claim"),
        TAILNET,
        &[],
        json!({}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::GONE);
    drop(later);
    drop(tokenless);
    drop(protected);
    drop(pane);
    drop(_runtime);
    pool.close().await;
    db.drop().await;
    drop(runtime);
}

#[tokio::test]
async fn desktop_handoff_restart_closes_link_and_viewer_api_pg() {
    let root = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        "handoff-agent",
        Some("7896451"),
        None,
    )
    .await;
    install_fake_driver(root.path());
    let before = app(root.path(), Some(pool.clone()), None);
    let link = issue(&before, &[]).await;
    let page = link.strip_prefix("/api/handoffs").unwrap();
    let page = format!("/handoff{page}");
    let ready = request(&before, Method::GET, &page, TAILNET, &[], Value::Null).await;
    assert_eq!(ready.status(), StatusCode::OK);
    let cookie = claim(&before, &link).await;
    drop(before);

    let after = app(root.path(), Some(pool.clone()), None);
    let expected = "서버가 재시작돼 이 링크가 닫혔어요. 아이메시지로 \"다시\"라고 보내면 새 링크를 보내 드려요";
    let closed = request(&after, Method::GET, &page, TAILNET, &[], Value::Null).await;
    assert_eq!(closed.status(), StatusCode::GONE);
    assert_eq!(to_bytes(closed.into_body(), 8192).await.unwrap(), expected);
    for (method, operation, payload) in [
        (Method::POST, "claim", json!({})),
        (Method::GET, "frame", Value::Null),
        (
            Method::POST,
            "tap",
            json!({"u":0.5, "v":0.5, "frame_seq":1}),
        ),
        (Method::POST, "type", json!({"text":"closed"})),
        (Method::POST, "key", json!({"key":"Return"})),
        (Method::POST, "done", json!({})),
    ] {
        let response = request(
            &after,
            method,
            &format!("{link}/{operation}"),
            TAILNET,
            &[("cookie", cookie.as_str())],
            payload,
        )
        .await;
        assert_eq!(response.status(), StatusCode::GONE, "{operation}");
        assert_eq!(body(response).await["message"], expected);
    }

    drop(after);
    pool.close().await;
    db.drop().await;
}

//! The operator terminate route's admission: who may call it, its refusal order and the switch
//! read before any IO, through the real API router and a real loopback listener.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::services::discord::health::HealthRegistry;
use crate::services::discord::herdr_terminate::route_tests::{
    JSON, LOOPBACK, body, capture, closed_pool, current_thread, in_child, post, post_to, refusal,
    send_to, switch, unreachable_pool,
};
use crate::services::discord::herdr_terminate::{
    OperatorTerminate, TerminationResult, terminate_registered_herdr,
};

const REMOTE: &str = "100.64.0.5:1234";
const TOKEN: &str = "t0k";
const ADOPT: &str = "/sessions/adopt-external";

/// The API router with its auth middleware, `token` as the server's configured token.
pub(crate) fn app(
    token: Option<&str>,
    registry: Option<Arc<HealthRegistry>>,
    pool: Option<sqlx::PgPool>,
) -> Router {
    let tx = crate::eventbus::new_broadcast();
    let buffer = crate::eventbus::spawn_batch_flusher(tx.clone());
    let mut config = crate::config::Config::default();
    config.server.auth_token = token.map(str::to_string);
    crate::server::routes::api_router_with_pg(config, tx, buffer, registry, pool)
}

fn config(token: Option<&str>) -> crate::config::Config {
    let mut config = crate::config::Config::default();
    config.server.auth_token = token.map(str::to_string);
    config
}

/// The state behind a router built here without the auth middleware.
fn state(token: Option<&str>, pool: sqlx::PgPool) -> crate::server::routes::AppState {
    let broadcast_tx = crate::eventbus::new_broadcast();
    crate::server::routes::AppState {
        pg_pool: Some(pool),
        config: Arc::new(config(token)),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: Some(Arc::new(HealthRegistry::new())),
        cluster_instance_id: None,
    }
}

// With the switch off, every authorized request is the same typed 409 whatever its body or
// dependencies, and neither the route nor the adapter reads PG or the runtime registry.
#[test]
fn act_route_switch_off_refuses_before_any_read() {
    if !in_child(concat!(
        module_path!(),
        "::act_route_switch_off_refuses_before_any_read"
    )) {
        return;
    }
    switch(false);
    current_thread().block_on(async {
        let (results, _logs) = capture();
        let disabled = refusal(StatusCode::CONFLICT, "disabled", "terminate disabled");
        let empty = Arc::new(HealthRegistry::new());
        let valid = body("claude/h/mac-mini:AgentDesk-claude-act", "nonce");
        let unknown = r#"{"session_key":"k","execution_nonce":"n","reason":"r","pane_id":"w1-1"}"#;
        let cases = [
            ("no registry or pool", app(None, None, None), valid.as_str()),
            (
                "closed pool, empty registry",
                app(None, Some(empty.clone()), Some(closed_pool().await)),
                &valid,
            ),
            (
                "unreachable pool, no runtime",
                app(None, Some(empty.clone()), Some(unreachable_pool())),
                &valid,
            ),
            ("unknown field", app(None, None, None), unknown),
        ];
        for (case, app, body) in cases {
            assert_eq!(
                post(&app, LOOPBACK, &[JSON], body).await,
                disabled,
                "{case}"
            );
        }
        let request = OperatorTerminate {
            session_key: "k".into(),
            execution_nonce: "n".into(),
        };
        let direct =
            terminate_registered_herdr(empty.as_ref(), closed_pool().await, request, "r".into());
        assert_eq!(direct.await, TerminationResult::Disabled);
        assert!(
            results.take().is_empty(),
            "a refusal with no effect logs nothing"
        );
    });
}

// A remote peer, even with the operator Bearer, and a loopback browser page are refused before
// the switch; an adapter reached on the closed pool would answer 409 `refused` instead.
#[test]
fn act_route_non_loopback_peer_or_browser_origin_refused() {
    if !in_child(concat!(
        module_path!(),
        "::act_route_non_loopback_peer_or_browser_origin_refused"
    )) {
        return;
    }
    current_thread().block_on(async {
        let forbidden = refusal(StatusCode::FORBIDDEN, "forbidden", "local operator only");
        let pool = closed_pool().await;
        let registry = Some(Arc::new(HealthRegistry::new()));
        let valid = body("k", "n");
        let bearer = format!("Bearer {TOKEN}");
        for on in [true, false] {
            switch(on);
            let open = app(None, registry.clone(), Some(pool.clone()));
            assert_eq!(
                post(&open, REMOTE, &[JSON], &valid).await,
                forbidden,
                "N {on}"
            );
            let token = app(Some(TOKEN), registry.clone(), Some(pool.clone()));
            let headers = [JSON, ("authorization", bearer.as_str())];
            assert_eq!(
                post(&token, REMOTE, &headers, &valid).await,
                forbidden,
                "T {on}"
            );
            assert_eq!(
                post_to(&open, ADOPT, REMOTE, &[JSON], &valid).await,
                forbidden
            );
            assert_eq!(
                post_to(&token, ADOPT, REMOTE, &headers, &valid).await,
                forbidden
            );
        }
        switch(true);
        let origin = format!("http://127.0.0.1:{}", config(None).server.port);
        let open = app(None, registry.clone(), Some(pool.clone()));
        let headers = [JSON, ("origin", origin.as_str())];
        assert_eq!(post(&open, LOOPBACK, &headers, &valid).await, forbidden);
    });
}

#[tokio::test]
async fn a_tokenless_forward_is_taken_only_from_a_registered_node_pg() {
    use crate::services::cluster::node_registry::force_kill::Authority;
    use serde_json::json;

    const ORIGIN: &str = "http://100.64.0.5:8791";
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let api = json!({"agentdesk_api": {"base_url": ORIGIN, "session_forwarding": true}});
    Authority::register_for_test(&pool, "node-a", false, api).await;
    let mut config = config(None);
    let trusted = crate::config::ClusterNodeConfig {
        trusted_forward_origin: Some(ORIGIN.into()),
        allow_private_forwarding: true,
        allow_insecure_http_forwarding: true,
    };
    config.cluster.nodes.insert("node-a".into(), trusted);
    let registry = Some(Arc::new(HealthRegistry::new()));
    let app = crate::server::routes::cancel_route_test_app(
        config,
        Some(pool.clone()),
        registry,
        "node-b",
    );

    let request = json!({"node": "node-b", "endpoint": "none", "pane_id": "w1:p2",
        "parent_channel_id": "826500"})
    .to_string();
    let (post, get) = (("POST", ADOPT), ("GET", ADOPT));
    let release = ("DELETE", "/sessions/adopt-external/826501");
    let force = (
        "DELETE",
        "/sessions/adopt-external/826501?force_offline=true",
    );
    let page = Some("http://node-b:8791");
    let cases = [
        (post, REMOTE, "node-a", None, 404, "endpoint_unknown"),
        (release, REMOTE, "node-a", None, 404, "not_adopted"),
        (post, "100.64.0.6:1234", "node-a", None, 401, "unauthorized"),
        (post, REMOTE, "node-c", None, 401, "unauthorized"),
        (post, REMOTE, "node-a", page, 401, "unauthorized"),
        (
            release,
            "100.64.0.6:1234",
            "node-a",
            None,
            401,
            "unauthorized",
        ),
        (get, REMOTE, "node-a", None, 403, "forbidden"),
        (force, REMOTE, "node-a", None, 403, "forbidden"),
    ];
    let mut wrong = Vec::new();
    for (route, peer, node, origin, status, result) in cases {
        let mut headers = vec![
            JSON,
            ("x-agentdesk-forwarded-by", node),
            ("x-agentdesk-session-owner", "node-b"),
        ];
        headers.extend(origin.map(|origin| ("origin", origin)));
        let (got, reply) = send_to(&app, route, peer, &headers, &request).await;
        if (got.as_u16(), reply["result"].as_str()) != (status, Some(result)) {
            wrong.push(format!(
                "{route:?} from {peer} as {node} {origin:?}: {got} {reply}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    pool.close().await;
    db.drop().await;
}

/// Request headers, then the status and `result` the route must answer.
type Case<'a> = (&'a [(&'a str, &'a str)], u16, Option<&'a str>);

async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    addr
}

/// One POST over a real loopback connection, as the CLI or a browser would send it.
async fn http(addr: SocketAddr, headers: &[(&str, &str)]) -> (u16, Value) {
    http_to(addr, "/herdr/terminate", headers).await
}

async fn http_to(addr: SocketAddr, path: &str, headers: &[(&str, &str)]) -> (u16, Value) {
    let payload = body("k", "n");
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\n\
         content-type: application/json\r\ncontent-length: {}\r\n",
        payload.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(&payload);
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let raw = String::from_utf8_lossy(&raw);
    let status = raw[9..12].parse().unwrap();
    let reply = raw.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    (status, serde_json::from_str(reply).unwrap_or(Value::Null))
}

// With a token only the operator Bearer reaches the switch (a loopback Referer is refused);
// without one a loopback peer does, and a route outside the auth middleware admits nobody.
#[test]
fn act_route_token_mode_requires_server_admin() {
    if !in_child(concat!(
        module_path!(),
        "::act_route_token_mode_requires_server_admin"
    )) {
        return;
    }
    switch(false);
    current_thread().block_on(async {
        let pool = closed_pool().await;
        let registry = Some(Arc::new(HealthRegistry::new()));
        let local = format!("http://127.0.0.1:{}", config(None).server.port);
        let referer = format!("{local}/");
        let (bearer, wrong) = (format!("Bearer {TOKEN}"), "Bearer nope".to_string());
        let token = serve(app(Some(TOKEN), registry.clone(), Some(pool.clone()))).await;
        let result = |reply: Value| reply["result"].as_str().map(str::to_string);
        let cases: [Case; 4] = [
            (&[("origin", local.as_str())], 403, Some("forbidden")),
            (&[("referer", referer.as_str())], 401, Some("unauthorized")),
            (&[("authorization", bearer.as_str())], 409, Some("disabled")),
            (&[("authorization", wrong.as_str())], 401, None),
        ];
        for (headers, status, expected) in cases {
            let (got, reply) = http(token, headers).await;
            assert_eq!(
                (got, result(reply.clone())),
                (status, expected.map(str::to_string)),
                "{headers:?}: {reply}"
            );
            let (status, expected) = match status {
                409 => (400, Some("bad_request")),
                refused => (refused, expected),
            };
            let (got, reply) = http_to(token, ADOPT, headers).await;
            assert_eq!(
                (got, result(reply.clone())),
                (status, expected.map(str::to_string)),
                "adopt {headers:?}: {reply}"
            );
        }
        for token in [None, Some("")] {
            let open = serve(app(token, registry.clone(), Some(pool.clone()))).await;
            assert_eq!(http(open, &[]).await.0, 409, "{token:?} is the open mode");
        }
        for token in [None, Some(TOKEN)] {
            let bare = Router::new()
                .route("/herdr/terminate", axum::routing::post(super::terminate))
                .with_state(state(token, pool.clone()));
            let addr = serve(bare).await;
            let headers = [("authorization", bearer.as_str())];
            let (status, reply) = http(addr, &headers).await;
            assert_eq!(
                (status, result(reply)),
                (401, Some("unauthorized".into())),
                "{token:?}"
            );
        }
    });
}

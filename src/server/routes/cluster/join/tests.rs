use super::*;
use crate::config::{ClusterNodeConfig, Config, PeerFilterMode};
use crate::server::routes::compose_api_router;
use crate::test_support::wait::{WAIT_CAP, await_within};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Request, StatusCode, header},
};
use serde_json::json;
use std::sync::Arc;
use tower::ServiceExt;

const GUIDE: &str = "/api/cluster/join-instructions";
const HUB_ORIGIN: &str = "https://hub.example-tailnet.ts.net";
const TOKEN: &str = "fixture-admin-only";
const PASSWORD: &str = "fixture-database-only";

fn app(config: Config, pg_pool: Option<sqlx::PgPool>) -> Router {
    let state = AppState {
        config: Arc::new(config),
        pg_pool,
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: None,
        cluster_instance_id: Some("hub".into()),
    };
    Router::new().nest("/api", compose_api_router(state.clone()).with_state(state))
}

fn request(method: &str, path: &str, peer: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "hub.example-tailnet.ts.net")
        .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
        .body(Body::empty())
        .unwrap()
}

async fn reply(app: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let response = await_within(app.clone().oneshot(request), WAIT_CAP)
        .await
        .unwrap();
    let (meta, body) = response.into_parts();
    let bytes = await_within(to_bytes(body, 32 * 1024), WAIT_CAP)
        .await
        .unwrap();
    (
        meta.status,
        meta.headers,
        serde_json::from_slice(&bytes).unwrap(),
    )
}

#[test]
fn hub_address_requires_an_exact_operator_owned_tailnet_origin() {
    let mut config = ClusterConfig::default();
    let advertise = |url: &str| {
        json!({
            "instance_id": "hub", "status": "online", "effective_role": "leader",
            "api_base_url": url,
        })
    };
    let hub = [advertise(HUB_ORIGIN)];
    assert!(matches!(
        guide(&config, Some("elsewhere"), &hub),
        JoinInstructions::TailnetOriginUnavailable
    ));
    config.nodes.insert(
        "hub".into(),
        ClusterNodeConfig {
            trusted_forward_origin: Some(HUB_ORIGIN.into()),
            ..Default::default()
        },
    );
    assert!(matches!(
        guide(&config, Some("elsewhere"), &hub),
        JoinInstructions::Ready { .. }
    ));
    config.api_base_url = Some(HUB_ORIGIN.into());
    assert!(matches!(
        guide(&config, Some("hub"), &hub),
        JoinInstructions::Ready { .. }
    ));
    assert!(matches!(
        guide(
            &config,
            Some("hub"),
            &[advertise("https://other.example-tailnet.ts.net")]
        ),
        JoinInstructions::TailnetOriginUnavailable
    ));
    let mut offline = hub[0].clone();
    offline["status"] = json!("offline");
    assert!(matches!(
        guide(&config, Some("hub"), &[offline]),
        JoinInstructions::HubUnavailable
    ));
    assert!(matches!(
        guide(&config, Some("hub"), &[hub[0].clone(), hub[0].clone()]),
        JoinInstructions::HubUnavailable
    ));
    for invalid in [
        "https://hub.example-tailnet.ts.net/config",
        "https://hub.example-tailnet.ts.net?fixture-secret",
        "https://hub.example-tailnet.ts.net#fixture-secret",
        "https://user:fixture-secret@hub.example-tailnet.ts.net",
        "https://hub.example-tailnet.ts.net.invalid",
        "https://192.0.2.10",
        "https://127.0.0.1",
        "https://100.128.0.2",
        "https://[fd00::20]",
    ] {
        assert!(tailnet_origin(invalid).is_none(), "{invalid}");
    }
    for expected in [
        HUB_ORIGIN,
        "http://100.64.0.7:8791",
        "https://[fd7a:115c:a1e0::7]",
    ] {
        assert_eq!(tailnet_origin(expected).as_deref(), Some(expected));
    }
}

#[tokio::test]
async fn node_setup_checks_operator_before_registry_and_outbound_work() {
    let router = app(Config::default(), None);
    for (method, path) in [("GET", GUIDE), ("POST", "/api/cluster/nodes/runner/probe")] {
        for peer in ["192.0.2.10:9876", "192.168.0.10:9876"] {
            let (status, _, _) = reply(&router, request(method, path, peer)).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }

        let mut proxied = request(method, path, "100.64.0.7:9876");
        proxied
            .headers_mut()
            .insert("x-forwarded-for", "100.64.0.8".parse().unwrap());
        assert_eq!(reply(&router, proxied).await.0, StatusCode::FORBIDDEN);
        let mut cross_site = request(method, path, "100.64.0.7:9876");
        cross_site
            .headers_mut()
            .insert(header::ORIGIN, "https://elsewhere.invalid".parse().unwrap());
        assert_eq!(reply(&router, cross_site).await.0, StatusCode::FORBIDDEN);
    }
    for peer in ["127.0.0.1:9876", "100.64.0.7:9876"] {
        let (status, headers, body) = reply(&router, request("GET", GUIDE, peer)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(body, json!({"status": "cluster_disabled"}));
    }
    let mut config = Config::default();
    config.server.peer_filter = PeerFilterMode::Log;
    let relaxed = app(config, None);
    assert_eq!(
        reply(&relaxed, request("GET", GUIDE, "100.64.0.7:9876"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn join_instructions_never_export_secrets_and_new_runner_appears_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    await_within(
        sqlx::query("INSERT INTO worker_nodes(instance_id,status,role,effective_role,capabilities,last_heartbeat_at) VALUES ('hub','online','leader','leader',$1,NOW())")
            .bind(json!({"agentdesk_api":{"base_url":HUB_ORIGIN},"local_fixture_value":PASSWORD}))
            .execute(&pool), WAIT_CAP,
    ).await.unwrap();
    let mut config = Config::default();
    config.server.auth_token = Some(TOKEN.into());
    config.database.password = Some(PASSWORD.into());
    config.cluster.enabled = true;
    config.cluster.api_base_url = Some(HUB_ORIGIN.into());
    let router = app(config, Some(pool.clone()));
    assert_eq!(
        reply(&router, request("GET", GUIDE, "100.64.0.7:9876"))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );

    let admin = |path: &str| {
        let mut req = request("GET", path, "100.64.0.7:9876");
        req.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {TOKEN}").parse().unwrap(),
        );
        req
    };
    let (status, headers, body) = reply(&router, admin(GUIDE)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        body,
        json!({"status":"ready","hub_instance_id":"hub","hub_tailnet_origin":HUB_ORIGIN})
    );
    assert!(!body.to_string().contains(TOKEN));
    assert!(!body.to_string().contains(PASSWORD));

    let list = "/api/cluster/nodes";
    let (_, _, old) = reply(&router, admin(list)).await;
    assert_eq!(old["nodes"].as_array().unwrap().len(), 1);
    await_within(
        sqlx::query("INSERT INTO worker_nodes(instance_id,status,role,effective_role,capabilities,last_heartbeat_at) VALUES ('runner-a','online','worker','worker','{}'::jsonb,NOW())")
            .execute(&pool), WAIT_CAP,
    ).await.unwrap();
    let (status, _, joined) = reply(&router, admin(list)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        joined["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| { node["instance_id"] == "runner-a" && node["status"] == "online" })
    );
    drop(router);
    pool.close().await;
    fixture.drop().await;
}

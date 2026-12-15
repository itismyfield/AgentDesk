use super::*;
use crate::cluster_join::RunnerJoin;
use crate::config::{
    BrowserGuardMode, ClusterConfig, ClusterNodeConfig, ClusterRole, Config, PeerFilterMode,
};
use crate::test_support::wait::{WAIT_CAP, await_within};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Request, StatusCode, header},
};
use serde_json::json;
use std::{net::SocketAddr, sync::Arc};
use tower::ServiceExt;

const GUIDE: &str = "/api/cluster/join-instructions";
const HUB_ORIGIN: &str = "https://hub.example-tailnet.ts.net";
const TOKEN: &str = "fixture-admin-only";
const PASSWORD: &str = "fixture-database-only";

fn app(mut config: Config, pg_pool: Option<sqlx::PgPool>, dir: &std::path::Path) -> Router {
    config.server.host = "hub.example-tailnet.ts.net".into();
    config.data.dir = dir.join("data");
    let state = state(config, pg_pool, Some("hub"));
    crate::server::web_surface::router(state, &dir.join("dashboard"), false)
}

fn state(config: Config, pg_pool: Option<sqlx::PgPool>, local: Option<&str>) -> AppState {
    AppState {
        config: Arc::new(config),
        pg_pool,
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: None,
        cluster_instance_id: local.map(str::to_owned),
    }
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
    let postgres = PostgresTarget::new("db.example-tailnet.ts.net", 5432, "agentdesk").unwrap();
    let guide = |config: &ClusterConfig, local: Option<&str>, nodes: &[Value]| {
        let mut settings = Config::default();
        settings.cluster = config.clone();
        super::guide(&state(settings, None, local), nodes, Some(postgres.clone()))
    };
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
    let env = crate::config::TestEnvVarGuard::set_path(
        "AGENTDESK_CLUSTER_API_BASE_URL",
        std::path::Path::new(HUB_ORIGIN),
    );
    assert!(matches!(
        guide(&config, Some("hub"), &hub),
        JoinInstructions::Ready { .. }
    ));
    drop(env);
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
async fn cluster_setup_uses_the_protected_web_surface() {
    let dir = tempfile::tempdir().unwrap();
    let router = app(Config::default(), None, dir.path());
    for (method, path, allowed_status) in [
        ("GET", GUIDE, StatusCode::OK),
        (
            "POST",
            "/api/cluster/nodes/runner/probe",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        for peer in ["192.0.2.10:9876", "192.168.0.10:9876"] {
            let mut outside = request(method, path, peer);
            outside
                .headers_mut()
                .insert("x-forwarded-for", "100.64.0.8".parse().unwrap());
            let (status, _, body) = reply(&router, outside).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert_eq!(body["code"], "peer_not_allowed");
        }
        let serve = || {
            let mut req = request(method, path, "127.0.0.1:9876");
            req.headers_mut()
                .insert("x-forwarded-for", "100.64.0.8".parse().unwrap());
            req
        };
        let mut other_proxy = serve();
        other_proxy
            .headers_mut()
            .insert(header::HOST, "localhost".parse().unwrap());
        let (status, _, body) = reply(&router, other_proxy).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], "cluster_setup_not_allowed");

        let mut forwarded_tailnet_socket = request(method, path, "100.64.0.7:9876");
        forwarded_tailnet_socket
            .headers_mut()
            .insert(header::FORWARDED, "for=127.0.0.1".parse().unwrap());
        assert_eq!(
            reply(&router, forwarded_tailnet_socket).await.0,
            StatusCode::FORBIDDEN
        );

        let mut cross_site = serve();
        cross_site
            .headers_mut()
            .insert("sec-fetch-site", "cross-site".parse().unwrap());
        let (status, _, body) = reply(&router, cross_site).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], "cross_site_request");
        let mut foreign_origin = serve();
        foreign_origin
            .headers_mut()
            .insert(header::ORIGIN, "https://localhost".parse().unwrap());
        assert_eq!(
            reply(&router, foreign_origin).await.0,
            StatusCode::FORBIDDEN
        );
        let mut plaintext_origin = serve();
        plaintext_origin.headers_mut().insert(
            header::ORIGIN,
            "http://hub.example-tailnet.ts.net".parse().unwrap(),
        );
        assert_eq!(
            reply(&router, plaintext_origin).await.0,
            StatusCode::FORBIDDEN
        );
        let mut same_origin = serve();
        same_origin
            .headers_mut()
            .insert(header::ORIGIN, HUB_ORIGIN.parse().unwrap());
        let (status, headers, _) = reply(&router, same_origin).await;
        assert_eq!(status, allowed_status);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(reply(&router, serve()).await.0, allowed_status);
        let mut scoped_v6 = request(method, path, "[fd7a:115c:a1e0::1]:9876");
        let ip = "fd7a:115c:a1e0::1".parse().unwrap();
        scoped_v6
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::V6(std::net::SocketAddrV6::new(
                ip, 9876, 0, 2,
            ))));
        assert_eq!(reply(&router, scoped_v6).await.0, StatusCode::FORBIDDEN);
        assert_eq!(
            reply(&router, request(method, path, "100.64.0.7:9876"))
                .await
                .0,
            allowed_status
        );
    }
    for (peer_filter, browser_guard) in [
        (PeerFilterMode::Log, BrowserGuardMode::Enforce),
        (PeerFilterMode::Off, BrowserGuardMode::Enforce),
        (PeerFilterMode::TailnetOnly, BrowserGuardMode::Log),
    ] {
        let mut config = Config::default();
        config.server.peer_filter = peer_filter;
        config.server.browser_guard = browser_guard;
        let relaxed = app(config, None, dir.path());
        assert_eq!(
            reply(&relaxed, request("GET", GUIDE, "100.64.0.7:9876"))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }
}

#[tokio::test]
async fn join_instructions_never_export_secrets_and_new_runner_appears_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let postgres = PostgresTarget::from_options(&pool.connect_options());
    let mut config = Config::default();
    config.server.auth_token = Some(TOKEN.into());
    config.database.password = Some(PASSWORD.into());
    config.cluster.enabled = true;
    config.cluster.instance_id = Some("hub".into());
    config.cluster.role = ClusterRole::Hub;
    config.cluster.api_base_url = Some(HUB_ORIGIN.into());
    config
        .cluster
        .capabilities
        .insert("local_fixture_value".into(), json!(PASSWORD));
    await_within(
        node_registry::register_boot_for_tests(&pool, &config, ClusterRole::Hub),
        WAIT_CAP,
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let router = app(config, Some(pool.clone()), dir.path());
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
    let expected = postgres.as_ref().map_or_else(
        || json!({"status":"postgres_target_unavailable"}),
        |postgres| {
            json!({"status":"ready","hub_instance_id":"hub","hub_tailnet_origin":HUB_ORIGIN,
            "postgres":postgres,"trusted_forward_origin":HUB_ORIGIN})
        },
    );
    assert_eq!(body, expected);
    assert!(!body.to_string().contains(TOKEN));
    assert!(!body.to_string().contains(PASSWORD));

    let list = "/api/cluster/nodes";
    let (_, _, old) = reply(&router, admin(list)).await;
    assert_eq!(old["nodes"].as_array().unwrap().len(), 1);
    let runner = RunnerJoin {
        hub_id: "hub".into(),
        hub_origin: HUB_ORIGIN.into(),
        runner_id: "runner-a".into(),
        runner_origin: "https://runner-a.example-tailnet.ts.net".into(),
        postgres: postgres.unwrap_or_else(|| {
            PostgresTarget::new("db.example-tailnet.ts.net", 5432, "agentdesk").unwrap()
        }),
    };
    runner
        .verify_registry(old["nodes"].as_array().unwrap())
        .unwrap();
    let config = runner.prepare().unwrap();
    assert_eq!(
        config.cluster.runtime_profile,
        crate::config::RuntimeProfile::Runner
    );
    await_within(
        node_registry::register_boot_for_tests(&pool, &config, ClusterRole::Runner),
        WAIT_CAP,
    )
    .await
    .unwrap();
    let (status, _, joined) = reply(&router, admin(list)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        joined["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node["instance_id"] == "runner-a"
                && node["status"] == "online"
                && node["api_base_url"] == runner.runner_origin)
    );
    assert_eq!(
        runner.verify_registry(joined["nodes"].as_array().unwrap()),
        Err("the runner ID is already registered; choose a new ID")
    );
    drop(router);
    pool.close().await;
    fixture.drop().await;
}

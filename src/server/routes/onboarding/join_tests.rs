use super::*;
use crate::cluster_join::{RunnerJoin, tailnet_origin};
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
use std::{
    net::{Ipv6Addr, SocketAddr},
    sync::Arc,
};
use tower::ServiceExt;

const GUIDE: &str = "/api/cluster/join-instructions";
const HUB_ORIGIN: &str = "https://node-a.tail1234.ts.net";
const TAILNET_V6: Ipv6Addr = Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 7);
const TOKEN: &str = "fixture-admin-only";
const PASSWORD: &str = "fixture-database-only";

fn app(
    mut config: Config,
    pg_pool: Option<sqlx::PgPool>,
    dir: &std::path::Path,
    local: &str,
) -> Router {
    config.server.host = "node-a.tail1234.ts.net".into();
    config.data.dir = dir.join("data");
    let state = state(config, pg_pool, Some(local));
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
        .header(header::HOST, "node-a.tail1234.ts.net")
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
fn add_device_advertises_the_tailnet_host_with_the_loopback_databases_port_and_name() {
    let db = PgConnectOptions::new_without_pgpass()
        .host("127.0.0.1")
        .port(5544)
        .username("local_user")
        .password(PASSWORD)
        .database("cluster_data");
    let v6_origin = format!("https://[{TAILNET_V6}]:8443");
    let v6_host = TAILNET_V6.to_string();
    for (origin, host) in [
        (HUB_ORIGIN, "node-a.tail1234.ts.net"),
        ("http://100.64.0.7:8791", "100.64.0.7"),
        (v6_origin.as_str(), v6_host.as_str()),
    ] {
        let mut config = Config::default();
        config.cluster.api_base_url = Some(origin.into());
        let nodes = [json!({
            "instance_id": "hub", "status": "online", "effective_role": "leader",
            "api_base_url": origin,
        })];
        let instructions = guide(&state(config, None, Some("hub")), &nodes, &db);
        assert_eq!(
            json!(instructions),
            json!({
                "status": "ready", "hub_instance_id": "hub",
                "hub_tailnet_origin": origin, "trusted_forward_origin": origin,
                "postgres": {"host": host, "port": 5544, "database": "cluster_data"},
            })
        );
    }
}

#[test]
fn hub_address_requires_an_exact_operator_owned_tailnet_origin() {
    let db = PgConnectOptions::new_without_pgpass()
        .host("db.example.test")
        .port(5432)
        .database("agentdesk");
    let guide = |config: &ClusterConfig, local: Option<&str>, nodes: &[Value]| {
        let mut settings = Config::default();
        settings.cluster = config.clone();
        super::guide(&state(settings, None, local), nodes, &db)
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
    let mut settings = Config::default();
    settings.cluster = config.clone();
    let remote = state(settings, None, Some("elsewhere"));
    for host in ["127.0.0.1", "::"] {
        let options = db.clone().host(host);
        assert!(PostgresTarget::from_options(&options).is_none());
        assert_eq!(
            json!(super::guide(&remote, &hub, &options))["postgres"],
            json!({"host": "node-a.tail1234.ts.net", "port": 5432, "database": "agentdesk"})
        );
    }
    for options in [
        db.clone().socket("/tmp/fixture"),
        db.clone().host("/tmp/fixture"),
        db.clone().database("invalid database"),
        db.clone().port(0),
    ] {
        assert!(matches!(
            super::guide(&remote, &hub, &options),
            JoinInstructions::PostgresTargetUnavailable
        ));
    }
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
        guide(&config, Some("hub"), &[advertise("https://100.64.0.5")]),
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
        "https://node-a.tail1234.ts.net/config",
        "https://node-a.tail1234.ts.net?fixture-secret",
        "https://node-a.tail1234.ts.net#fixture-secret",
        "https://user:fixture-secret@node-a.tail1234.ts.net",
        "https://node-a.tail1234.ts.net.invalid",
        "https://192.0.2.10",
        "https://127.0.0.1",
        "https://100.128.0.2",
    ] {
        assert!(tailnet_origin(invalid).is_none(), "{invalid}");
    }
    for expected in [HUB_ORIGIN, "http://100.64.0.7:8791"] {
        assert_eq!(tailnet_origin(expected).as_deref(), Some(expected));
    }
    for (ip, accepted) in [
        (Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 0x20), false),
        (TAILNET_V6, true),
    ] {
        let origin = format!("https://[{ip}]");
        assert_eq!(
            tailnet_origin(&origin).as_deref(),
            accepted.then_some(origin.as_str()),
            "{origin}"
        );
    }
}

#[tokio::test]
async fn cluster_setup_uses_the_protected_web_surface() {
    let dir = tempfile::tempdir().unwrap();
    let router = app(Config::default(), None, dir.path(), "hub");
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
            "http://node-a.tail1234.ts.net".parse().unwrap(),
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
        let relaxed = app(config, None, dir.path(), "hub");
        assert_eq!(
            reply(&relaxed, request("GET", GUIDE, "100.64.0.7:9876"))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }
}

#[tokio::test]
async fn runner_join_prepares_trusted_http_tailnet_hub() {
    let runner = RunnerJoin {
        hub_id: "hub".into(),
        hub_origin: "http://100.64.0.7:8791".into(),
        runner_id: "runner-a".into(),
        runner_origin: "https://100.64.0.11".into(),
        postgres: PostgresTarget::new("100.64.0.8", 5432, "agentdesk").unwrap(),
    };
    let config = runner.prepare().unwrap();
    crate::services::session_forwarding::build_trusted_target(
        &config.cluster,
        &runner.hub_id,
        &runner.hub_origin,
        "session_forwarding",
        &json!({"agentdesk_api":{"session_forwarding":true}}),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn join_instructions_never_export_secrets_and_new_runner_appears_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let db = pool.connect_options();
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
    let router = app(config, Some(pool.clone()), dir.path(), "hub");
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
    let postgres = PostgresTarget::new(
        "node-a.tail1234.ts.net",
        db.get_port(),
        db.get_database().unwrap(),
    )
    .unwrap();
    let expected = if db.get_socket().is_some() || db.get_host().starts_with('/') {
        json!({"status":"postgres_target_unavailable"})
    } else {
        json!({"status":"ready","hub_instance_id":"hub","hub_tailnet_origin":HUB_ORIGIN,
            "postgres":postgres,"trusted_forward_origin":HUB_ORIGIN})
    };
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
        runner_origin: "https://100.64.0.11".into(),
        postgres,
    };
    runner
        .verify_registry(old["nodes"].as_array().unwrap())
        .unwrap();
    let config = runner.prepare().unwrap();
    assert!(!config.cluster.nodes["hub"].allow_insecure_http_forwarding);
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

#[cfg(unix)]
#[tokio::test]
async fn node_readiness_reprobe_refreshes_only_verified_target_pg() {
    use crate::services::cluster::readiness::ProbeFlightForTests;
    use crate::test_support::wait::recv_within;
    use axum::{
        middleware::{from_fn_with_state, map_request},
        routing::post,
    };
    use std::{
        sync::{
            Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    async fn call(app: &Router, id: &str, body: &'static str) -> (u16, Value) {
        let mut req = request(
            "POST",
            &format!("/api/cluster/nodes/{id}/probe"),
            "127.0.0.1:9876",
        );
        req.headers_mut()
            .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        *req.body_mut() = Body::from(body);
        let reply = await_within(app.clone().oneshot(req), WAIT_CAP)
            .await
            .unwrap();
        let status = reply.status().as_u16();
        let bytes = to_bytes(reply.into_body(), 4096).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _seam =
        crate::services::session_forwarding::loopback_seam::allow_loopback_for_test(address);
    let origin = format!("http://{address}");
    let old = chrono::Utc::now().timestamp_millis() - 30_000;
    let previous = json!({
        "agentdesk_api":{"base_url":origin, "node_probe_v1":true},
        "running_build":{"boot_id":"registered-boot"},
        "execution_readiness":{"boot_id":"registered-boot", "observed_at_ms":old, "expires_at_ms":old+120_000,
            "providers":{"codex":{"cli_installed":false, "cli_usable":false}}}
    });
    for (id, status) in [
        ("worker", "online"),
        ("other", "online"),
        ("offline", "offline"),
    ] {
        sqlx::query("INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at) VALUES ($1, $2, $3, NOW())")
            .bind(id).bind(status).bind(&previous).execute(&pool).await.unwrap();
    }
    let mut config = crate::config::Config::default();
    config.cluster.enabled = true;
    config.cluster.lease_ttl_secs = 60;
    config.cluster.nodes.insert(
        "worker".into(),
        crate::config::ClusterNodeConfig {
            trusted_forward_origin: Some(origin),
            allow_private_forwarding: true,
            allow_insecure_http_forwarding: true,
            ..Default::default()
        },
    );
    let tx = crate::eventbus::new_broadcast();
    let state = crate::server::routes::AppState {
        pg_pool: None,
        config: Arc::new(config.clone()),
        batch_buffer: crate::eventbus::spawn_batch_flusher(tx.clone()),
        broadcast_tx: tx,
        health_registry: None,
        cluster_instance_id: Some("worker".into()),
    };
    let mode = Arc::new(Mutex::new("fresh"));
    let calls = Arc::new(AtomicUsize::new(0));
    let current = mode.clone();
    let collector = calls.clone();
    let receiver = Router::new().route("/internal/node-probe/readiness", post(
        move |headers: HeaderMap, Json(request): Json<Value>| {
            let case = *current.lock().unwrap();
            collector.fetch_add(1, Ordering::SeqCst);
            async move {
                assert!(!headers.contains_key(header::AUTHORIZATION));
                assert_eq!(headers["x-agentdesk-forwarded-by"], "leader");
                assert_eq!(headers["x-agentdesk-session-owner"], "worker");
                assert_eq!(request["boot_id"], "registered-boot");
                assert_eq!(request["protocol"], 2);
                if case == "delay" {
                    std::future::pending::<()>().await;
                }
                let now = chrono::Utc::now().timestamp_millis();
                let mut reply = json!({
                    "protocol":2,"request_id":request["request_id"],"instance_id":"worker","boot_id":"registered-boot",
                    "evidence":{"observed_at_ms":now,"expires_at_ms":now+120_000,
                        "providers":{"codex":{"cli_installed":true,"cli_usable":true,"version":"2.5.0",
                            "credential_present":false,"failure":"credentials_missing"}}}
                });
                match case {
                    "old" => reply = json!({"protocol":1,"instance_id":"worker"}),
                    "instance" => reply["instance_id"] = json!("other"),
                    "boot" => reply["boot_id"] = json!("restarted"),
                    "echo" => reply["request_id"] = json!(uuid::Uuid::new_v4()),
                    "path" => reply["evidence"]["providers"]["codex"]["version"] = json!("/tmp/provider"),
                    "stale" => {
                        reply["evidence"]["observed_at_ms"] = json!(old);
                        reply["evidence"]["expires_at_ms"] = json!(old+120_000);
                    }
                    _ => (),
                }
                (StatusCode::OK, Json(reply))
            }
        },
    )).route_layer(from_fn_with_state(state, crate::server::routes::auth::auth_middleware));
    let peer = mode.clone();
    let receiver = Router::new().nest("/api", receiver).layer(map_request(
        move |mut request: Request<Body>| {
            if *peer.lock().unwrap() != "unauthorized" {
                let address: SocketAddr = "100.64.0.7:40000".parse().unwrap();
                request.extensions_mut().insert(ConnectInfo(address));
            }
            async move { request }
        },
    ));
    let server = tokio::spawn(async move {
        axum::serve(listener, receiver.into_make_service())
            .await
            .unwrap()
    });
    let dir = tempfile::tempdir().unwrap();
    let dashboard = |config| app(config, Some(pool.clone()), dir.path(), "leader");
    let app = dashboard(config.clone());
    config.server.auth_token = Some("probe-fixture-token".into());
    assert_eq!(call(&dashboard(config), "worker", "").await.0, 401);
    assert_eq!(call(&app, "worker", "{}").await.0, 400);
    for (id, status, code) in [
        ("missing", 404, "node_unregistered"),
        ("offline", 503, "node_offline"),
        ("other", 502, "untrusted_target"),
    ] {
        assert_eq!(call(&app, id, "").await, (status, json!({"code":code})));
    }
    *mode.lock().unwrap() = "unauthorized";
    assert_eq!(
        call(&app, "worker", "").await,
        (502, json!({"code":"auth_failed"}))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    *mode.lock().unwrap() = "fresh";
    let (status, updated) = call(&app, "worker", "").await;
    assert_eq!(status, 200, "{updated}");
    assert!(updated["observed_at_ms"].as_i64().unwrap() > old);
    assert_eq!(
        updated["providers"]["codex"],
        json!({
            "cli_installed":true,"cli_usable":true,"version":"2.5.0",
            "credential_present":false,"failure":"credentials_missing"
        })
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    for (case, status, code) in [
        ("old", 501, "unsupported"),
        ("instance", 409, "identity_mismatch"),
        ("boot", 409, "identity_mismatch"),
        ("echo", 409, "identity_mismatch"),
        ("path", 502, "invalid_response"),
        ("stale", 409, "evidence_stale"),
        ("delay", 504, "timeout"),
    ] {
        *mode.lock().unwrap() = case;
        assert_eq!(
            call(&app, "worker", "").await,
            (status, json!({"code":code})),
            "{case}"
        );
    }
    for id in ["worker", "other", "offline"] {
        let saved: Value =
            sqlx::query_scalar("SELECT capabilities FROM worker_nodes WHERE instance_id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(saved, previous);
    }
    server.abort();
    let _ = await_within(server, WAIT_CAP).await;
    drop(app);
    pool.close().await;
    fixture.drop().await;

    let flight = ProbeFlightForTests::new();
    let (release, gate) = std::sync::mpsc::channel();
    let mut first = flight.subscribe(move || {
        use crate::services::process::{self, GroupStop, ProcessGroupProbe};
        let ticket = recv_within(&gate, WAIT_CAP);
        let mut command = std::process::Command::new("sleep");
        command.arg("30");
        process::configure_child_process_group(&mut command);
        let child = command.spawn().unwrap();
        let pid = child.id();
        let captured =
            process::capture_group_output(child, Duration::from_millis(25), 64, || false).unwrap();
        assert_eq!(captured.stop, GroupStop::TimedOut);
        assert_eq!(process::process_group_probe(pid), ProcessGroupProbe::Gone);
        ticket
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(10), first.changed())
            .await
            .is_err()
    );
    drop(first);
    for _ in 0..16 {
        drop(flight.subscribe(|| panic!("overlapping collector")));
    }
    let mut joined = flight.subscribe(|| panic!("lost in-flight collector"));
    release.send(1_usize).unwrap();
    assert_eq!(
        *await_within(joined.wait_for(Option::is_some), WAIT_CAP)
            .await
            .unwrap(),
        Some(1)
    );
}

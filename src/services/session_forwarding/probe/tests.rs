use crate::services::session_forwarding::ForwardCallerContext;
use crate::services::session_forwarding::probe::{
    TrustedForwardTargetForTest as TrustedForwardTarget, probe_for_test as probe,
    probe_target_for_test as probe_target,
};
use axum::Router;
use axum::extract::{ConnectInfo, Request};
use axum::http::header;
use axum::middleware::{Next, from_fn, from_fn_with_state, map_request};
use axum::routing::get;
use serde_json::json;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn context() -> ForwardCallerContext {
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some("probe-fixture-token".into());
    ForwardCallerContext {
        pg_pool: None,
        config: Arc::new(config),
        cluster_instance_id: Some("leader".into()),
    }
}

#[tokio::test]
async fn reachability_requires_trusted_origin_before_any_credentials_are_sent() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = json!({"instance_id":"worker","status":"online",
        "api_base_url":format!("http://{}",listener.local_addr().unwrap()),
        "capabilities":{"agentdesk_api":{"node_probe_v1":true}}});
    let result = probe(&context(), &node).await;
    assert_eq!(
        result["reachability_status"],
        "trusted_forward_origin_missing"
    );
    assert_eq!(result["reachability_verified"], false);
    assert_eq!(result["trust_validated"], false);
    assert!(
        tokio::time::timeout(Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn reachability_checks_authenticated_response_identity_and_protocol() {
    for (status, body, expected) in [
        (
            "200 OK",
            json!({"protocol":1,"instance_id":"worker"}),
            Ok(()),
        ),
        (
            "200 OK",
            json!({"protocol":1,"instance_id":"wrong"}),
            Err("forwarding_probe_identity_mismatch"),
        ),
        (
            "401 Unauthorized",
            json!({}),
            Err("forwarding_probe_auth_failed"),
        ),
        (
            "403 Forbidden",
            json!({}),
            Err("forwarding_probe_auth_failed"),
        ),
        (
            "200 OK",
            json!({"protocol":2,"instance_id":"worker"}),
            Err("forwarding_probe_identity_mismatch"),
        ),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut connection, _) = listener.accept().await.unwrap();
            let mut bytes = vec![0; 8192];
            let count = connection.read(&mut bytes).await.unwrap();
            let request = String::from_utf8_lossy(&bytes[..count]).to_ascii_lowercase();
            assert!(request.contains("authorization: bearer probe-fixture-token"));
            assert!(request.contains("x-agentdesk-session-owner: worker"));
            let body = body.to_string();
            connection.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        });
        let target = TrustedForwardTarget::for_test("worker", &origin).unwrap();
        assert_eq!(probe_target(&context(), &target).await, expected);
        server.await.unwrap();
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ReceiverObservation {
    strength: &'static str,
    authorization_present: bool,
    forwarded_by: Option<String>,
    session_owner: Option<String>,
}

fn tokenless_context() -> ForwardCallerContext {
    ForwardCallerContext {
        pg_pool: None,
        config: Arc::new(crate::config::Config::default()),
        cluster_instance_id: Some("leader".into()),
    }
}

async fn probe_receiver(
    peer: Option<SocketAddr>,
) -> (
    TrustedForwardTarget,
    Arc<Mutex<Vec<ReceiverObservation>>>,
    tokio::task::JoinHandle<()>,
) {
    let config = crate::config::Config::default();
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = crate::server::routes::AppState {
        pg_pool: None,
        engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
        config: Arc::new(config),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: None,
        cluster_instance_id: Some("worker".into()),
    };
    let observations = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&observations);
    let routes = Router::new()
        .route(
            "/internal/node-probe",
            get(crate::server::routes::cluster::node_probe),
        )
        .route_layer(from_fn(move |request: Request, next: Next| {
            let observed = Arc::clone(&observed);
            async move {
                let observation = {
                    let principal = request
                        .extensions()
                        .get::<crate::api_caller_observability::RequestPrincipal>()
                        .expect("auth inserts a principal before the receiver spy");
                    let header_value = |name: &str| {
                        request
                            .headers()
                            .get(name)
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_owned)
                    };
                    ReceiverObservation {
                        strength: principal.auth_strength.as_str(),
                        authorization_present: request
                            .headers()
                            .contains_key(header::AUTHORIZATION),
                        forwarded_by: header_value("x-agentdesk-forwarded-by"),
                        session_owner: header_value("x-agentdesk-session-owner"),
                    }
                };
                observed.lock().unwrap().push(observation);
                next.run(request).await
            }
        }))
        .route_layer(from_fn_with_state(
            state.clone(),
            crate::server::routes::auth::auth_middleware,
        ));
    let app = Router::new()
        .nest("/api", routes)
        .with_state(state)
        .layer(map_request(move |mut request: Request| async move {
            if let Some(peer) = peer {
                request.extensions_mut().insert(ConnectInfo(peer));
            }
            request
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let target = TrustedForwardTarget::for_test("worker", &origin).unwrap();
    let server = tokio::spawn(async move {
        // No listener-derived ConnectInfo: a missing test injection must fail closed.
        axum::serve(listener, app.into_make_service())
            .await
            .unwrap();
    });
    (target, observations, server)
}

#[tokio::test]
async fn tokenless_probe_reaches_tailnet_authenticated_receiver() {
    let (target, observations, server) =
        probe_receiver(Some("100.64.0.7:40000".parse().unwrap())).await;
    let result = probe_target(&tokenless_context(), &target).await;
    server.abort();
    assert_eq!(result, Ok(()));
    assert_eq!(
        observations.lock().unwrap().as_slice(),
        &[ReceiverObservation {
            strength: "TailnetPeer",
            authorization_present: false,
            forwarded_by: Some("leader".into()),
            session_owner: Some("worker".into()),
        }]
    );
}

#[tokio::test]
async fn tokenless_probe_receiver_without_peer_fails_closed() {
    let (target, observations, server) = probe_receiver(None).await;
    let result = probe_target(&tokenless_context(), &target).await;
    server.abort();
    assert_eq!(result, Err("forwarding_probe_auth_failed"));
    assert!(observations.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tokenless_probe_receiver_loopback_fixture_is_detectable() {
    let (target, observations, server) =
        probe_receiver(Some("127.0.0.1:40000".parse().unwrap())).await;
    let result = probe_target(&tokenless_context(), &target).await;
    server.abort();
    assert_eq!(result, Ok(()));
    let observed = observations.lock().unwrap();
    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].strength, "Loopback");
}

#[cfg(unix)]
const OLD_SHA: &str = "e592ab6f03a120b8e915eb557092b68f096d7f17";
#[cfg(unix)]
const NEW_SHA: &str = "c8d2f74fc5c581888b966cfe663241a7b00af823";

#[cfg(unix)]
async fn listed_builds(
    state: &crate::server::routes::AppState,
) -> (serde_json::Value, serde_json::Value) {
    let state = axum::extract::State(state.clone());
    let Ok((_, axum::Json(body))) = crate::server::routes::cluster::list_nodes(state).await else {
        panic!("cluster listing failed");
    };
    let build = |id: &str| {
        let nodes = body["nodes"].as_array().unwrap();
        nodes.iter().find(|node| node["instance_id"] == id).unwrap()["running_build"].clone()
    };
    (build("new-node"), build("old-peer"))
}

/// A peer still on a binary that predates the build advertisement shows its verified build in the
/// same listing, but only while its detailed health answers for the boot its registry row names.
#[cfg(unix)]
#[tokio::test]
async fn cluster_nodes_show_a_peer_build_only_for_its_registered_boot_pg() {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _seam =
        crate::services::session_forwarding::loopback_seam::allow_loopback_for_test(address);
    let detail = Arc::new(Mutex::new(json!({"boot_incarnation": "old-boot",
        "running_binary": {"source_sha": OLD_SHA, "target": "aarch64-apple-darwin", "boot_started_at_ms": 7}})));
    let served = Arc::clone(&detail);
    let app = Router::new().route(
        "/api/health/detail",
        get(move || {
            let body = served.lock().unwrap().clone();
            async move { axum::Json(body) }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let origin = format!("http://{address}");
    for (id, capabilities) in [
        (
            "new-node",
            json!({"running_build": {"source_sha": NEW_SHA, "target": "aarch64-apple-darwin", "boot_id": "new-boot", "boot_started_at_ms": 9}}),
        ),
        (
            "old-peer",
            json!({"agentdesk_api": {"base_url": origin, "node_probe_v1": true}, "execution_readiness": {"boot_id": "old-boot"}}),
        ),
    ] {
        sqlx::query("INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at) VALUES ($1, 'online', $2, NOW())")
            .bind(id)
            .bind(capabilities)
            .execute(&pool)
            .await
            .unwrap();
    }
    let mut config = crate::config::Config::default();
    let trusted = crate::config::ClusterNodeConfig {
        trusted_forward_origin: Some(format!("{origin}/")),
        allow_private_forwarding: true,
        allow_insecure_http_forwarding: true,
        ..Default::default()
    };
    config.cluster.nodes.insert("old-peer".into(), trusted);
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = crate::server::routes::AppState {
        pg_pool: Some(pool.clone()),
        engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
        config: Arc::new(config),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: None,
        cluster_instance_id: Some("new-node".into()),
    };
    let (new, old) = listed_builds(&state).await;
    assert_eq!(new["source_sha"], NEW_SHA);
    assert_eq!(old["source_sha"], OLD_SHA);
    // The peer restarted; its health now speaks for a boot the registry row has not named.
    detail.lock().unwrap()["boot_incarnation"] = json!("restarted-boot");
    let (_, old) = listed_builds(&state).await;
    assert_eq!(
        (&old["source_sha"], &old["verification"]),
        (&json!(null), &json!("unverified"))
    );
    server.abort();
    let _ = server.await;
    let (_, old) = listed_builds(&state).await;
    assert_eq!(
        (&old["source_sha"], &old["verification"]),
        (&json!(null), &json!("unverified"))
    );
    pool.close().await;
    fixture.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn node_readiness_reprobe_refreshes_only_verified_target_pg() {
    use crate::services::cluster::readiness::ProbeFlightForTests;
    use crate::test_support::wait::{WAIT_CAP, recv_within};
    use axum::{
        Json,
        body::{Body, to_bytes},
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use serde_json::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    fn dashboard(config: crate::config::Config, pool: &sqlx::PgPool) -> Router {
        let tx = crate::eventbus::new_broadcast();
        Router::new().nest(
            "/api",
            crate::server::routes::api_router_with_pg_and_cluster(
                crate::ke_engine_test_host::policy_engine(&config).unwrap(),
                config,
                tx.clone(),
                crate::eventbus::spawn_batch_flusher(tx),
                None,
                Some(pool.clone()),
                Some("leader".into()),
            ),
        )
    }

    async fn call(app: &Router, id: &str, body: &'static str) -> (u16, Value) {
        let request = Request::builder()
            .method("POST")
            .uri(format!("/api/cluster/nodes/{id}/probe"))
            .body(Body::from(body))
            .unwrap();
        let reply = app.clone().oneshot(request).await.unwrap();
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
        engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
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
                    tokio::time::sleep(Duration::from_secs(13)).await;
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
    let receiver =
        Router::new()
            .nest("/api", receiver)
            .layer(map_request(move |mut request: Request| {
                if *peer.lock().unwrap() != "unauthorized" {
                    let address: SocketAddr = "100.64.0.7:40000".parse().unwrap();
                    request.extensions_mut().insert(ConnectInfo(address));
                }
                async move { request }
            }));
    let server = tokio::spawn(async move {
        axum::serve(listener, receiver.into_make_service())
            .await
            .unwrap()
    });
    let app = dashboard(config.clone(), &pool);
    config.server.auth_token = Some("probe-fixture-token".into());
    assert_eq!(call(&dashboard(config, &pool), "worker", "").await.0, 401);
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
    let _ = server.await;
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
    assert_eq!(*joined.wait_for(Option::is_some).await.unwrap(), Some(1));
}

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
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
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

//! Direct cancel rejects legacy home-stop envelopes before reaching the ordinary cancel service.
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::Value;
use tower::ServiceExt;

use super::super::{AppState, domains};

const TOKEN: &str = "home-stop-route-token";

pub(crate) fn app_with(
    config: crate::config::Config,
    pool: Option<sqlx::PgPool>,
    registry: Option<Arc<crate::services::discord::health::HealthRegistry>>,
    holder: &str,
) -> Router {
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = AppState {
        pg_pool: pool,
        config: Arc::new(config),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: registry,
        cluster_instance_id: Some(holder.into()),
    };
    domains::runtime::router(state.clone()).with_state(state)
}

fn app() -> Router {
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some(TOKEN.into());
    app_with(config, None, None, "holder-a")
}

pub(crate) async fn post(
    app: &Router,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (StatusCode, Value) {
    post_from_peer(app, uri, headers, body, "192.0.2.1:1234").await
}

async fn post_from_peer(
    app: &Router,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
    peer: &str,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(Method::POST).uri(uri);
    for (key, value) in headers {
        request = request.header(*key, *value);
    }
    let mut request = request.body(Body::from(body.to_owned())).unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        peer.parse::<std::net::SocketAddr>().unwrap(),
    ));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test(flavor = "current_thread")]
async fn f1_direct_cancel_refuses_the_envelope_before_the_service_and_keeps_legacy_bodies() {
    let app = app();
    super::CANCEL_SERVICE_ENTRIES.with(|count| count.set(0));
    let bearer = format!("Bearer {TOKEN}");
    let auth = [(header::AUTHORIZATION.as_str(), bearer.as_str())];
    let envelope =
        serde_json::json!({"v": 1, "request_id": "old-request", "channel_id": "5340300900",
        "provider": "claude", "expected_holder": "holder-a", "home_epoch": 7,
        "surface": "slash_stop", "intent": "user_stop", "force": false})
        .to_string();
    let uri = "/turns/5340300900/cancel";
    let (status, body) = post(&app, uri, &auth, &envelope).await;
    assert_eq!(
        super::CANCEL_SERVICE_ENTRIES.with(|count| count.get()),
        0,
        "v1 must not enter the direct cancel service"
    );
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["context"]["code"], "home_stop_envelope_on_cancel",
        "{body}"
    );
    for field in [
        "{\"request_id\":\"x\",\"force\":false}",
        "{\"home_epoch\":1}",
    ] {
        assert_eq!(
            post(&app, uri, &auth, field).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(super::CANCEL_SERVICE_ENTRIES.with(|count| count.get()), 0);
    // Legacy bodies reach the service, which here has no pool: never the envelope refusal.
    for legacy in [
        "",
        "{\"force\":true}",
        "{\"force\":false,\"note\":1}",
        "junk",
    ] {
        let (status, body) = post(&app, &format!("{uri}?force=true"), &auth, legacy).await;
        assert_ne!(status, StatusCode::BAD_REQUEST, "{legacy}: {body}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn scoped_stop_never_falls_back_to_an_unfenced_cancel() {
    let app = app();
    let path = "/turns/5340300900/cancel";
    let bearer = format!("Bearer {TOKEN}");
    let auth = [(header::AUTHORIZATION.as_str(), bearer.as_str())];
    let proof = r#"{"delegation_origin_id":"delegated-input"}"#;
    super::CANCEL_SERVICE_ENTRIES.with(|count| count.set(0));
    for (uri, body) in [
        (
            path.to_string(),
            r#"{"expected_execution_id":"discord:9:3"}"#,
        ),
        (path.to_string(), r#"{"delegation_origin_id":null}"#),
        (
            path.to_string(),
            r#"[{"delegation_origin_id":"delegated-input"}]"#,
        ),
        (path.to_string(), r#"{"delegation_origin_id":"incomplete"#),
        (format!("{path}?force=true"), proof),
        (format!("{path}?expected_execution_id=discord:9:3"), "{}"),
    ] {
        assert_eq!(
            post(&app, &uri, &auth, body).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let headers = [auth[0], ("x-agent-id", "unrelated")];
    assert_eq!(
        post(
            &app,
            path,
            &headers,
            r#"{"delegation_origin_id":"delegated-input","requester_agent_id":"secretary"}"#
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
    );
    assert!(matches!(
        post_from_peer(&app, path, &[], proof, "127.0.0.1:1234")
            .await
            .0,
        StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED
    ));
    assert_eq!(super::CANCEL_SERVICE_ENTRIES.with(|count| count.get()), 0);
}

async fn call_queued_inputs(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    let request = request.extension(super::super::auth::loopback_peer());
    let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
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
async fn channel_routes_reject_invalid_ids_before_registry_lookup() {
    use super::super::respond::channel_id;
    use serde_json::json;

    assert_eq!(channel_id(" 42 ").unwrap().get(), 42);
    let app = app_with(crate::config::Config::default(), None, None, "holder-a");
    for raw in ["0", "18446744073709551616"] {
        assert!(channel_id(raw).is_err());
        for (method, route, body) in [
            ("POST", "clear", Some(json!({"reason": "test"}))),
            ("POST", "clear", Some(json!({}))),
            ("GET", "queued-inputs", None),
            ("POST", "queued-inputs/cancel", Some(json!({}))),
        ] {
            let uri = format!("/channels/{raw}/{route}");
            assert_eq!(
                call_queued_inputs(&app, method, &uri, body).await,
                (
                    StatusCode::BAD_REQUEST,
                    json!({"error": "invalid channel_id"})
                ),
                "{method} {uri}"
            );
        }
    }
    let (status, body) = call_queued_inputs(
        &app,
        "POST",
        "/channels/0/queued-inputs/cancel",
        Some(json!({"unknown": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|msg| msg.starts_with("invalid body: "))
    );
}

/// Both endpoints are mounted on the protected runtime API and listed under `/api/docs` queue.
#[tokio::test]
async fn queued_input_routes_are_mounted_and_documented() {
    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
    let app = app_with(
        crate::config::Config::default(),
        None,
        Some(registry),
        "holder-a",
    );
    let uri = "/channels/7849740/queued-inputs";
    let (status, listed) = call_queued_inputs(&app, "GET", uri, None).await;
    assert_eq!(
        (status, &listed["count"]),
        (StatusCode::OK, &serde_json::json!(0)),
        "{listed}"
    );
    let cancel = format!("{uri}/cancel");
    let (status, none) = call_queued_inputs(
        &app,
        "POST",
        &cancel,
        Some(serde_json::json!({"message_id": "42"})),
    )
    .await;
    assert_eq!(
        (status, &none["outcome"]),
        (StatusCode::OK, &serde_json::json!("not_waiting")),
        "{none}"
    );
    let (status, _) = call_queued_inputs(
        &app,
        "POST",
        &cancel,
        Some(serde_json::json!({"message_id": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let docs = super::super::docs::api_docs_category(axum::extract::Path("queue".into())).await;
    let docs = docs.1.0.to_string();
    for path in [
        "/api/channels/{id}/queued-inputs",
        "/api/channels/{id}/queued-inputs/cancel",
    ] {
        assert!(
            docs.contains(&format!("\"{path}\"")),
            "{path} missing from /api/docs queue"
        );
    }
}

// The inject runtime helpers are unix-only (health::turn_deliver::inject_tests).
#[cfg(unix)]
#[tokio::test]
async fn waiting_input_cancel_refuses_the_non_owner_node_pg() {
    use crate::services::discord::health::{HealthRegistry, register_inject_runtime};
    use crate::services::turn_orchestrator::pending_queue_item_to_intervention;
    use poise::serenity_prelude::{ChannelId, MessageId};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = ChannelId::new(7_849_847);
    let message = MessageId::new(1_000_000_000_000_849_747);
    sqlx::query(
        "INSERT INTO sessions (session_key, status, channel_id, instance_id, last_heartbeat)
                 VALUES ('queued-input-owner', 'turn_active', $1, 'holder-b', NOW())",
    )
    .bind(channel.get().to_string())
    .execute(&pool)
    .await
    .unwrap();
    let owner = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&owner, &[channel.get()], Some(pool.clone())).await;
    let pending = serde_json::from_value(serde_json::json!({
        "author_id": 7, "message_id": message.get(), "source_message_ids": [message.get()],
        "channel_id": channel.get(), "queued_generation": 5, "text": "remote input"
    }))
    .unwrap();
    let queued = pending_queue_item_to_intervention(
        pending,
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    );
    let mailbox = shared.mailbox(channel);
    let persistence = adk_discord::services::discord::queue_dispatch::persistence_context(
        &shared,
        &crate::services::provider::ProviderKind::Claude,
        channel,
    );
    assert!(mailbox.enqueue(queued, persistence).await.enqueued);

    let other = app_with(
        crate::config::Config::default(),
        Some(pool.clone()),
        Some(Arc::new(HealthRegistry::new())),
        "holder-a",
    );
    let path = format!("/channels/{}/queued-inputs/cancel", channel.get());
    let request = serde_json::json!({"message_id": message.get().to_string()});
    let (status, body) = call_queued_inputs(&other, "POST", &path, Some(request)).await;
    assert_eq!(mailbox.snapshot().await.intervention_queue.len(), 1);
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["owner_instance_id"], "holder-b", "{body}");
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn http_cancel_reaches_disconnected_live_acp_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        ExpectedExecution, HostedExecution, HostedLocation, HostedOwner, HostedState, ProcessStamp,
        SourceRef,
    };
    use crate::services::agy_acp::lifecycle_tests::{eventually, fake_launch};
    use crate::services::agy_acp::relay::{
        Action, Controller, Direction, Header, Prefix, Record, Relay, output,
    };
    use crate::services::provider::ProviderKind;
    use crate::services::session_forwarding::loopback_seam::allow_loopback_for_test;
    use crate::services::tui_o::store::agy_delivery::TurnKey;
    use crate::services::turn_orchestrator::pending_queue_item_to_intervention;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use adk_discord::services::discord::{
        make_shared_data_for_tests_with_storage,
        turn_stop::{CommandStop, begin_user_stop, judged_stop::begin_slash_stop},
    };
    use poise::serenity_prelude::ChannelId;
    use serde_json::json;
    use std::{num::NonZeroU64, path::Path, process::Stdio};
    use uuid::Uuid;

    async fn prompt(
        controller: &mut Controller,
        dir: &Path,
        header: &Header,
        turn: TurnKey,
        id: u64,
        conversation: Uuid,
    ) {
        let cause = controller
            .intent(output::prompt_intent(turn))
            .await
            .unwrap()
            .start;
        let mut raw = serde_json::to_vec(&json!({
            "jsonrpc":"2.0", "id":id, "method":"session/prompt",
            "params":{"sessionId":conversation,"prompt":[]}
        }))
        .unwrap();
        raw.push(b'\n');
        let accepted = controller
            .accept(Action {
                cause,
                key: output::prompt_action(turn),
                members: Vec::new(),
                direction: Direction::Request,
                rpc_id: Some(id.into()),
                raw,
            })
            .await
            .unwrap();
        let mut prefix = Prefix::open(dir, header).unwrap();
        await_within(
            async {
                loop {
                    let end = controller.frontier().await.unwrap();
                    while let Some(entry) = prefix.next_until(end).unwrap() {
                        if let Record::WriteResult {
                            accepted_start,
                            complete,
                        } = entry.record
                            && accepted_start == accepted.start
                        {
                            assert!(complete, "the relay must write prompt {id}");
                            return;
                        }
                    }
                }
            },
            WAIT_CAP,
        )
        .await;
    }

    async fn wait_for_cancelled(dir: &Path, header: &Header, turn: TurnKey) {
        let (dir, header) = (dir.to_owned(), header.clone());
        assert!(
            tokio::task::spawn_blocking(move || {
                eventually(WAIT_CAP, || {
                    output::recorded_prompt(&dir, &header, turn).is_ok_and(|prompt| {
                        prompt.is_some_and(|prompt| {
                            matches!(
                                prompt.terminal,
                                Some((
                                    _,
                                    output::RecordedTerminal::Stop(output::StopReason::Cancelled)
                                ))
                            )
                        })
                    })
                })
            })
            .await
            .unwrap()
        );
    }

    async fn cancel_after_release(
        app: &Router,
        route: &str,
        auth: (&str, &str),
    ) -> (StatusCode, Value) {
        await_within(
            async {
                loop {
                    let reply = post(app, route, &[auth], "").await;
                    if reply.0 != StatusCode::NOT_FOUND {
                        return reply;
                    }
                    tokio::task::yield_now().await;
                }
            },
            WAIT_CAP,
        )
        .await
    }

    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(temp.path());
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = ChannelId::new(5_176_439);
    let message = 9_439;
    let node = "acp-holder";
    let key = "host:AgentDesk-antigravity-5176439";
    let token = "discord_0123456789abcdef";
    let channel_text = channel.get().to_string();
    let mut id = Header::new(channel.get(), Uuid::new_v4(), "cancel-fixture".into());
    id.owner_node = Some(node.into());
    let nonce = id.execution_nonce.simple().to_string();
    let dir = temp.path().join("relay");
    let relay = Relay::create(&dir, id.clone()).unwrap();
    let fake = fake_launch(temp.path(), "cancel");
    let child = tokio::process::Command::new(fake.program)
        .args(fake.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let process = ProcessStamp {
        pid: child.id().unwrap(),
        start: "fixture".into(),
    };
    let relay_task = tokio::spawn(relay.run(child));
    let mut controller = Controller::attach(&dir, &id).await.unwrap();
    let conversation = Uuid::new_v4();
    let first = TurnKey {
        destination: channel.into(),
        id: NonZeroU64::new(message + 1).unwrap(),
        nonce: Uuid::new_v4(),
    };
    prompt(&mut controller, &dir, &id, first, 1, conversation).await;

    let owner = HostedOwner {
        provider: "antigravity".into(),
        discord_token_hash: token.into(),
        channel_id: channel_text.clone(),
        logical_key: key.into(),
        owner_node: node.into(),
        runtime_root: temp.path().display().to_string(),
    };
    let source = SourceRef {
        runtime_root: owner.runtime_root.clone(),
        channel: channel_text.clone(),
        provider: owner.provider.clone(),
        logical_key: key.into(),
        execution_nonce: nonce.clone(),
        initial_source: Some(format!("{}:{}", id.log_id, dir.display())),
        baseline_event_seq: None,
    };
    let mut record = HostedExecution::pending(owner, nonce.clone(), source);
    record.state = HostedState::Bound;
    record.location = Some(HostedLocation {
        host: "herdr".into(),
        execution_node: node.into(),
        endpoint_config_key: "default".into(),
        socket_addr: "/fixture-herdr.sock".into(),
        named_session: "fixture".into(),
        pane_id: "pane".into(),
    });
    record.expected = Some(ExpectedExecution {
        binding_provider: "antigravity".into(),
        binding_nonce: nonce,
        root: process.clone(),
        provider_process: process,
        provenance: "fixture".into(),
    });
    sqlx::query(
        "INSERT INTO sessions (session_key, channel_id, provider, identity_kind,
                  discord_token_hash, instance_id, status, last_heartbeat, hosted_execution, active_turn_nonce)
                 VALUES ($1, $2, 'antigravity', 'discord_channel', $3, $4, 'disconnected',
                         NOW() - INTERVAL '7 hours', $5, $6)",
    )
    .bind(key)
    .bind(&channel_text)
    .bind(token)
    .bind(node)
    .bind(json!(record))
    .bind(first.nonce.to_string())
    .execute(&pool)
    .await
    .unwrap();

    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
    let shared = crate::services::discord::health::register_inject_runtime_for_provider(
        &registry,
        &[channel.get()],
        Some(pool.clone()),
        crate::services::provider::ProviderKind::Antigravity,
    )
    .await;
    let mailbox = shared.mailbox(channel);
    let queued = pending_queue_item_to_intervention(
        serde_json::from_value(json!({"author_id": 7, "message_id": message,
            "source_message_ids": [message], "channel_id": channel.get(),
            "queued_generation": 5, "text": "waiting ACP input"}))
        .unwrap(),
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    );
    let persistence = adk_discord::services::discord::queue_dispatch::persistence_context(
        &shared,
        &crate::services::provider::ProviderKind::Antigravity,
        channel,
    );
    assert!(mailbox.enqueue(queued, persistence).await.enqueued);

    let mut config = crate::config::Config::default();
    config.server.auth_token = Some(TOKEN.into());
    let owner_app = app_with(config.clone(), Some(pool.clone()), Some(registry), node);
    let route = format!("/turns/{channel}/cancel");
    let bearer = format!("Bearer {TOKEN}");
    let auth = ("authorization", bearer.as_str());
    let log = temp.path().join("cancel.log");
    for (claimed_owner, claimed_nonce, claimed_log, claimed_turn) in [
        (
            "previous-holder",
            id.execution_nonce,
            id.log_id,
            first.nonce,
        ),
        (node, id.execution_nonce, Uuid::new_v4(), first.nonce),
        (node, Uuid::new_v4(), id.log_id, first.nonce),
        (node, id.execution_nonce, id.log_id, Uuid::new_v4()),
    ] {
        let headers = [
            auth,
            ("x-agentdesk-forwarded-by", "origin"),
            ("x-agentdesk-session-owner", claimed_owner),
            (
                "x-agentdesk-acp-execution",
                &format!("{claimed_nonce}:{claimed_log}:{claimed_turn}"),
            ),
        ];
        assert_eq!(
            post(&owner_app, &route, &headers, "").await.0,
            StatusCode::CONFLICT
        );
    }
    assert_eq!(
        post(&owner_app, &format!("{route}?force=true"), &[auth], "")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert!(
        !std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("session/cancel")
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _loopback = allow_loopback_for_test(address);
    let origin_url = format!("http://{address}");
    config.cluster.nodes.insert(
        node.into(),
        crate::config::ClusterNodeConfig {
            trusted_forward_origin: Some(origin_url.clone()),
            allow_private_forwarding: true,
            allow_insecure_http_forwarding: true,
            ..Default::default()
        },
    );
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at)
                VALUES ($1, 'online', $2, NOW())",
    )
    .bind(node)
    .bind(json!({"agentdesk_api": {"base_url": origin_url,
            "recorded_acp_cancel_v1": true}}))
    .execute(&pool)
    .await
    .unwrap();
    let peer = Router::new().nest("/api", owner_app.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            peer.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let origin = app_with(config, Some(pool.clone()), None, "origin");
    let (status, body) = post(&owner_app, &route, &[auth], "").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        !std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("session/cancel")
    );
    drop(controller);
    let (status, body) = cancel_after_release(&origin, &route, auth).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["session_key"], key);
    assert_eq!(
        post(&owner_app, &route, &[auth], "").await.0,
        StatusCode::NOT_FOUND
    );

    wait_for_cancelled(&dir, &id, first).await;

    let second = TurnKey {
        id: NonZeroU64::new(message + 2).unwrap(),
        nonce: Uuid::new_v4(),
        ..first
    };
    let mut controller = Controller::attach(&dir, &id).await.unwrap();
    prompt(&mut controller, &dir, &id, second, 2, conversation).await;
    drop(controller);
    sqlx::query("UPDATE sessions SET status='turn_active' WHERE session_key=$1")
        .bind(key)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        post(&owner_app, &route, &[auth], "").await.0,
        StatusCode::NOT_FOUND
    );
    assert!(
        output::recorded_prompt(&dir, &id, second)
            .unwrap()
            .unwrap()
            .terminal
            .is_none()
    );
    sqlx::query("UPDATE sessions SET active_turn_nonce=$2 WHERE session_key=$1")
        .bind(key)
        .bind(second.nonce.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let former = format!("{}:{}:{}", id.execution_nonce, id.log_id, first.nonce);
    let former_headers = [
        auth,
        ("x-agentdesk-forwarded-by", "origin"),
        ("x-agentdesk-session-owner", node),
        ("x-agentdesk-acp-execution", former.as_str()),
    ];
    assert_eq!(
        post(&owner_app, &route, &former_headers, "").await.0,
        StatusCode::CONFLICT
    );
    let (status, body) = cancel_after_release(&origin, &route, auth).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["session_key"], key);
    assert_eq!(body["lifecycle_path"], "recorded-acp-cancel");
    wait_for_cancelled(&dir, &id, second).await;
    assert_eq!(
        post(&owner_app, &route, &[auth], "").await.0,
        StatusCode::NOT_FOUND
    );

    let statuses: (String, Option<String>) =
        sqlx::query_as("SELECT status, active_turn_nonce FROM sessions WHERE session_key=$1")
            .bind(key)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        statuses,
        ("turn_active".into(), Some(second.nonce.to_string()))
    );

    let provider = ProviderKind::Antigravity;
    let _hosts = crate::config::session_hosts::force_for_test(Some(node), &[]);
    let mut restarted = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let fixture = Arc::get_mut(&mut restarted).unwrap();
    fixture.provider = provider.clone();
    fixture.set_token_hash_for_test(token);
    fixture.restart.current_generation = 2;
    assert!(restarted.mailbox_peek(channel).is_none());
    let third = TurnKey {
        id: NonZeroU64::new(message + 3).unwrap(),
        nonce: Uuid::new_v4(),
        ..first
    };
    let mut controller = Controller::attach(&dir, &id).await.unwrap();
    prompt(&mut controller, &dir, &id, third, 3, conversation).await;
    drop(controller);
    let delivery = crate::config::runtime_root()
        .unwrap()
        .join("o_store")
        .join(channel.get().to_string())
        .join("agy-delivery");
    std::fs::create_dir_all(&delivery).unwrap();
    let journal_path = delivery.join(format!("{}.json", third.id));
    let journal = json!({
        "version":4, "key":third, "revision":1, "fingerprint":vec![0_u8; 32], "last_seq":0,
        "receipts":[], "footer":null, "attempt":null, "ended":null,
        "live":{"execution_nonce":id.execution_nonce, "origin":null, "cards":[]},
    });
    std::fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
    let (slash, prior_token) = begin_slash_stop(&restarted, &provider, channel).await;
    assert!(matches!(slash, CommandStop::HostRefused));
    assert!(prior_token.is_none());
    sqlx::query("UPDATE sessions SET active_turn_nonce=$2 WHERE session_key=$1")
        .bind(key)
        .bind(third.nonce.to_string())
        .execute(&pool)
        .await
        .unwrap();
    await_within(
        async {
            loop {
                match begin_user_stop(&restarted, &provider, channel, true, "!stop").await {
                    CommandStop::Observed(true) => break,
                    CommandStop::Observed(false) => tokio::task::yield_now().await,
                    _ => panic!("the original recorded turn was not reached"),
                }
            }
        },
        WAIT_CAP,
    )
    .await;
    wait_for_cancelled(&dir, &id, third).await;
    let kept: Value = serde_json::from_slice(&std::fs::read(&journal_path).unwrap()).unwrap();
    assert_eq!(kept, journal);
    assert!(restarted.mailbox_peek(channel).is_none());

    let received = std::fs::read_to_string(log).unwrap();
    let cancels = received
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|msg| msg["method"] == "session/cancel")
        .collect::<Vec<_>>();
    let cancelled =
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":conversation}});
    assert_eq!(cancels, [cancelled.clone(), cancelled.clone(), cancelled]);
    let survivors = mailbox.snapshot().await.intervention_queue;
    assert_eq!(survivors.len(), 1);
    assert_eq!(survivors[0].message_id.get(), message);
    assert_eq!(survivors[0].text, "waiting ACP input");
    server.abort();
    relay_task.abort();
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn delegation_cancel_rechecks_one_origin_and_only_stops_the_observed_execution() {
    use std::cell::RefCell;
    use std::future::ready;

    use crate::db::turns::OriginReceipt;
    use crate::services::agents::input_result::InputResult;

    let proof = "verified-origin";
    let accepted = || Some(InputResult::Accepted { channel_id: 101 });
    let running = || {
        Some(InputResult::Running {
            channel_id: 101,
            execution_id: "discord:101:12".into(),
        })
    };
    let terminal = Some(InputResult::Terminal(OriginReceipt {
        provider: Some("claude".into()),
        turn_id: "discord:101:12".into(),
        channel_id: "101".into(),
        terminal_outcome: "cancelled".into(),
        terminal_confirmed_at: chrono::Utc::now(),
    }));
    let wrong_channel = Some(InputResult::Running {
        channel_id: 102,
        execution_id: "discord:102:13".into(),
    });
    for (reads, expected, removed, answer, trace) in [
        (
            vec![accepted(), running()],
            None,
            false,
            "stopping",
            vec![proof, "cancel-waiting", proof, "discord:101:12"],
        ),
        (
            vec![accepted(), terminal],
            None,
            false,
            "already_terminal",
            vec![proof, "cancel-waiting", proof],
        ),
        (
            vec![accepted(), accepted()],
            None,
            false,
            "stop_unconfirmed",
            vec![proof, "cancel-waiting", proof],
        ),
        (
            vec![accepted(), None],
            None,
            false,
            "stop_unconfirmed",
            vec![proof, "cancel-waiting", proof],
        ),
        (
            vec![accepted(), wrong_channel],
            None,
            false,
            "stop_unconfirmed",
            vec![proof, "cancel-waiting", proof],
        ),
        (
            vec![accepted()],
            None,
            true,
            "cancelled",
            vec![proof, "cancel-waiting"],
        ),
        (
            vec![running()],
            Some("discord:101:9"),
            false,
            "execution_mismatch",
            vec![proof],
        ),
        (
            vec![running()],
            Some("discord:101:12"),
            false,
            "stopping",
            vec![proof, "discord:101:12"],
        ),
    ] {
        let mut reads = reads.into_iter();
        let calls = RefCell::new(Vec::new());
        let result = super::delegation::cancel_verified(
            "101",
            101,
            expected,
            || {
                calls.borrow_mut().push(proof.to_owned());
                ready(Ok(reads.next().expect("unexpected origin lookup")))
            },
            || {
                calls.borrow_mut().push("cancel-waiting".into());
                ready(Ok(removed))
            },
            |execution| {
                calls.borrow_mut().push(execution);
                ready(Ok(serde_json::json!({"turn_status":"stopping"})))
            },
        )
        .await;
        match result {
            Ok((status, axum::Json(body))) => {
                assert_eq!(status, StatusCode::OK);
                assert_eq!(
                    body.get("status")
                        .or_else(|| body.get("turn_status"))
                        .unwrap(),
                    answer
                );
            }
            Err(error) => assert!(error.to_string().contains(answer), "{error:?} != {answer}"),
        }
        assert!(reads.next().is_none(), "{answer}");
        assert_eq!(calls.into_inner(), trace, "{answer}");
    }
}

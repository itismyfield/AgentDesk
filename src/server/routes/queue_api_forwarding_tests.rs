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
    registry: Option<Arc<crate::services::chat::status::HealthRegistry>>,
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

#[cfg(unix)]
#[tokio::test]
async fn waiting_inputs_are_read_and_cancelled_on_the_owner_node_pg() {
    use crate::domain::ids::{ChannelId, MessageId};
    use crate::services::chat::status::{
        register_inject_runtime, register_inject_runtime_for_provider,
    };
    use crate::services::turn_orchestrator::pending_queue_item_to_intervention;

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = ChannelId::new(7_849_847);
    let message = MessageId::new(1_000_000_000_000_849_747);
    sqlx::query(
        "INSERT INTO sessions (session_key, status, provider, channel_id, thread_channel_id, instance_id, last_heartbeat)
                 VALUES ('queued-input-owner', 'turn_active', 'claude', '7849846', $1, 'holder-b', NOW())",
    )
    .bind(channel.get().to_string())
    .execute(&pool)
    .await
    .unwrap();
    let owner = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let admit = async |shared: &crate::services::chat::SharedData, id: u64| {
        let pending = serde_json::from_value(serde_json::json!({
            "author_id": 7, "message_id": id, "source_message_ids": [id],
            "channel_id": channel.get(), "queued_generation": 5, "text": "remote input"
        }))
        .unwrap();
        let queued = pending_queue_item_to_intervention(
            pending,
            std::time::SystemTime::now(),
            std::time::Instant::now(),
        );
        let mailbox = shared.mailbox(channel);
        let persistence = adk_chat::services::chat::queue_dispatch::persistence_context(
            shared,
            &shared.provider,
            channel,
        );
        crate::services::turn_orchestrator::test_support::admit_v2_fixture(
            &mailbox,
            channel,
            queued,
            &persistence,
        )
        .await
        .unwrap();
        mailbox
    };
    let channels = [channel.get()];
    let claude = register_inject_runtime(&owner, &channels, Some(pool.clone())).await;
    let codex = register_inject_runtime_for_provider(
        &owner,
        &channels,
        Some(pool.clone()),
        crate::domain::provider::ProviderKind::Codex,
    )
    .await;
    let mailbox = admit(&claude, message.get()).await;
    let other_provider = admit(&codex, message.get() + 1).await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _loopback =
        crate::services::session_forwarding::loopback_seam::allow_loopback_for_test(address);
    let url = format!("http://{address}");
    let mut config = crate::config::Config::default();
    config.cluster.nodes.insert(
        "holder-b".into(),
        crate::config::ClusterNodeConfig {
            trusted_forward_origin: Some(url.clone()),
            allow_private_forwarding: true,
            allow_insecure_http_forwarding: true,
            ..Default::default()
        },
    );
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at)
         VALUES ('holder-b', 'online', $1, NOW())",
    )
    .bind(serde_json::json!({"session_forwarding": true,
        "agentdesk_api": {"base_url": url, "session_forwarding": true}}))
    .execute(&pool)
    .await
    .unwrap();
    let holder = app_with(config.clone(), Some(pool.clone()), Some(owner), "holder-b");
    let peer = Router::new().nest("/api", holder);
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            peer.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let other = app_with(
        config,
        Some(pool.clone()),
        Some(Arc::new(
            crate::services::chat::outbound::registry::new_registry(),
        )),
        "holder-a",
    );
    let list = format!("/channels/{}/queued-inputs", channel.get());
    let cancel = format!("{list}/cancel");
    let request = serde_json::json!({"message_id": message.get().to_string()});

    let (status, body) = call_queued_inputs(&other, "GET", &list, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 1, "{body}");

    let forwarded = [
        ("x-agentdesk-forwarded-by", "holder-c"),
        ("x-agentdesk-session-owner", "holder-a"),
    ];
    let (status, body) = post(&other, &cancel, &forwarded, &request.to_string()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(mailbox.snapshot().await.queue_depth(), 1);

    let (status, body) = call_queued_inputs(&other, "POST", &cancel, Some(request.clone())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"], "cancelled", "{body}");
    assert_eq!(
        body["removed"][0]["message_id"],
        message.get().to_string(),
        "{body}"
    );
    assert_eq!(mailbox.snapshot().await.queue_depth(), 0);

    admit(&claude, message.get() + 2).await;
    let (status, body) = call_queued_inputs(&other, "POST", &cancel, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["removed_count"], 1, "{body}");
    assert_eq!(mailbox.snapshot().await.queue_depth(), 0);
    assert_eq!(other_provider.snapshot().await.queue_depth(), 1);

    sqlx::query(
        "UPDATE worker_nodes SET status='offline', last_heartbeat_at=NOW()-INTERVAL '1 day'",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (method, path, body) in [("GET", &list, None), ("POST", &cancel, Some(request))] {
        let (status, body) = call_queued_inputs(&other, method, path, body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["code"], "worker_node_stale", "{body}");
        assert!(
            body["count"].is_null() && body["outcome"].is_null(),
            "{body}"
        );
    }
    server.abort();
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn http_cancel_reaches_disconnected_live_acp_pg() {
    recorded_cancel_case(crate::domain::provider::ProviderKind::Antigravity).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn recorded_stop_after_restart_uses_current_execution_pg() {
    use crate::domain::provider::ProviderKind;
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        recorded_cancel_case(provider).await;
    }
}

#[cfg(unix)]
async fn recorded_cancel_case(provider: crate::domain::provider::ProviderKind) {
    use crate::db::dispatched_sessions::hosted_execution::{
        ExpectedExecution, HostedExecution, HostedLocation, HostedOwner, HostedState, ProcessStamp,
        SourceRef,
    };
    use crate::domain::ids::ChannelId;
    use crate::services::agy_acp::lifecycle_tests::{eventually, fake_launch};
    use crate::services::agy_acp::relay::{
        Action, Controller, Direction, Header, Prefix, Record, Relay, output,
    };
    use crate::services::session_forwarding::loopback_seam::allow_loopback_for_test;
    use crate::services::tui_o::store::agy_delivery::TurnKey;
    use crate::services::turn_orchestrator::pending_queue_item_to_intervention;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use adk_chat::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use adk_chat::services::chat::stop::{
        CommandStop, begin_user_stop,
        judged_stop::{ChannelStop, begin_slash_stop},
    };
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
                            ..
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
    let key = format!("host:AgentDesk-{}-5176439", provider.as_str());
    let key = key.as_str();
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
        provider: provider.as_str().into(),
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
        host: "herdr_core".into(),
        execution_node: node.into(),
        endpoint_config_key: "default".into(),
        socket_addr: "/fixture-hosted.sock".into(),
        named_session: "fixture".into(),
        pane_id: "pane".into(),
    });
    record.expected = Some(ExpectedExecution {
        binding_provider: provider.as_str().into(),
        binding_nonce: nonce,
        root: process.clone(),
        provider_process: process,
        provenance: "fixture".into(),
    });
    sqlx::query(
        "INSERT INTO sessions (session_key, channel_id, provider, identity_kind,
                  discord_token_hash, instance_id, status, last_heartbeat, hosted_execution, active_turn_nonce)
                 VALUES ($1, $2, $7, 'discord_channel', $3, $4, 'disconnected',
                         NOW() - INTERVAL '7 hours', $5, $6)",
    )
    .bind(key)
    .bind(&channel_text)
    .bind(token)
    .bind(node)
    .bind(json!(record))
    .bind(first.nonce.to_string())
    .bind(provider.as_str())
    .execute(&pool)
    .await
    .unwrap();

    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let shared = crate::services::chat::status::register_inject_runtime_for_provider(
        &registry,
        &[channel.get()],
        Some(pool.clone()),
        provider.clone(),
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
    let persistence =
        adk_chat::services::chat::queue_dispatch::persistence_context(&shared, &provider, channel);
    crate::services::turn_orchestrator::test_support::admit_v2_fixture(
        &mailbox,
        channel,
        queued,
        &persistence,
    )
    .await
    .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some(TOKEN.into());
    config.server.port = address.port();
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
        .join("agy-delivery")
        .join(provider.as_str());
    std::fs::create_dir_all(&delivery).unwrap();
    let journal_path = delivery.join(format!("{}.json", third.id));
    let routine = provider == crate::domain::provider::ProviderKind::Codex;
    let input = if routine {
        sqlx::raw_sql("INSERT INTO routines(id,name,script_ref,schedule) VALUES('check','check','check.sh','0 8 * * *');
            INSERT INTO routine_runs(id,routine_id,status,action) VALUES('recovered','check','succeeded','agent')")
            .execute(&pool).await.unwrap();
        "routine:check:run:recovered".to_owned()
    } else {
        let input = format!("dlg:{channel}:0123456789abcdef:worker");
        sqlx::query(
            "INSERT INTO audit_logs(entity_type,entity_id,action,actor,detail)
            VALUES('delegation_target',$1,$2,'agent-handoff','{}')",
        )
        .bind(&input)
        .bind(format!("channel={channel}"))
        .execute(&pool)
        .await
        .unwrap();
        input
    };
    let resting = async || {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM audit_logs WHERE entity_type='delegation_target'
                 AND entity_id=$1 AND (detail->>'user_stopped_at')::timestamptz + interval '24 hours'>now())
               OR EXISTS(SELECT FROM routine_runs WHERE id='recovered' AND routine_id='check'
                 AND (result_json->>'user_stopped_at')::timestamptz + interval '24 hours'>now())"
        ).bind(&input).fetch_one(&pool).await.unwrap()
    };
    let journal = json!({
        "version":4, "key":third, "revision":1, "fingerprint":vec![0_u8; 32], "last_seq":0,
        "receipts":[], "footer":null, "attempt":null, "ended":null,
        "live":{"execution_nonce":id.execution_nonce, "origin":null, "cards":[], "inputs":[input]},
    });
    std::fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
    let (slash, prior_token) = begin_slash_stop(&restarted, &provider, channel, 7).await;
    assert!(matches!(slash, CommandStop::HostRefused));
    assert!(prior_token.is_none());
    assert!(restarted.mailbox_peek(channel).is_none());
    let recovered = restarted.mailbox(channel);
    let queue = adk_chat::services::chat::queue_dispatch::persistence_context(
        &restarted, &provider, channel,
    );
    recovered.v2_ensure_channel(&queue, channel).await.unwrap();
    let follow_up = crate::services::turn_orchestrator::test_support::queue_item(
        channel.get(),
        message + 9,
        7,
        5,
        "follow-up",
    );
    recovered
        .v2_admit_ticket(follow_up, "follow-up".into())
        .await
        .unwrap();
    let front = recovered.try_snapshot().await.unwrap();
    assert!(front.cancel_token.is_none());
    let source = front.v2_front.as_ref().unwrap().source;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let forwarded =
        ChannelStop::hosted_user_stop(&restarted, &provider, channel, Some(until)).await;
    assert!(matches!(forwarded, Some(CommandStop::HostRefused)));
    assert_eq!(recovered.snapshot().await.v2_front.unwrap().source, source);
    assert!(!resting().await);
    sqlx::query("UPDATE sessions SET active_turn_nonce=$2 WHERE session_key=$1")
        .bind(key)
        .bind(third.nonce.to_string())
        .execute(&pool)
        .await
        .unwrap();
    await_within(
        async {
            loop {
                match begin_user_stop(&restarted, &provider, channel, "!stop", 7).await {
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
    assert!(resting().await);
    let stopped = output::recorded_prompt(&dir, &id, third).unwrap().unwrap();
    let footer = stopped.output.summary_footer(
        stopped.interruption().unwrap(),
        Some(11000),
        None,
        None,
        None,
    );
    assert!(
        footer.starts_with(
            "답변을 멈췄어요. 실행 중이던 명령은 남아 있을 수 있어요. 이어 쓴 글이 다시 대기 중이면 바로 이어서 처리해요.\n-# 작업 정보 · 11초"
        ),
        "{footer}"
    );
    let kept: Value = serde_json::from_slice(&std::fs::read(&journal_path).unwrap()).unwrap();
    assert_eq!(kept, journal);
    let after = recovered.try_snapshot().await.unwrap();
    assert_eq!(after.queue_depth(), front.queue_depth());
    assert_eq!(after.v2_front.unwrap().source, source);
    let waiting = recovered
        .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.clone()))
        .await
        .unwrap();
    assert!(waiting.iter().any(|item| item.message_id == message + 9));

    let mut stops = 3;
    if provider == crate::domain::provider::ProviderKind::Antigravity {
        stops += 1;
        let fourth = TurnKey {
            id: NonZeroU64::new(message + 4).unwrap(),
            nonce: Uuid::new_v4(),
            ..first
        };
        let mut controller = Controller::attach(&dir, &id).await.unwrap();
        prompt(&mut controller, &dir, &id, fourth, 4, conversation).await;
        drop(controller);
        sqlx::query(
            "UPDATE sessions SET status='disconnected', active_turn_nonce=$2 WHERE session_key=$1",
        )
        .bind(key)
        .bind(fourth.nonce.to_string())
        .execute(&pool)
        .await
        .unwrap();
        crate::db::global_stop::stop(&pool, None).await.unwrap();
        restarted
            .restart
            .reconcile_done
            .store(true, std::sync::atomic::Ordering::Release);
        let follow = adk_chat::services::chat::global_stop::follow(&restarted);
        let follower = tokio::spawn(crate::services::chat::local_api::with_scoped_for_tests(
            address.port(),
            None,
            follow,
        ));
        wait_for_cancelled(&dir, &id, fourth).await;
        follower.abort();
    }

    let received = std::fs::read_to_string(log).unwrap();
    let cancels = received
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|msg| msg["method"] == "session/cancel")
        .collect::<Vec<_>>();
    let cancelled =
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":conversation}});
    assert_eq!(cancels, vec![cancelled; stops]);
    let survivors = mailbox
        .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.clone()))
        .await
        .unwrap();
    assert_eq!(survivors.len(), 1);
    assert_eq!(survivors[0].message_id, message);
    assert_eq!(survivors[0].text, "waiting ACP input");
    server.abort();
    relay_task.abort();
    pool.close().await;
    db.drop().await;
}
